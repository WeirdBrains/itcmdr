#!/usr/bin/env python3
import os
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# Allowed IPv4 ranges: RFC 5737 TEST-NETs, loopback and the unspecified address
ALLOWED_IPS = [
    re.compile(r"^0\.0\.0\.0$"),
    re.compile(r"127(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}\b"),
    re.compile(r"192\.0\.2\.(?:25[0-5]|2[0-4]\d|1?\d?\d)\b"),
    re.compile(r"198\.51\.100\.(?:25[0-5]|2[0-4]\d|1?\d?\d)\b"),
    re.compile(r"203\.0\.113\.(?:25[0-5]|2[0-4]\d|1?\d?\d)\b"),
]
IPV4_RE = re.compile(
    r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b"
)

# For hostnames: disallow *.local except example.local and local-only file names
# such as site.local.json / banned.local.txt / *.local.md
LOCAL_DOMAIN_RE = re.compile(r"\b(?!example\.local)[A-Za-z0-9-]+\.local\b(?!\.(?:json|txt|md)\b)", re.IGNORECASE)

# Heuristic hostnames like UPPER-ALNUM with a dash and at least one digit in the suffix
# Examples (placeholders only): WS-01, HOST-1A2B3
HOSTNAME_HEURISTIC = re.compile(r"\b[A-Z]{2,8}-[A-Z0-9]*\d[A-Z0-9]*\b")

# MAC address patterns
MAC_RE = re.compile(r"\b([0-9A-Fa-f]{2}([-:])){5}[0-9A-Fa-f]{2}\b")

ALLOWED_TOKENS = {"SHA-256", "LICENSE-2", "ALPN-01", "HTTP-01", "DNS-01", "UTF-8"}  # LICENSE-2: apache.org LICENSE-2.0 URL (vendored cargokit); ACME challenge names (RFC 8555/8737); UTF-8: the vendored weirdnet-release source

TEXT_EXTS = {
    ".rs", ".toml", ".md", ".yml", ".yaml", ".json", ".ps1", ".psd1", ".psm1",
    ".dart", ".proto", ".sh", ".bat", ".iss", ".txt", ".py", ".ts", ".tsx",
    ".xml", ".svg", ".desktop",
}

# Branding assets (v0.14.3): in .xml/.svg files the only URLs allowed are the fixed XML namespaces
# schemas.android.com (Android resources) and www.w3.org (SVG). Any other host fails the scan.
URL_RE = re.compile(r"https?://([A-Za-z0-9.-]+)")
NAMESPACE_EXTS = {".xml", ".svg"}
ALLOWED_NAMESPACE_HOSTS = {"schemas.android.com", "www.w3.org"}

SKIP_DIRS = {".git", ".idea", "third_party", "target", "build", "dist", ".dart_tool", "node_modules", "installer/out"}
SKIP_FILES = {".gitignore", "testResults.xml", "banned.local.txt", "HANDOVER.local.md"}  # gitignored private files

def is_allowed_ip(s: str) -> bool:
    return any(p.search(s) for p in ALLOWED_IPS)

def scan_file(path: Path):
    violations = []
    try:
        data = path.read_text(encoding="utf-8", errors="strict")
    except Exception:
        # Skip binary or unreadable files
        return violations
    # Check for banned literals provided locally (gitignored)
    banned_file = ROOT / "config" / "banned.local.txt"
    if banned_file.exists():
        try:
            banned = [ln.strip() for ln in banned_file.read_text(encoding="utf-8", errors="ignore").splitlines() if ln.strip() and not ln.strip().startswith("#")]
            for b in banned:
                # "re:<regex>" lines are regular expressions (e.g. word boundaries); others are literals
                if b.startswith("re:"):
                    if re.search(b[3:], data):
                        violations.append((path, f"BANNED pattern found: {b[3:]!r}"))
                elif b in data:
                    violations.append((path, f"BANNED literal found: {b!r}"))
        except Exception:
            pass

    # IP checks
    for m in IPV4_RE.finditer(data):
        if not is_allowed_ip(m.group(0)):
            violations.append((path, f"Non-doc IPv4 found: {m.group(0)}"))

    # .local domains
    for m in LOCAL_DOMAIN_RE.finditer(data):
        violations.append((path, f"Disallowed .local domain: {m.group(0)}"))

    # Heuristic hostnames
    for m in HOSTNAME_HEURISTIC.finditer(data):
        token = m.group(0)
        if re.fullmatch(r"(WS|PRN|SCAN)-\d{2,3}", token) or token in {"RCU-01"}:
            continue
        # Check ids that name a TCP port (NET-SERVER-TCP-445), not a host
        if re.fullmatch(r"TCP-\d{1,5}", token):
            continue
        if token in ALLOWED_TOKENS:
            continue
        violations.append((path, f"Suspicious hostname-like token: {token}"))

    # URLs in XML/SVG assets: only the namespace hosts
    if path.suffix.lower() in NAMESPACE_EXTS:
        for m in URL_RE.finditer(data):
            if m.group(1).lower() not in ALLOWED_NAMESPACE_HOSTS:
                violations.append((path, f"Disallowed URL host in asset: {m.group(1)}"))

    # MACs
    for m in MAC_RE.finditer(data):
        violations.append((path, f"MAC address found: {m.group(0)}"))

    return violations

def main():
    root = ROOT
    violations = []
    for dirpath, dirnames, filenames in os.walk(root):
        dp = Path(dirpath)
        # prune
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS]
        for fn in filenames:
            p = dp / fn
            if p.suffix.lower() not in TEXT_EXTS:
                # Best-effort: treat small, extensionless files as text
                if p.suffix == "" and p.stat().st_size < 512_000:
                    pass
                else:
                    continue
            if p.resolve() == Path(__file__).resolve() or p.name in SKIP_FILES:
                continue
            violations.extend(scan_file(p))
    if violations:
        print("Found potential site-specific content:")
        for path, msg in violations:
            print(f" - {path.relative_to(root)}: {msg}")
        print("\nFailing. Use placeholders (example.local, SERVER01, 192.0.2.x/198.51.100.x/203.0.113.x).", file=sys.stderr)
        sys.exit(2)
    print("OK: no site-specific strings detected.")

if __name__ == "__main__":
    main()

