//! The privacy scan of scripts/scan_repo.py (`scan_file`) for the rendered recipe files. Keep the rules in step
//! with that script: banned literals and `re:` patterns from the gitignored config/banned.local.txt, IPv4
//! addresses outside the documentation ranges, `.local` hostnames, hostname-like tokens and MAC addresses.

use regex::Regex;
use std::fs;
use std::path::Path;

/// Tokens the hostname heuristic allows (scripts/scan_repo.py ALLOWED_TOKENS).
const ALLOWED_TOKENS: [&str; 6] = [
    "SHA-256",
    "LICENSE-2",
    "ALPN-01",
    "HTTP-01",
    "DNS-01",
    "UTF-8",
];

fn repr(s: &str) -> String {
    super::repr(s)
}

fn allowed_ip(s: &str) -> bool {
    let pats = [
        r"^0\.0\.0\.0$",
        r"127(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}\b",
        r"192\.0\.2\.(?:25[0-5]|2[0-4]\d|1?\d?\d)\b",
        r"198\.51\.100\.(?:25[0-5]|2[0-4]\d|1?\d?\d)\b",
        r"203\.0\.113\.(?:25[0-5]|2[0-4]\d|1?\d?\d)\b",
    ];
    pats.iter().any(|p| Regex::new(p).unwrap().is_match(s))
}

/// `\b(?!example\.local)[A-Za-z0-9-]+\.local\b(?!\.(?:json|txt|md)\b)`, case-insensitive, without look-around.
fn local_domains(data: &str) -> Vec<String> {
    let re = Regex::new(r"(?i)\b[A-Za-z0-9-]+\.local\b").unwrap();
    let after = Regex::new(r"(?i)^\.(?:json|txt|md)\b").unwrap();
    let mut out = vec![];
    let mut pos = 0;
    while pos <= data.len() {
        let Some(m) = re.find_at(data, pos) else {
            break;
        };
        let rest = &data[m.start()..];
        let starts_example = rest.len() >= 13
            && rest.is_char_boundary(13)
            && rest[..13].eq_ignore_ascii_case("example.local");
        if !starts_example && !after.is_match(&data[m.end()..]) {
            out.push(m.as_str().to_string());
            pos = m.end();
        } else {
            // Python tries the next start position.
            pos = m.start()
                + data[m.start()..]
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(1);
        }
    }
    out
}

/// Problems in FILE (empty: clean). Unreadable or non-UTF-8 files are skipped, as in scan_repo.py.
pub fn scan_file(root: &Path, path: &Path) -> Vec<String> {
    let mut v = vec![];
    let Ok(data) = fs::read_to_string(path) else {
        return v;
    };
    // Banned literals provided locally (gitignored); "re:<regex>" lines are regular expressions.
    if let Ok(text) = fs::read_to_string(root.join("config").join("banned.local.txt")) {
        for b in text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            if let Some(p) = b.strip_prefix("re:") {
                match Regex::new(p) {
                    Ok(re) => {
                        if re.is_match(&data) {
                            v.push(format!("BANNED pattern found: {}", repr(p)));
                        }
                    }
                    Err(_) => break, // scan_repo.py stops reading the banned list on an error
                }
            } else if data.contains(b) {
                v.push(format!("BANNED literal found: {}", repr(b)));
            }
        }
    }
    let ipv4 = Regex::new(r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b")
        .unwrap();
    for m in ipv4.find_iter(&data) {
        if !allowed_ip(m.as_str()) {
            v.push(format!("Non-doc IPv4 found: {}", m.as_str()));
        }
    }
    for d in local_domains(&data) {
        v.push(format!("Disallowed .local domain: {d}"));
    }
    let host = Regex::new(r"\b[A-Z]{2,8}-[A-Z0-9]*\d[A-Z0-9]*\b").unwrap();
    let ok_id = Regex::new(r"^(?:(?:WS|PRN|SCAN)-\d{2,3}|RCU-01|TCP-\d{1,5})$").unwrap();
    for m in host.find_iter(&data) {
        let t = m.as_str();
        if ok_id.is_match(t) || ALLOWED_TOKENS.contains(&t) {
            continue;
        }
        v.push(format!("Suspicious hostname-like token: {t}"));
    }
    let mac = Regex::new(r"\b([0-9A-Fa-f]{2}([-:])){5}[0-9A-Fa-f]{2}\b").unwrap();
    for m in mac.find_iter(&data) {
        v.push(format!("MAC address found: {}", m.as_str()));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(text: &str) -> Vec<String> {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f");
        fs::write(&p, text).unwrap();
        scan_file(d.path(), &p)
    }

    #[test]
    fn documentation_values_pass() {
        assert!(scan("url=https://example.local 192.0.2.7 127.0.0.1 0.0.0.0 WS-01 RCU-01 SHA-256 UTF-8 site.local.json").is_empty());
    }

    #[test]
    fn site_values_fail() {
        // Built at run time so the repository scan does not flag this file.
        let (ip, dom, host, mac) = (
            ["10", "1", "2", "3"].join("."),
            ["nas", "local"].join("."),
            ["HOST", "1A2B3"].join("-"),
            ["aa", "bb", "cc", "dd", "ee", "ff"].join(":"),
        );
        let v = scan(&format!("{ip} {dom} {host} {mac}"));
        assert_eq!(
            v,
            [
                format!("Non-doc IPv4 found: {ip}"),
                format!("Disallowed .local domain: {dom}"),
                format!("Suspicious hostname-like token: {host}"),
                format!("MAC address found: {mac}"),
            ]
        );
    }

    #[test]
    fn banned_list() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("config")).unwrap();
        fs::write(
            d.path().join("config/banned.local.txt"),
            "# comment\nAcme Corp\nre:\\bsecret\\d\n",
        )
        .unwrap();
        let p = d.path().join("f");
        fs::write(&p, "made by Acme Corp, secret7").unwrap();
        assert_eq!(
            scan_file(d.path(), &p),
            [
                "BANNED literal found: 'Acme Corp'",
                "BANNED pattern found: '\\\\bsecret\\\\d'"
            ]
        );
    }
}
