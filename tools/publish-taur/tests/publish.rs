//! publish-taur against stub gh, curl, taurctl and vercmp (tests/stub.sh); real git and makepkg; never the
//! real taurctl config (TAURCTL_CONFIG_DIR is a temp dir) and never the network. Skipped without makepkg or git.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

const VER: &str = "1.4.0";
const SLUG: &str = "WeirdBrains/itcmdr";
const SERVER: &str = "https://taur.test";
const BINS: [&str; 2] = ["itcmdr-cli", "itcmdr-admin"];

fn gh_base() -> String {
    format!("https://github.com/{SLUG}/releases/download/v{VER}")
}
fn tarball(b: &str) -> String {
    format!("{b}-{VER}-linux-x86_64.tar.gz")
}
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
fn have(cmd: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {cmd}")])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn tgz(top: &str, files: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut t = tar::Builder::new(gz);
    let mut d = tar::Header::new_gnu();
    d.set_path(top).unwrap();
    d.set_entry_type(tar::EntryType::Directory);
    d.set_mode(0o755);
    d.set_size(0);
    d.set_cksum();
    t.append(&d, &[][..]).unwrap();
    for (n, data) in files {
        let mut h = tar::Header::new_gnu();
        h.set_path(format!("{top}/{n}")).unwrap();
        h.set_size(data.len() as u64);
        h.set_mode(0o755);
        h.set_cksum();
        t.append(&h, &data[..]).unwrap();
    }
    t.into_inner().unwrap().finish().unwrap()
}

struct Fx {
    _tmp: tempfile::TempDir,
    tmp: PathBuf,
    state: PathBuf,
    repo: PathBuf,
    commit: String,
    assets: Vec<(String, u64)>,
    release: Option<Value>,
    taur: Option<Value>,
    visibility: Vec<String>,
}

struct Run {
    code: i32,
    out: String,
    err: String,
}

impl Run {
    fn outcome(&self) -> &str {
        if self.code != 0 {
            "refused"
        } else if self.out.contains("dry run: nothing was uploaded") {
            "dry-run"
        } else if self
            .out
            .contains("with this exact recipe; nothing to upload")
        {
            "unchanged"
        } else if self.out.lines().any(|l| l.starts_with("published ")) {
            "published"
        } else {
            "?"
        }
    }
}

impl Fx {
    fn new() -> Option<Fx> {
        if !have("makepkg") || !have("git") {
            eprintln!("skipped: needs makepkg and git");
            return None;
        }
        let t = tempfile::Builder::new()
            .prefix("test-publish-taur-")
            .tempdir()
            .unwrap();
        let tmp = t.path().to_path_buf();
        let state = tmp.join("stub");
        fs::create_dir_all(state.join("bin")).unwrap();
        fs::create_dir_all(state.join("urls")).unwrap();
        fs::create_dir(state.join("taurctl-config")).unwrap();
        let stub = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/stub.sh");
        for n in ["gh", "curl", "taurctl", "vercmp"] {
            std::os::unix::fs::symlink(&stub, state.join("bin").join(n)).unwrap();
        }
        // A repo whose origin is GitHub-shaped; the tag check goes through a local bare remote.
        let repo = tmp.join("repo");
        let bare = tmp.join("origin.git");
        fs::create_dir(&repo).unwrap();
        let g = |args: &[&str]| git(&repo, args);
        Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&bare)
            .status()
            .unwrap();
        g(&["init", "-q", "-b", "main"]);
        let tpl =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/arch/itcmdr-bin/PKGBUILD");
        fs::create_dir_all(repo.join("packaging/arch/itcmdr-bin")).unwrap();
        fs::copy(&tpl, repo.join("packaging/arch/itcmdr-bin/PKGBUILD")).unwrap();
        g(&["add", "-A"]);
        g(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "release",
        ]);
        g(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "tag",
            "-a",
            &format!("v{VER}"),
            "-m",
            &format!("v{VER}"),
        ]);
        g(&[
            "remote",
            "add",
            "origin",
            &format!("git@github.com:{SLUG}.git"),
        ]);
        g(&[
            "config",
            &format!("url.{}.insteadOf", bare.display()),
            &format!("git@github.com:{SLUG}.git"),
        ]);
        g(&["push", "-q", "origin", "main", &format!("v{VER}")]);
        let commit = g(&["rev-parse", &format!("v{VER}^{{commit}}")]);
        let mut fx = Fx {
            _tmp: t,
            tmp,
            state,
            repo,
            commit,
            assets: vec![],
            release: None,
            taur: None,
            visibility: vec!["PUBLIC".into()],
        };
        for b in BINS {
            fx.add_tarball(b, VER, None, &[]);
        }
        fx.write_sums(&[]);
        fx.put(
            &format!("https://api.github.com/repos/{SLUG}"),
            json!({"full_name": SLUG, "private": false, "visibility": "public"})
                .to_string()
                .as_bytes(),
        );
        fx.release = Some(fx.release_json());
        fs::write(fx.state.join("server"), SERVER).unwrap();
        fs::write(fx.state.join("want_version"), format!("{VER}-1")).unwrap();
        Some(fx)
    }

    fn url_path(&self, url: &str) -> PathBuf {
        self.state
            .join("urls")
            .join(hex(&Sha256::digest(url.as_bytes())))
    }
    fn put(&self, url: &str, data: &[u8]) {
        fs::write(self.url_path(url), data).unwrap();
    }
    fn unput(&self, url: &str) {
        let _ = fs::remove_file(self.url_path(url));
    }

    fn add_tarball(&mut self, b: &str, ver: &str, commit: Option<&str>, extra: &[(&str, Vec<u8>)]) {
        let top = format!("{b}-{VER}-linux-x86_64");
        let mut binary = b"\x7fELF...".to_vec();
        binary.extend(
            format!(
                "ITCMDR-BUILD v={ver} commit={} help=93f60d64f75dfdc7 END",
                commit.unwrap_or(&self.commit)
            )
            .as_bytes(),
        );
        let mut files = vec![("README.txt", b"readme\n".to_vec()), (b, binary)];
        files.extend(extra.iter().cloned());
        let data = tgz(&top, &files);
        self.put(&format!("{}/{}", gh_base(), tarball(b)), &data);
        self.set_asset(&tarball(b), data.len() as u64);
    }

    fn set_asset(&mut self, name: &str, size: u64) {
        match self.assets.iter_mut().find(|a| a.0 == name) {
            Some(a) => a.1 = size,
            None => self.assets.push((name.to_string(), size)),
        }
    }

    fn write_sums(&mut self, over: &[(&str, &str)]) {
        let mut lines = String::new();
        for (n, _) in self.assets.clone() {
            if n == "SHA256SUMS" {
                continue;
            }
            let h = hex(&Sha256::digest(
                fs::read(self.url_path(&format!("{}/{n}", gh_base()))).unwrap(),
            ));
            let h = over
                .iter()
                .find(|o| o.0 == n)
                .map(|o| o.1.to_string())
                .unwrap_or(h);
            lines.push_str(&format!("{h}  {n}\n"));
        }
        self.put(&format!("{}/SHA256SUMS", gh_base()), lines.as_bytes());
        self.set_asset("SHA256SUMS", lines.len() as u64);
    }

    fn release_json(&self) -> Value {
        json!({"tagName": format!("v{VER}"), "isDraft": false,
               "assets": self.assets.iter().map(|(n, s)| json!({"name": n, "size": s})).collect::<Vec<_>>()})
    }

    fn save_state(&self) {
        match &self.release {
            Some(r) => fs::write(self.state.join("release.json"), r.to_string()).unwrap(),
            None => {
                let _ = fs::remove_file(self.state.join("release.json"));
            }
        }
        match &self.taur {
            Some(t) => fs::write(self.state.join("taur.json"), t.to_string()).unwrap(),
            None => {
                let _ = fs::remove_file(self.state.join("taur.json"));
            }
        }
        fs::write(
            self.state.join("visibility"),
            self.visibility.join("\n") + "\n",
        )
        .unwrap();
        fs::write(self.state.join("calls.log"), "").unwrap();
    }

    /// Re-read what the stubs changed (TAUR after an upload).
    fn load_state(&mut self) {
        self.taur = fs::read_to_string(self.state.join("taur.json"))
            .ok()
            .map(|t| serde_json::from_str(&t).unwrap());
    }

    fn flag(&self, name: &str, on: Option<&str>) {
        let p = self.state.join(name);
        match on {
            Some(v) => fs::write(p, v).unwrap(),
            None => {
                let _ = fs::remove_file(p);
            }
        }
    }

    fn exec(&self, args: &[String]) -> Run {
        let bin = self.state.join("bin");
        let o = Command::new(env!("CARGO_BIN_EXE_publish-taur"))
            .args(args)
            .current_dir(&self.repo)
            .env("ITCMDR_GH", bin.join("gh"))
            .env("ITCMDR_CURL", bin.join("curl"))
            .env("ITCMDR_TAURCTL", bin.join("taurctl"))
            .env("ITCMDR_VERCMP", bin.join("vercmp"))
            .env("STUB_STATE", &self.state)
            .env("TAURCTL_CONFIG_DIR", self.state.join("taurctl-config"))
            .output()
            .unwrap();
        Run {
            code: o.status.code().unwrap_or(-1),
            out: String::from_utf8_lossy(&o.stdout).into(),
            err: String::from_utf8_lossy(&o.stderr).into(),
        }
    }

    fn go_args(&self, extra: &[&str]) -> Run {
        self.save_state();
        let mut args: Vec<String> = extra.iter().map(|s| s.to_string()).collect();
        args.extend([VER.to_string(), "--server".into(), SERVER.into()]);
        self.exec(&args)
    }

    fn go(&self) -> Run {
        self.go_args(&[])
    }

    fn calls(&self, tool: &str) -> Vec<Vec<String>> {
        fs::read_to_string(self.state.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.split('\t').map(str::to_string).collect::<Vec<_>>())
            .filter(|c| c[0] == tool)
            .collect()
    }

    fn uploads(&self) -> Vec<Vec<String>> {
        self.calls("taurctl")
            .into_iter()
            .filter(|c| c.iter().any(|a| a == "upload"))
            .collect()
    }

    fn refuse(&self, extra: &[&str], pattern: &str) {
        let r = self.go_args(extra);
        assert_eq!(
            r.code, 1,
            "expected a refusal containing {pattern:?}, got {}: {}{}",
            r.code, r.out, r.err
        );
        let re = regex::Regex::new(pattern).unwrap();
        assert!(
            re.is_match(&r.err),
            "stderr {:?} does not match {pattern:?}",
            r.err
        );
        assert!(
            self.uploads().is_empty(),
            "a refused publish must not upload"
        );
    }

    fn git(&self, args: &[&str]) -> String {
        git(&self.repo, args)
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

macro_rules! fixture {
    () => {
        match Fx::new() {
            Some(f) => f,
            None => return,
        }
    };
}

#[test]
fn dry_run_checks_everything_and_uploads_nothing() {
    let fx = fixture!();
    let r = fx.go_args(&["--dry-run"]);
    assert_eq!(r.outcome(), "dry-run", "{}{}", r.out, r.err);
    assert!(fx.uploads().is_empty());
    let gh = fx.calls("gh");
    assert!(gh.iter().any(|c| c[1..3] == ["repo", "view"]));
    assert!(fx
        .calls("taurctl")
        .iter()
        .any(|c| c.iter().any(|a| a == "info")));
    assert!(
        gh.iter().all(|c| c[1] == "repo" || c[1] == "release"),
        "gh only reads"
    );
}

#[test]
fn publishes_exact_recipe_and_verifies() {
    let fx = fixture!();
    let r = fx.go();
    assert_eq!(r.outcome(), "published", "{}{}", r.out, r.err);
    let up = fx.uploads();
    assert_eq!(up.len(), 1);
    assert_eq!(up[0][1..5], ["--server", SERVER, "pkg", "upload"]);
    assert_eq!(up[0][6..], ["--org", "WeirdBrains", "-y"]);
    assert_eq!(
        fx.calls("gh")
            .iter()
            .filter(|c| c[1..3] == ["repo", "view"])
            .count(),
        2,
        "public checked twice"
    );
    let served = fs::read_to_string(fx.state.join("served-.SRCINFO")).unwrap();
    assert!(served.contains(&format!("pkgver = {VER}")));
    assert!(served.contains(&format!(
        "source = {}/itcmdr-cli-{VER}-linux-x86_64.tar.gz",
        gh_base()
    )));
    assert!(!fs::read_to_string(fx.state.join("served-PKGBUILD"))
        .unwrap()
        .contains("SKIP"));
}

#[test]
fn archive_holds_only_pkgbuild_and_srcinfo() {
    let fx = fixture!();
    let out = fx.tmp.join("out");
    let r = fx.go_args(&["--dry-run", "--out", out.to_str().unwrap()]);
    assert_eq!(r.outcome(), "dry-run", "{}{}", r.out, r.err);
    let data = fs::read(out.join(format!("itcmdr-bin-{VER}-1.src.tar.gz"))).unwrap();
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(&data[..]));
    let mut names = vec![];
    for e in ar.entries().unwrap() {
        let e = e.unwrap();
        let h = e.header();
        assert!(h.uid().unwrap() == 0 && h.mtime().unwrap() == 0 && h.entry_type().is_file());
        names.push(e.path().unwrap().display().to_string());
    }
    names.sort();
    assert_eq!(names, ["itcmdr-bin/.SRCINFO", "itcmdr-bin/PKGBUILD"]);
}

#[test]
fn not_public_never_uploads() {
    let mut fx = fixture!();
    for vis in ["PRIVATE", "INTERNAL", "", "@NONE"] {
        fx.visibility = vec![vis.into()];
        fx.refuse(&[], "not confirmed PUBLIC");
    }
}

#[test]
fn anonymous_api_must_say_public() {
    let fx = fixture!();
    let api = format!("https://api.github.com/repos/{SLUG}");
    for meta in [
        json!({"full_name": SLUG, "private": true, "visibility": "private"}),
        json!({"full_name": SLUG, "visibility": "public"}),
        json!({"full_name": "Other/x", "private": false, "visibility": "public"}),
    ] {
        fx.put(&api, meta.to_string().as_bytes());
        fx.refuse(&[], "does not report");
    }
    fx.unput(&api);
    fx.refuse(&[], "not visible anonymously");
}

#[test]
fn visibility_rechecked_right_before_upload() {
    let mut fx = fixture!();
    fx.visibility = vec!["PUBLIC".into(), "PRIVATE".into()];
    fx.refuse(&[], "not confirmed PUBLIC");
    assert_eq!(
        fx.calls("gh")
            .iter()
            .filter(|c| c[1..3] == ["repo", "view"])
            .count(),
        2
    );
}

#[test]
fn release_must_be_published_and_complete() {
    let mut fx = fixture!();
    fx.release = None;
    fx.refuse(&[], "release not found");
    let mut r = fx.release_json();
    r["isDraft"] = json!(true);
    fx.release = Some(r);
    fx.refuse(&[], "not a published GitHub release");
    let mut r = fx.release_json();
    r["assets"] = json!(r["assets"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["name"] != "SHA256SUMS")
        .cloned()
        .collect::<Vec<_>>());
    fx.release = Some(r);
    fx.refuse(&[], "lacks SHA256SUMS");
}

#[test]
fn package_asset_without_signature_refused() {
    let mut fx = fixture!();
    let pkg = format!("itcmdr-bin-{VER}-1-x86_64.pkg.tar.zst");
    for sig in [None, Some(0)] {
        let mut r = fx.release_json();
        let a = r["assets"].as_array_mut().unwrap();
        a.push(json!({"name": pkg, "size": 10}));
        if let Some(s) = sig {
            a.push(json!({"name": format!("{pkg}.sig"), "size": s}));
        }
        fx.release = Some(r);
        fx.refuse(&[], r"no non-empty .*\.sig");
    }
    let mut r = fx.release_json();
    let a = r["assets"].as_array_mut().unwrap();
    a.push(json!({"name": "x.pkg.zst", "size": 3}));
    a.push(json!({"name": "x.pkg.zst.sig", "size": 119}));
    fx.release = Some(r);
    assert_eq!(fx.go_args(&["--dry-run"]).outcome(), "dry-run");
}

#[test]
fn checksum_mismatch_refused() {
    let mut fx = fixture!();
    let zero = "0".repeat(64);
    fx.write_sums(&[(&tarball("itcmdr-cli"), &zero)]);
    fx.release = Some(fx.release_json());
    fx.refuse(&[], "does not match SHA256SUMS");
}

#[test]
fn wrong_stamp_refused() {
    let mut fx = fixture!();
    let other = "a".repeat(40);
    for (ver, commit) in [(VER, Some(other.as_str())), ("1.3.0", None)] {
        fx.add_tarball("itcmdr-admin", ver, commit, &[]);
        fx.write_sums(&[]);
        fx.release = Some(fx.release_json());
        fx.refuse(&[], "is not stamped");
    }
}

#[test]
fn unexpected_tarball_member_refused() {
    let mut fx = fixture!();
    fx.add_tarball("itcmdr-cli", VER, None, &[("notes.txt", b"x".to_vec())]);
    fx.write_sums(&[]);
    fx.release = Some(fx.release_json());
    fx.refuse(&[], "expected");
}

#[test]
fn tag_must_be_annotated_and_on_origin() {
    let fx = fixture!();
    let tag = format!("v{VER}");
    fx.git(&["tag", "-d", &tag]);
    fx.git(&["tag", &tag]);
    fx.refuse(&[], "not an annotated tag");
    fx.git(&["tag", "-d", &tag]);
    fx.git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "later",
    ]);
    fx.git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "tag",
        "-a",
        &tag,
        "-m",
        "moved",
    ]);
    fx.refuse(&[], "origin's v1.4.0 is not at");
}

#[test]
fn same_version_same_recipe_is_unchanged() {
    let mut fx = fixture!();
    assert_eq!(fx.go().outcome(), "published");
    fx.load_state();
    let r = fx.go();
    assert_eq!(r.outcome(), "unchanged", "{}{}", r.out, r.err);
    assert!(fx.uploads().is_empty());
}

#[test]
fn same_version_different_recipe_refused() {
    let mut fx = fixture!();
    fx.flag("corrupt_served", Some("1"));
    let r = fx.go();
    assert_eq!(r.code, 1);
    assert!(r.err.contains("serves a different"), "{}", r.err);
    fx.load_state();
    fx.flag("corrupt_served", None);
    fx.refuse(&[], "different recipe; not replacing");
}

#[test]
fn newer_or_foreign_taur_package_refused() {
    let mut fx = fixture!();
    fx.taur = Some(
        json!({"PackageBase": "itcmdr-bin", "Version": "1.5.0-1", "Organization": "WeirdBrains"}),
    );
    fx.refuse(&[], "not older than");
    fx.taur =
        Some(json!({"PackageBase": "itcmdr-bin", "Version": "1.0.0-1", "Organization": "someone"}));
    fx.refuse(&[], "belongs to someone");
}

#[test]
fn older_taur_package_is_updated() {
    let mut fx = fixture!();
    fx.taur = Some(
        json!({"PackageBase": "itcmdr-bin", "Version": "1.3.0-1", "Organization": "WeirdBrains"}),
    );
    assert_eq!(fx.go().outcome(), "published");
}

#[test]
fn upload_failure_and_bad_verification_reported() {
    let fx = fixture!();
    fx.flag("upload_exit", Some("3"));
    let r = fx.go();
    assert_eq!(r.code, 1);
    assert!(r.err.contains("not signed in"), "{}", r.err);
    fx.flag("upload_exit", None);
    fx.flag("served_version", Some("1.3.0-1"));
    let r = fx.go();
    assert_eq!(r.code, 1);
    assert!(
        r.err.contains("after the upload TAUR reports 1.3.0-1"),
        "{}",
        r.err
    );
}

#[test]
fn out_never_overwrites_different_content() {
    let fx = fixture!();
    let out = fx.tmp.join("out");
    fs::create_dir(&out).unwrap();
    let dest = out.join(format!("itcmdr-bin-{VER}-1.src.tar.gz"));
    fs::write(&dest, b"other").unwrap();
    let o = out.to_str().unwrap();
    fx.refuse(&["--out", o], "not overwriting");
    assert_eq!(fs::read(&dest).unwrap(), b"other");
    fs::remove_file(&dest).unwrap();
    assert_eq!(fx.go_args(&["--dry-run", "--out", o]).outcome(), "dry-run");
    let first = fs::read(&dest).unwrap();
    assert_eq!(fx.go_args(&["--dry-run", "--out", o]).outcome(), "dry-run");
    assert_eq!(fs::read(&dest).unwrap(), first, "deterministic");
}

#[test]
fn bad_inputs_refused() {
    let fx = fixture!();
    fx.save_state();
    let r = fx.exec(&["1.4".into(), "--server".into(), SERVER.into()]);
    assert!(r.code == 1 && r.err.contains("X.Y.Z"), "{}", r.err);
    let r = fx.exec(&[VER.into(), "--server".into(), "http://taur.test".into()]);
    assert!(r.code == 1 && r.err.contains("https"), "{}", r.err);
    fx.git(&["remote", "set-url", "origin", "https://gitlab.com/x/y.git"]);
    fx.refuse(&[], "not a GitHub repository");
}

#[test]
fn exit_code_when_refused() {
    let mut fx = fixture!();
    fx.visibility = vec!["PRIVATE".into()];
    assert_eq!(fx.go().code, 1);
    let _ = std::io::stderr().flush();
}
