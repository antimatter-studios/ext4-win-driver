#!/usr/bin/env bash
#
# fetch-newest.sh -- the newest release of a tool, verified, kept and recorded.
#
#   fetch-newest.sh KEPT_DIR llvm-mingw|llvm|winfsp|erofs-win-driver [ARCH]
#
# Leaves the file in KEPT_DIR, and beside it TOOL.record: one line holding its
# version, name, URL and SHA-256, separated by tabs, written only once the file
# has passed every check. The version and checksum go to the log and the run's
# summary.
#
# Verified means the SHA-256 GitHub publishes for the release's file and, for
# LLVM, the build attestation its release notes ask to be checked, which only
# llvm-project's own workflows can sign. The others are held to their SHA-256
# alone here; build.ps1 checks WinFsp's Authenticode signature.
#
# When the release API or the release host is down, the last recorded file is
# used once it passes its recorded SHA-256 again, with a warning that names it.
# A file that fails a check stops the job, whatever is kept (#71).
set -euo pipefail

[ $# -ge 2 ] || { echo "usage: fetch-newest.sh KEPT_DIR TOOL [ARCH]" >&2; exit 2; }
kept="$1" tool="$2"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
record="$kept/$tool.record"
tab="$(printf '\t')"

report() {
    echo "$1"
    [ -z "${GITHUB_STEP_SUMMARY:-}" ] || echo "- $1" >>"$GITHUB_STEP_SUMMARY"
}

# The outage: only what an earlier run verified and recorded.
use_recorded() {
    local version='' name='' url='' sha256=''
    [ ! -f "$record" ] || IFS="$tab" read -r version name url sha256 <"$record" || true
    if [ -z "$sha256" ] || [ ! -f "$kept/$name" ]; then
        echo "::error::$tool: $1, and no verified copy is kept" >&2
        exit 1
    fi
    bash "$here/kept-download.sh" "$url" "$sha256" "$kept" "$name"
    echo "::warning::$tool: $1; using the kept $version, which may not be the newest"
    report "$tool $version ($name), a kept copy, SHA-256 $sha256"
    exit 0
}

status=0
row="$(bash "$here/newest-release.sh" "${@:2}")" || status=$?
[ "$status" -ne 3 ] || use_recorded "its newest release cannot be resolved"
[ "$status" -eq 0 ] || exit "$status"
IFS="$tab" read -r version name url sha256 <<<"$row"

old=
[ ! -f "$record" ] || IFS="$tab" read -r _ old _ <"$record" || true

said="$(bash "$here/kept-download.sh" "$url" "$sha256" "$kept" "$name")" || status=$?
[ -z "$said" ] || echo "$said"
[ "$status" -ne 3 ] || use_recorded "its newest release, $version, cannot be downloaded"
[ "$status" -eq 0 ] || exit "$status"

checked="its published SHA-256"
if [ "$tool" = llvm ]; then
    # A kept copy passed this before it was kept.
    case "$said" in
        *"is downloaded"*)
            if ! gh attestation verify "$kept/$name" --repo llvm/llvm-project; then
                rm -f -- "${kept:?}/${name:?}"
                echo "::error::$name fails its build attestation" >&2
                exit 1
            fi ;;
    esac
    checked="$checked and llvm-project's build attestation"
fi

printf '%s\n' "$row" >"$record"
# One version is kept, or the cache would grow by one with every release.
if [ -n "$old" ] && [ "$old" != "$name" ]; then
    rm -f -- "${kept:?}/${old:?}"
fi
report "$tool $version ($name) is the newest, verified by $checked $sha256"
