#!/usr/bin/env bash
#
# kept-download.sh -- a release file with a known checksum, kept for when the
# host is down.
#
#   kept-download.sh URL SHA256 KEPT_DIR [NAME]
#
# Leaves the verified file in KEPT_DIR under NAME, or its own. CI carries KEPT_DIR
# between runs in actions/cache, which GitHub's release storage does not serve
# (#71). The checksum is given by the caller, so a kept copy that passes it is
# the published file, and is used without a download. One that fails it is
# deleted and downloaded again.
#
# Exits 3 when the file cannot be downloaded and 1 when it fails its checksum:
# a caller may answer the first with an older verified file, never the second.
set -euo pipefail

[ $# -eq 3 ] || [ $# -eq 4 ] || { echo "usage: kept-download.sh URL SHA256 KEPT_DIR [NAME]" >&2; exit 2; }
url="$1" want="$2" kept="$3"
name="${4:-${url##*/}}"

# Read on stdin: given a Windows path, sha256sum escapes its own output.
matches() { [ "$(sha256sum <"$1" | cut -d ' ' -f 1)" = "$want" ]; }

mkdir -p "$kept"
if [ -f "$kept/$name" ]; then
    if matches "$kept/$name"; then
        echo "kept-download: $name is kept and matches its checksum"
        exit 0
    fi
    echo "kept-download: the kept $name does not match its checksum $want" >&2
    rm -f -- "$kept/$name"
fi

part="$kept/$name.part"
trap 'rm -f -- "$part"' EXIT
if ! curl -fsSL --retry 5 --retry-all-errors --retry-delay 2 -o "$part" "$url"; then
    echo "::error::$name cannot be downloaded, and no copy is kept" >&2
    exit 3
fi
if ! matches "$part"; then
    echo "::error::the downloaded $name does not match its checksum $want" >&2
    exit 1
fi
mv -- "$part" "$kept/$name"
echo "kept-download: $name is downloaded and matches its checksum"
