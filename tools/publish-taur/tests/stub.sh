#!/bin/sh
# Test stand-in for gh, curl, taurctl and vercmp (linked under those names). State lives in $STUB_STATE:
#   urls/<sha256 of URL>  file served for URL      visibility  one gh answer per line (@NONE: gh fails)
#   release.json          gh release view answer   taur.json   the TAUR package (absent: none)
#   upload_exit, corrupt_served, served_version, want_version, server: upload behaviour
# Every call is appended to calls.log (tab-separated).
state=$STUB_STATE
name=$(basename "$0")
{ printf '%s' "$name"; for a in "$@"; do printf '\t%s' "$a"; done; printf '\n'; } >> "$state/calls.log"
key() { printf '%s' "$1" | sha256sum | cut -c1-64; }
case $name in
  curl)
    dest=; anon=0; prev=; netrc=; for a in "$@"; do
      [ "$prev" = -o ] && dest=$a; [ "$prev" = --netrc-file ] && netrc=$a; [ "$a" = -q ] && anon=1; prev=$a; url=$a
    done
    { [ $anon = 1 ] && [ "$netrc" = /dev/null ]; } || { echo "curl must be anonymous" >&2; exit 98; }
    src=$state/urls/$(key "$url")
    [ -f "$src" ] || { echo "curl: (22) The requested URL returned error: 404" >&2; exit 22; }
    cp "$src" "$dest" ;;
  gh)
    if [ "$1 $2" = "repo view" ]; then
      v=$(head -n 1 "$state/visibility")
      if [ "$(wc -l < "$state/visibility")" -gt 1 ]; then tail -n +2 "$state/visibility" > "$state/vis.tmp" && mv "$state/vis.tmp" "$state/visibility"; fi
      [ "$v" = @NONE ] && { echo "gh: authentication required" >&2; exit 4; }
      printf '%s\n' "$v"
    elif [ "$1 $2" = "release view" ]; then
      [ -f "$state/release.json" ] || { echo "release not found" >&2; exit 1; }
      cat "$state/release.json"
    else exit 9; fi ;;
  vercmp)
    if [ "$1" = "$2" ]; then echo 0
    elif [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | head -n 1)" = "$2" ]; then echo 1
    else echo -1; fi ;;
  taurctl)
    case ${TAURCTL_CONFIG_DIR:-} in "$state"*) ;; *) echo "real taurctl config" >&2; exit 97 ;; esac
    up=; prev=; info=0; for a in "$@"; do [ "$prev" = upload ] && up=$a; [ "$a" = info ] && info=1; prev=$a; done
    if [ $info = 1 ]; then
      if [ -f "$state/taur.json" ]; then printf '{"resultcount": 1, "results": [%s]}\n' "$(cat "$state/taur.json")"
      else echo '{"resultcount": 0, "results": []}'; fi
    elif [ -n "$up" ]; then
      [ -f "$state/upload_exit" ] && { echo "not signed in" >&2; exit "$(cat "$state/upload_exit")"; }
      x=$state/extract; rm -rf "$x"; mkdir -p "$x"; tar -xzf "$up" -C "$x"
      for f in "$x"/*/* "$x"/*/.[!.]*; do
        [ -f "$f" ] || continue; b=$(basename "$f")
        cp "$f" "$state/served-$b"; [ -f "$state/corrupt_served" ] && printf '#' >> "$state/served-$b"
        cp "$state/served-$b" "$state/urls/$(key "$(cat "$state/server")/cgit/aur.git/plain/$b?h=itcmdr-bin")"
      done
      v=$(cat "$state/served_version" 2>/dev/null || cat "$state/want_version")
      printf '{"PackageBase": "itcmdr-bin", "Name": "itcmdr-bin", "Version": "%s", "Organization": "WeirdBrains", "Maintainer": "m3talsmith"}' "$v" > "$state/taur.json"
    else exit 9; fi ;;
  *) exit 9 ;;
esac
