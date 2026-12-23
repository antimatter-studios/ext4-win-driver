#!/usr/bin/env bash
#
# newest-release.sh -- which release of a tool is the newest, and its SHA-256.
#
#   newest-release.sh llvm-mingw|llvm x86_64|aarch64
#   newest-release.sh winfsp
#   newest-release.sh erofs-win-driver
#
# Prints VERSION, NAME, URL and SHA256, separated by tabs. NAME is what the file
# is kept as: the release's own, but LLVM- for LLVM's clang+llvm-, whose `+` is
# %2B in the URL. The newest is the
# highest version, not the last published, among the full releases that have
# the file: LLVM's Windows builds arrive one architecture at a time, and
# 23.1.8 still had no x86_64 one a week after its release (#71). A sibling
# driver's prereleases count too: it has published nothing else (#84).
#
# Exits 3 when the release API cannot be reached, so that a caller may use a
# copy it verified earlier, and 1 when it answers with nothing that can be
# verified, which no kept copy excuses.
set -euo pipefail

usage() { echo "usage: newest-release.sh llvm-mingw|llvm x86_64|aarch64 | winfsp | erofs-win-driver" >&2; exit 2; }
skip=".draft or .prerelease"
case "${1:-} ${2:-}" in
    "llvm-mingw x86_64" | "llvm-mingw aarch64")
        repo=mstorsjo/llvm-mingw
        file="^llvm-mingw-(?<v>[0-9]+)-ucrt-$2[.]zip\$" ;;
    # The archive rather than the MSI, so nothing is installed.
    "llvm x86_64" | "llvm aarch64")
        repo=llvm/llvm-project
        file="^clang[+]llvm-(?<v>[0-9.]+)-$2-pc-windows-msvc[.]tar[.]zst\$" ;;
    "winfsp ")
        repo=winfsp/winfsp
        file="^winfsp-(?<v>[0-9.]+)[.]msi\$" ;;
    "erofs-win-driver ")
        repo=antimatter-studios/erofs-win-driver
        skip=.draft
        file="^erofs-win-driver-(?<v>[0-9.]+)-x64-Setup[.]exe\$" ;;
    *) usage ;;
esac

# gh carries its own jq, and its token keeps CI clear of the anonymous limit.
filter='[.[] | select(('"$skip"') | not) | .assets[]
    | . as $a | (.name | capture("'"$file"'")) as $m
    | {v: $m.v, name: ($a.name | sub("^clang[+]llvm-"; "LLVM-")), url: $a.browser_download_url, digest: ($a.digest // "none")}]
    | sort_by(.v | split(".") | map(tonumber)) | last // empty
    | [.v, .name, .url, .digest] | join("\t")'
row=unreachable
for wait in 1 2 0; do
    if row="$(gh api "repos/$repo/releases?per_page=30" --jq "$filter")"; then break; fi
    row=unreachable
    [ "$wait" = 0 ] || sleep "$wait"
done
if [ "$row" = unreachable ]; then
    echo "newest-release: $repo's releases cannot be read" >&2
    exit 3
fi
IFS="$(printf '\t')" read -r version name url digest <<<"$row" || true
if [ -z "${digest:-}" ]; then
    echo "::error::no release of $repo has a file matching $file" >&2
    exit 1
fi
sha256="${digest#sha256:}"
if [ "$sha256" = "$digest" ] || [ "${#sha256}" -ne 64 ]; then
    echo "::error::$repo publishes no SHA-256 for $name, so it cannot be verified" >&2
    exit 1
fi
printf '%s\t%s\t%s\t%s\n' "$version" "$name" "$url" "$sha256"
