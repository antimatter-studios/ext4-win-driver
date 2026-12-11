#!/usr/bin/env bash
# stage-luks2-fixture.sh RUN_ID -- put the committed LUKS2 fixture where the
# matrix's later steps expect an image: {image_dir}/RUN_ID/ext4-luks2-basic.img.
# It is the command behind the `stage-luks2-image` op in
# fs-windows-test-harness.toml.
#
# The image is made by cryptsetup on Linux, never by this project's code (see
# fixtures/luks2/MANIFEST.json for the exact commands). This script only
# checks the fixture against that manifest and copies it, so a tampered or
# half-built fixture fails here, naming the file, instead of surfacing as a
# confusing mount error on the Windows guest.
#
# The staged name starts with `ext4-` and ends in `.img` on purpose: that is
# the pattern scripts/run-matrix.sh's exit cleanup deletes, so the run
# directory does not accumulate copies.
set -euo pipefail

[ $# -eq 1 ] || { echo "stage-luks2-fixture.sh: usage: stage-luks2-fixture.sh RUN_ID" >&2; exit 2; }
run_id="$1"

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fixture_dir="$repo_root/fixtures/luks2"
manifest="$fixture_dir/MANIFEST.json"
image="$fixture_dir/luks2-basic.img"

fail() { echo "stage-luks2-fixture.sh: $*" >&2; exit 1; }

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    else
        shasum -a 256 "$1" | cut -d' ' -f1
    fi
}

[ -f "$manifest" ] || fail "$manifest is missing"
[ -f "$image" ] || fail "$image is missing: build it with cryptsetup as MANIFEST.json describes and commit it"

# One "name size sha256" line per file the manifest pins, image included.
pins="$(python3 -I - "$manifest" <<'PY'
import json, sys
m = json.load(open(sys.argv[1]))
if "image" not in m:
    sys.exit("MANIFEST.json has no 'image' entry: the image has not been built and recorded yet")
rows = [("luks2-basic.img", m["image"]["size"], m["image"]["sha256"])]
for name, e in m["passphrase_files"].items():
    rows.append((name, e["size"], e["sha256"]))
# BINARY stdout, not print(): on Windows Python translates every `\n`
# to `\r\n`, so the sha the loop reads ends in a CR and does not equal
# the sha sha256sum printed — with both visibly identical in the error.
for name, size, sha in rows:
    sys.stdout.buffer.write(f"{name} {size} {sha}\n".encode())
PY
)" || fail "cannot read the fixture manifest"

while read -r name size sha; do
    # Defensive: a CRLF manifest line leaves a CR on the last field.
    size="${size%$'\r'}"
    sha="${sha%$'\r'}"
    f="$fixture_dir/$name"
    [ -f "$f" ] || fail "$f is missing"
    got_size="$(wc -c < "$f" | tr -d ' ')"
    [ "$got_size" = "$size" ] || fail "$name is $got_size bytes, MANIFEST.json says $size"
    got_sha="$(sha256_of "$f")"
    [ "$got_sha" = "$sha" ] || fail "$name sha256 is $got_sha, MANIFEST.json says $sha"
done <<< "$pins"

dest="${HOST_IMAGE_DIR:?stage-luks2-fixture.sh: HOST_IMAGE_DIR is not set; run through scripts/run-matrix.sh}/$run_id"
mkdir -p "$dest"
cp "$image" "$dest/ext4-luks2-basic.img"
echo "[stage-luks2-fixture] verified against MANIFEST.json; staged $dest/ext4-luks2-basic.img"
