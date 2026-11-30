//! Publish the itcmdr-bin Arch recipe (PKGBUILD + .SRCINFO) of a published GitHub release to TAUR.
//!
//!     tools/publish-taur/run --dry-run 1.4.0      # every check, then print the upload; uploads nothing
//!     tools/publish-taur/run 1.4.0                # upload with taurctl, then verify what TAUR serves
//!     tools/publish-taur/run --out DIR 1.4.0      # also keep the recipe archive in DIR (never overwritten)
//!
//! A post-release step, after `scripts/release-local.sh publish`. TAUR takes recipes, not built packages: the
//! recipe downloads the release's linux-x86_64 tarballs of itcmdr-cli and itcmdr-admin. Only for a PUBLIC
//! repository: `gh` must report it PUBLIC and GitHub's API must answer an anonymous request with `private`
//! false and `visibility` public, both checked again just before the upload. Private, internal, unknown or a
//! failed check never uploads.
//!
//! Refuses unless: vX.Y.Z is an annotated tag here and on origin at the same commit; the GitHub release vX.Y.Z
//! is published (not a draft) and has SHA256SUMS and both tarballs; the anonymously downloaded tarballs match
//! SHA256SUMS, hold only the expected files, and their binaries carry the build stamp of that version and the
//! tag's commit; every *.pkg.zst / *.pkg.tar.zst asset of the release has its non-empty .sig (m3talsmith signs;
//! nothing here signs or reads keys); the recipe passes the repo's privacy scan (the rules of
//! scripts/scan_repo.py, in scan.rs); and .SRCINFO from `makepkg --printsrcinfo` names exactly that version,
//! those URLs and those checksums.
//!
//! TAUR state: an existing itcmdr-bin with the same version and byte-identical PKGBUILD/.SRCINFO is already
//! published (nothing is uploaded); the same version with a different recipe, an older version than TAUR's, or
//! another owner is refused. Upload: `taurctl --server URL pkg upload ARCHIVE --org WeirdBrains -y`, using the
//! signed-in taurctl session (never printed). Afterwards TAUR's info and its served PKGBUILD and .SRCINFO must
//! match. Tools can be replaced for tests: ITCMDR_GH, ITCMDR_TAURCTL, ITCMDR_CURL, ITCMDR_MAKEPKG, ITCMDR_VERCMP.
//! The repository is the git checkout of the current directory.

mod scan;

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const PKG: &str = "itcmdr-bin";
const BINS: [&str; 2] = ["itcmdr-cli", "itcmdr-admin"];
const ORG: &str = "WeirdBrains";
const SERVER: &str = "https://pkg.taur.weirdbrains.com";
const USAGE: &str = "usage: publish-taur [--dry-run] [--out DIR] [--server URL] VERSION";

/// A refusal: printed as `publish-taur: MESSAGE`, exit 1.
struct Refused(String);

macro_rules! refuse {
    ($($t:tt)*) => { return Err(Refused(format!($($t)*))) };
}

type R<T> = Result<T, Refused>;

fn tool(name: &str) -> String {
    std::env::var(format!("ITCMDR_{}", name.to_uppercase())).unwrap_or_else(|_| name.to_string())
}

fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Python-style repr of a string (single quotes unless the text has one and no double quote).
fn repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c == q => {
                out.push('\\');
                out.push(c)
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

fn repr_list<S: AsRef<str>>(items: &[S]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|s| repr(s.as_ref()))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

struct Ctx {
    root: PathBuf,
}

impl Ctx {
    fn run(&self, cmd: &[String], cwd: Option<&Path>, check: bool) -> R<Output> {
        let out = Command::new(&cmd[0])
            .args(&cmd[1..])
            .current_dir(cwd.unwrap_or(&self.root))
            .output()
            .map_err(|e| {
                Refused(format!(
                    "{} failed: {e}",
                    cmd.iter().take(4).cloned().collect::<Vec<_>>().join(" ")
                ))
            })?;
        if check && !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let msg = if err.is_empty() {
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            } else {
                err
            };
            refuse!(
                "{} failed: {}",
                cmd.iter().take(4).cloned().collect::<Vec<_>>().join(" "),
                head(&msg, 300)
            );
        }
        Ok(out)
    }

    fn git(&self, args: &[&str]) -> R<String> {
        let mut cmd = vec!["git".to_string()];
        cmd.extend(args.iter().map(|s| s.to_string()));
        Ok(String::from_utf8_lossy(&self.run(&cmd, None, true)?.stdout)
            .trim()
            .to_string())
    }

    /// Anonymous HTTPS download: no netrc, no curlrc, no token.
    fn fetch(&self, url: &str, dest: &Path) -> R<PathBuf> {
        let cmd = [
            tool("curl"),
            "-q".into(),
            "--proto".into(),
            "=https".into(),
            "--netrc-file".into(),
            "/dev/null".into(),
            "-fsSL".into(),
            "-o".into(),
            dest.display().to_string(),
            url.to_string(),
        ];
        self.run(&cmd, None, true)?;
        Ok(dest.to_path_buf())
    }

    fn github_slug(&self) -> R<String> {
        let url = self.git(&["config", "--get", "remote.origin.url"])?;
        let re = Regex::new(r"^(?:git@github\.com:|ssh://git@github\.com/|https://github\.com/)([\w.-]+)/([\w.-]+?)(?:\.git)?/?$").unwrap();
        match re.captures(&url) {
            Some(m) => Ok(format!("{}/{}", &m[1], &m[2])),
            None => refuse!("origin ({url}) is not a GitHub repository"),
        }
    }

    /// Both must hold: gh says PUBLIC, and GitHub's API answers public to an anonymous request.
    fn confirm_public(&self, slug: &str, work: &Path) -> R<()> {
        let cmd: Vec<String> = [
            tool("gh").as_str(),
            "repo",
            "view",
            slug,
            "--json",
            "visibility",
            "--jq",
            ".visibility",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let p = self.run(&cmd, None, false)?;
        let vis = String::from_utf8_lossy(&p.stdout).trim().to_string();
        if !p.status.success() || vis != "PUBLIC" {
            let why = if !vis.is_empty() {
                vis
            } else {
                let e = head(String::from_utf8_lossy(&p.stderr).trim(), 200);
                if e.is_empty() {
                    "no answer".to_string()
                } else {
                    e
                }
            };
            refuse!("{slug} is not confirmed PUBLIC (gh: {why}); nothing is uploaded to TAUR");
        }
        let probe = work.join("public-probe.json");
        let got = self
            .fetch(&format!("https://api.github.com/repos/{slug}"), &probe)
            .and_then(|p| {
                let text = fs::read_to_string(&p).map_err(|e| Refused(e.to_string()))?;
                serde_json::from_str::<Value>(&text).map_err(|e| Refused(e.to_string()))
            });
        let _ = fs::remove_file(&probe);
        let meta = match got {
            Ok(m) => m,
            Err(Refused(e)) => {
                refuse!("{slug} is not visible anonymously; nothing is uploaded to TAUR ({e})")
            }
        };
        let full = meta.get("full_name").and_then(Value::as_str).unwrap_or("");
        if full.to_lowercase() != slug.to_lowercase()
            || meta.get("private") != Some(&Value::Bool(false))
            || meta.get("visibility").and_then(Value::as_str) != Some("public")
        {
            refuse!(
                "anonymous GitHub API does not report {slug} public; nothing is uploaded to TAUR"
            );
        }
        Ok(())
    }

    fn check_tag(&self, ver: &str) -> R<String> {
        let tag = format!("v{ver}");
        let cmd: Vec<String> = ["git", "cat-file", "-t", &format!("refs/tags/{tag}")]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let t = self.run(&cmd, None, false)?;
        if String::from_utf8_lossy(&t.stdout).trim() != "tag" {
            refuse!("{tag} is not an annotated tag here");
        }
        let commit = self.git(&["rev-parse", &format!("{tag}^{{commit}}")])?;
        let remote = self.git(&["ls-remote", "origin", &format!("refs/tags/{tag}^{{}}")])?;
        if remote.split_whitespace().next() != Some(commit.as_str()) {
            refuse!("origin's {tag} is not at {}", head(&commit, 12));
        }
        Ok(commit)
    }

    fn check_release(&self, slug: &str, ver: &str) -> R<()> {
        let cmd: Vec<String> = [
            tool("gh").as_str(),
            "release",
            "view",
            &format!("v{ver}"),
            "-R",
            slug,
            "--json",
            "tagName,isDraft,assets",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let p = self.run(&cmd, None, true)?;
        let rel: Value = serde_json::from_slice(&p.stdout)
            .map_err(|e| Refused(format!("gh release view: {e}")))?;
        if rel.get("tagName").and_then(Value::as_str) != Some(&format!("v{ver}"))
            || truthy(rel.get("isDraft"))
        {
            refuse!("v{ver} is not a published GitHub release");
        }
        let mut order: Vec<String> = vec![];
        let mut names: HashMap<String, Value> = HashMap::new();
        for a in rel
            .get("assets")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let n = a
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !names.contains_key(&n) {
                order.push(n.clone());
            }
            names.insert(n, a);
        }
        let mut need = vec!["SHA256SUMS".to_string()];
        need.extend(BINS.iter().map(|b| tarball(ver, b)));
        let missing: Vec<String> = need
            .into_iter()
            .filter(|n| !names.contains_key(n))
            .collect();
        if !missing.is_empty() {
            refuse!("release v{ver} lacks {}", missing.join(", "));
        }
        // Hard rule: a pacman package asset needs its matching non-empty .sig asset.
        for n in &order {
            if n.ends_with(".pkg.zst") || n.ends_with(".pkg.tar.zst") {
                let ok = names
                    .get(&format!("{n}.sig"))
                    .map(|s| truthy(s.get("size")))
                    .unwrap_or(false);
                if !ok {
                    refuse!("release asset {n} has no non-empty {n}.sig (m3talsmith signs packages; nothing here signs)");
                }
            }
        }
        Ok(())
    }

    fn verify_tarballs(
        &self,
        slug: &str,
        ver: &str,
        commit: &str,
        d: &Path,
    ) -> R<HashMap<String, String>> {
        let base = format!("https://github.com/{slug}/releases/download/v{ver}");
        let text = read_text(&self.fetch(&format!("{base}/SHA256SUMS"), &d.join("SHA256SUMS"))?)?;
        let mut sums = HashMap::new();
        for line in text.lines() {
            let line = line.trim_start();
            if line.trim().is_empty() {
                continue;
            }
            let (h, n) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            sums.insert(n.trim().trim_start_matches('*').to_string(), h.to_string());
        }
        let stamp = regex::bytes::Regex::new(
            r"(?-u)ITCMDR-BUILD v=(\S+) commit=([0-9a-f]{40}) help=[0-9a-f]{16} END",
        )
        .unwrap();
        let mut out = HashMap::new();
        for b in BINS {
            let n = tarball(ver, b);
            let Some(want_sum) = sums.get(&n) else {
                refuse!("SHA256SUMS has no {n}")
            };
            let f = self.fetch(&format!("{base}/{n}"), &d.join(&n))?;
            let bytes = fs::read(&f).map_err(|e| Refused(format!("{n}: {e}")))?;
            let h = hex(&Sha256::digest(&bytes));
            if &h != want_sum {
                refuse!("{n} does not match SHA256SUMS");
            }
            let top = format!("{b}-{ver}-linux-x86_64");
            let want: BTreeSet<String> = [
                top.clone(),
                format!("{top}/README.txt"),
                format!("{top}/{b}"),
            ]
            .into_iter()
            .collect();
            let mut got = BTreeSet::new();
            let mut links = false;
            let mut data = None;
            let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(&bytes[..]));
            let entries = ar.entries().map_err(|e| Refused(format!("{n}: {e}")))?;
            for e in entries {
                let mut e = e.map_err(|e| Refused(format!("{n}: {e}")))?;
                let name = String::from_utf8_lossy(&e.path_bytes())
                    .trim_end_matches('/')
                    .to_string();
                let ty = e.header().entry_type();
                if ty.is_symlink() || ty.is_hard_link() {
                    links = true;
                }
                if name == format!("{top}/{b}") && data.is_none() {
                    let mut v = vec![];
                    e.read_to_end(&mut v)
                        .map_err(|e| Refused(format!("{n}: {e}")))?;
                    data = Some(v);
                }
                got.insert(name);
            }
            if got != want || links {
                let g: Vec<&String> = got.iter().collect();
                let w: Vec<&String> = want.iter().collect();
                refuse!("{n} holds {}, expected {}", repr_list(&g), repr_list(&w));
            }
            let data = data.unwrap_or_default();
            let stamps: BTreeSet<(Vec<u8>, Vec<u8>)> = stamp
                .captures_iter(&data)
                .map(|c| (c[1].to_vec(), c[2].to_vec()))
                .collect();
            let expect: BTreeSet<(Vec<u8>, Vec<u8>)> =
                [(ver.as_bytes().to_vec(), commit.as_bytes().to_vec())]
                    .into_iter()
                    .collect();
            if stamps != expect {
                let shown = if stamps.is_empty() {
                    "no stamp".to_string()
                } else {
                    let items: Vec<String> = stamps
                        .iter()
                        .map(|(v, c)| format!("({}, {})", bytes_repr(v), bytes_repr(c)))
                        .collect();
                    format!("{{{}}}", items.join(", "))
                };
                refuse!(
                    "{n}: {b} is not stamped v={ver} commit={} ({shown})",
                    head(commit, 12)
                );
            }
            out.insert(n, h);
        }
        // The same rule over everything downloaded (no package files are expected).
        let bad = pair_problems(d);
        if !bad.is_empty() {
            let items: Vec<String> = bad
                .iter()
                .map(|(a, b)| format!("({}, {})", repr(a), repr(b)))
                .collect();
            refuse!("unsigned package files: [{}]", items.join(", "));
        }
        Ok(out)
    }

    fn render(&self, ver: &str, slug: &str, sums: &HashMap<String, String>) -> R<String> {
        let template = self.root.join("packaging/arch").join(PKG).join("PKGBUILD");
        let s = read_text(&template)?;
        let pkgver = Regex::new(r"(?m)^pkgver=.*$").unwrap();
        let shas = Regex::new(r"(?m)^sha256sums=\('SKIP'\n\s+'SKIP'\)$").unwrap();
        let n1 = pkgver.find(&s).is_some();
        let s = pkgver
            .replacen(&s, 1, regex::NoExpand(&format!("pkgver={ver}")))
            .into_owned();
        let n2 = shas.find(&s).is_some();
        let new = format!(
            "sha256sums=('{}'\n            '{}')",
            sums[&tarball(ver, BINS[0])],
            sums[&tarball(ver, BINS[1])]
        );
        let s = shas.replacen(&s, 1, regex::NoExpand(&new)).into_owned();
        if !(n1 && n2)
            || !s.contains(&format!("url='https://github.com/{slug}'"))
            || s.contains("SKIP")
        {
            refuse!("packaging/arch/itcmdr-bin/PKGBUILD is not the expected template");
        }
        if !Regex::new(r"(?m)^pkgrel=1$").unwrap().is_match(&s)
            || !Regex::new(&format!(r"(?m)^pkgname={PKG}$"))
                .unwrap()
                .is_match(&s)
        {
            refuse!("PKGBUILD must be pkgname=itcmdr-bin, pkgrel=1");
        }
        Ok(s)
    }

    fn srcinfo(
        &self,
        recipe: &Path,
        ver: &str,
        slug: &str,
        sums: &HashMap<String, String>,
    ) -> R<String> {
        let p = self.run(
            &[tool("makepkg"), "--printsrcinfo".into()],
            Some(recipe),
            true,
        )?;
        let text = String::from_utf8_lossy(&p.stdout).into_owned();
        let mut f: HashMap<String, Vec<String>> = HashMap::new();
        for line in text.lines() {
            if let Some((k, v)) = line.trim().split_once(" = ") {
                f.entry(k.to_string()).or_default().push(v.to_string());
            }
        }
        let base = format!("https://github.com/{slug}/releases/download/v{ver}");
        let want: Vec<(&str, Vec<String>)> = vec![
            ("pkgbase", vec![PKG.into()]),
            ("pkgname", vec![PKG.into()]),
            ("pkgver", vec![ver.into()]),
            ("pkgrel", vec!["1".into()]),
            ("arch", vec!["x86_64".into()]),
            (
                "source",
                BINS.iter()
                    .map(|b| format!("{base}/{}", tarball(ver, b)))
                    .collect(),
            ),
            (
                "sha256sums",
                BINS.iter()
                    .map(|b| sums[&tarball(ver, b)].clone())
                    .collect(),
            ),
        ];
        for (k, v) in want {
            if f.get(k) != Some(&v) {
                let have = f
                    .get(k)
                    .map(|x| repr_list(x))
                    .unwrap_or_else(|| "None".into());
                refuse!(".SRCINFO {k} is {have}, expected {}", repr_list(&v));
            }
        }
        Ok(text)
    }

    fn taur_info(&self, server: &str) -> R<Option<Value>> {
        let p = self.run(
            &[
                tool("taurctl"),
                "--server".into(),
                server.into(),
                "--json".into(),
                "info".into(),
                PKG.into(),
            ],
            None,
            true,
        )?;
        let v: Value =
            serde_json::from_slice(&p.stdout).map_err(|e| Refused(format!("taurctl info: {e}")))?;
        Ok(v.get("results")
            .and_then(Value::as_array)
            .and_then(|r| r.first().cloned()))
    }

    fn served(&self, server: &str, name: &str, d: &Path) -> R<Vec<u8>> {
        let p = self.fetch(
            &format!("{server}/cgit/aur.git/plain/{name}?h={PKG}"),
            &d.join(format!("served-{}", name.trim_start_matches('.'))),
        )?;
        fs::read(&p).map_err(|e| Refused(e.to_string()))
    }

    fn publish(
        &self,
        ver: &str,
        dry_run: bool,
        out: Option<&Path>,
        server: &str,
        org: &str,
    ) -> R<&'static str> {
        if !Regex::new(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")
            .unwrap()
            .is_match(ver)
        {
            refuse!("VERSION must be X.Y.Z, not {}", repr(ver));
        }
        if !server.starts_with("https://") {
            refuse!("the TAUR server must be an https:// URL");
        }
        let slug = self.github_slug()?;
        let w = tempfile::Builder::new()
            .prefix("itcmdr-taur-")
            .tempdir()
            .map_err(|e| Refused(e.to_string()))?;
        let work = w.path();
        self.confirm_public(&slug, work)?;
        let commit = self.check_tag(ver)?;
        self.check_release(&slug, ver)?;
        let dl = work.join("download");
        fs::create_dir(&dl).map_err(|e| Refused(e.to_string()))?;
        let sums = self.verify_tarballs(&slug, ver, &commit, &dl)?;
        let recipe = work.join(PKG);
        fs::create_dir(&recipe).map_err(|e| Refused(e.to_string()))?;
        let pkgbuild = self.render(ver, &slug, &sums)?;
        write(&recipe.join("PKGBUILD"), pkgbuild.as_bytes())?;
        let info_text = self.srcinfo(&recipe, ver, &slug, &sums)?;
        write(&recipe.join(".SRCINFO"), info_text.as_bytes())?;
        let mut bad = scan::scan_file(&self.root, &recipe.join("PKGBUILD"));
        bad.extend(scan::scan_file(&self.root, &recipe.join(".SRCINFO")));
        if let Some(first) = bad.first() {
            refuse!("privacy scan: {first}");
        }
        let files: [(&str, Vec<u8>); 2] = [
            ("PKGBUILD", pkgbuild.into_bytes()),
            (".SRCINFO", info_text.into_bytes()),
        ];
        let data = archive(&files)?;
        let name = format!("{PKG}-{ver}-1.src.tar.gz");
        let path = work.join(&name);
        write(&path, &data)?;
        if let Some(out) = out {
            let dest = out.join(&name);
            if dest.exists() && fs::read(&dest).map(|d| d != data).unwrap_or(true) {
                refuse!(
                    "{} exists with other content; not overwriting it",
                    dest.display()
                );
            }
            fs::create_dir_all(out).map_err(|e| Refused(e.to_string()))?;
            write(&dest, &data)?;
            println!(
                "recipe archive: {} (sha256 {})",
                dest.display(),
                hex(&Sha256::digest(&data))
            );
        }

        let cur = self.taur_info(server)?;
        let full = format!("{ver}-1");
        let field = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        if let Some(c) = &cur {
            if field(c, "PackageBase").as_deref() != Some(PKG)
                || field(c, "Organization").as_deref() != Some(org)
            {
                let who = field(c, "Organization")
                    .filter(|s| !s.is_empty())
                    .or_else(|| field(c, "Maintainer"))
                    .unwrap_or_else(|| "None".into());
                refuse!("TAUR {PKG} belongs to {who}, not {org}");
            }
            if field(c, "Version").as_deref() == Some(full.as_str()) {
                let same = self.served(server, "PKGBUILD", work)? == files[0].1
                    && self.served(server, ".SRCINFO", work)? == files[1].1;
                if same {
                    println!(
                        "TAUR already has {PKG} {full} with this exact recipe; nothing to upload"
                    );
                    return Ok("unchanged");
                }
                refuse!("TAUR has {PKG} {full} with a different recipe; not replacing it (raise pkgrel by hand)");
            }
            let cv = field(c, "Version").unwrap_or_default();
            let r = self.run(&[tool("vercmp"), full.clone(), cv.clone()], None, true)?;
            if String::from_utf8_lossy(&r.stdout).trim() != "1" {
                refuse!(
                    "TAUR has {PKG} {}, which is not older than {full}",
                    field(c, "Version").unwrap_or_else(|| "None".into())
                );
            }
        }
        let cmd: Vec<String> = [
            tool("taurctl").as_str(),
            "--server",
            server,
            "pkg",
            "upload",
            &path.display().to_string(),
            "--org",
            org,
            "-y",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let now = cur
            .as_ref()
            .map(|c| field(c, "Version").unwrap_or_else(|| "None".into()))
            .unwrap_or_else(|| "none".into());
        println!(
            "{slug} v{ver} ({}) -> TAUR {server} {PKG} {full} (org {org}); TAUR now: {now}",
            head(&commit, 12)
        );
        if dry_run {
            println!("dry run: would run: {}", cmd.join(" "));
            println!("dry run: nothing was uploaded");
            return Ok("dry-run");
        }
        self.confirm_public(&slug, work)?; // again, immediately before the upload
        self.run(&cmd, None, true)?;
        let after = self.taur_info(server)?;
        let ok = after.as_ref().is_some_and(|a| {
            field(a, "Version").as_deref() == Some(full.as_str())
                && field(a, "Organization").as_deref() == Some(org)
        });
        if !ok {
            let shown = match &after {
                None => "None".to_string(),
                Some(a) => field(a, "Version").unwrap_or_else(|| "None".into()),
            };
            refuse!("after the upload TAUR reports {shown}; check {server}/packages/{PKG}");
        }
        if self.served(server, "PKGBUILD", work)? != files[0].1
            || self.served(server, ".SRCINFO", work)? != files[1].1
        {
            refuse!("TAUR serves a different PKGBUILD/.SRCINFO than was uploaded");
        }
        println!(
            "published {PKG} {full} to {server} (org {org}); served PKGBUILD and .SRCINFO verified"
        );
        Ok("published")
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn tarball(ver: &str, b: &str) -> String {
    format!("{b}-{ver}-linux-x86_64.tar.gz")
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn bytes_repr(b: &[u8]) -> String {
    let mut s = String::from("b'");
    for &c in b {
        match c {
            b'\\' => s.push_str("\\\\"),
            b'\'' => s.push_str("\\'"),
            0x20..=0x7e => s.push(c as char),
            _ => s.push_str(&format!("\\x{c:02x}")),
        }
    }
    s.push('\'');
    s
}

fn read_text(p: &Path) -> R<String> {
    fs::read_to_string(p).map_err(|e| Refused(format!("{}: {e}", p.display())))
}

fn write(p: &Path, data: &[u8]) -> R<()> {
    fs::write(p, data).map_err(|e| Refused(format!("{}: {e}", p.display())))
}

/// Packages in DIR without a matching non-empty .sig (scripts/check_pkg_sigs.py's pairing rule).
fn pair_problems(dist: &Path) -> Vec<(String, String)> {
    let mut names: Vec<PathBuf> = fs::read_dir(dist)
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    names.sort();
    let mut bad = vec![];
    for p in names {
        let n = p
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !p.is_file() || !(n.ends_with(".pkg.tar.zst") || n.ends_with(".pkg.zst")) {
            continue;
        }
        let sig = p.with_file_name(format!("{n}.sig"));
        if !sig.is_file() {
            bad.push((n.clone(), format!("missing signature {n}.sig")));
        } else if fs::metadata(&sig).map(|m| m.len() == 0).unwrap_or(true) {
            bad.push((n.clone(), format!("empty signature {n}.sig")));
        }
    }
    bad
}

/// Deterministic tar.gz with itcmdr-bin/PKGBUILD and itcmdr-bin/.SRCINFO only, byte-identical to the archive the
/// Python publisher wrote (tarfile USTAR: mode 644, uid/gid 0, mtime 0, "%06o\0 " checksum, 10240-byte records;
/// gzip mtime 0, OS 255, level 9).
fn archive(files: &[(&str, Vec<u8>)]) -> R<Vec<u8>> {
    let mut tar = Vec::new();
    for (name, data) in files {
        let mut h = tar::Header::new_ustar();
        h.set_path(format!("{PKG}/{name}"))
            .map_err(|e| Refused(e.to_string()))?;
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_mtime(0);
        h.set_uid(0);
        h.set_gid(0);
        h.set_entry_type(tar::EntryType::Regular);
        let b = h.as_mut_bytes();
        b[148..156].fill(b' ');
        let sum: u32 = b.iter().map(|&x| u32::from(x)).sum();
        b[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        tar.extend_from_slice(b);
        tar.extend_from_slice(data);
        tar.resize(tar.len().div_ceil(512) * 512, 0);
    }
    tar.resize(tar.len() + 1024, 0);
    tar.resize(tar.len().div_ceil(10240) * 10240, 0);
    let mut gz = flate2::GzBuilder::new()
        .mtime(0)
        .operating_system(255)
        .write(Vec::new(), flate2::Compression::best());
    gz.write_all(&tar).map_err(|e| Refused(e.to_string()))?;
    gz.finish().map_err(|e| Refused(e.to_string()))
}

fn main() {
    let mut dry_run = false;
    let mut out: Option<PathBuf> = None;
    let mut server = SERVER.to_string();
    let mut version: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--dry-run" => dry_run = true,
            "--out" => out = Some(args.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--server" => server = args.next().unwrap_or_else(|| usage()),
            "-h" | "--help" => {
                println!("{USAGE}");
                return;
            }
            s if s.starts_with("--out=") => out = Some(PathBuf::from(&s[6..])),
            s if s.starts_with("--server=") => server = s[9..].to_string(),
            s if s.starts_with("--") => usage(),
            s if version.is_none() => version = Some(s.to_string()),
            _ => usage(),
        }
    }
    let Some(version) = version else { usage() };
    let root = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
    let Some(root) = root else {
        eprintln!("publish-taur: run this inside the itcmdr git checkout");
        std::process::exit(1);
    };
    let ctx = Ctx { root };
    let v = version.strip_prefix('v').unwrap_or(&version);
    match ctx.publish(
        v,
        dry_run,
        out.as_deref(),
        server.trim_end_matches('/'),
        ORG,
    ) {
        Ok(_) => {}
        Err(Refused(e)) => {
            eprintln!("publish-taur: {e}");
            std::process::exit(1);
        }
    }
}

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}
