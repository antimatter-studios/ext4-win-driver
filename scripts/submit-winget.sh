#!/usr/bin/env bash
#
# submit-winget.sh -- submit a released version to winget, with the newest
# wingetcreate, once that is known to be the published one.
#
#   submit-winget.sh TAG
#
# Reads GITHUB_REPOSITORY, WINGET_TOKEN (a token that can push to the
# winget-pkgs fork; without it nothing is submitted, and that is not a
# failure) and, optionally, GITHUB_API_TOKEN, which only raises the rate limit
# of the one API call.
#
# wingetcreate runs holding WINGET_TOKEN, so what is downloaded is checked
# first (#74). The newest release is wanted, so no checksum is pinned: the
# file must match the SHA-256 that microsoft/winget-create's release lists for
# it, and a release that lists none is refused.
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: submit-winget.sh TAG" >&2; exit 2; }
version="${1#v}"

if [ -z "${WINGET_TOKEN:-}" ]; then
    echo "::notice::WINGET_TOKEN is not configured, so this version is not submitted to winget. A token that can push to the winget-pkgs fork, saved as the WINGET_TOKEN secret, makes every later release submit itself."
    exit 0
fi

fetch() { curl -fsSL --retry 5 --retry-all-errors --retry-delay 2 "$@"; }

work="$(mktemp -d ./wingetcreate.XXXXXX)"
trap 'rm -rf -- "$work" || :' EXIT

auth=(-H "Accept: application/vnd.github+json")
if [ -n "${GITHUB_API_TOKEN:-}" ]; then
    auth+=(-H "Authorization: Bearer $GITHUB_API_TOKEN")
fi
if ! fetch "${auth[@]}" -o "$work/release.json" \
    https://api.github.com/repos/microsoft/winget-create/releases/latest; then
    echo "::error::the newest wingetcreate release cannot be read" >&2
    exit 1
fi

# jq on Windows ends its lines with CRLF.
asset() {
    jq -r ".assets[] | select(.name == \"wingetcreate.exe\") | .$1 // empty" \
        "$work/release.json" | tr -d '\r'
}
tag="$(jq -r '.tag_name' "$work/release.json" | tr -d '\r')"
url="$(asset browser_download_url)"
digest="$(asset digest)"
if ! [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]]; then
    echo "::error::wingetcreate $tag lists no SHA-256 for wingetcreate.exe, so it cannot be verified" >&2
    exit 1
fi

exe="$work/wingetcreate.exe"
if ! fetch -o "$exe" "$url"; then
    echo "::error::wingetcreate $tag cannot be downloaded" >&2
    exit 1
fi
# openssl is on every runner; macOS has no sha256sum of its own.
got="$(openssl dgst -sha256 -r <"$exe" | cut -d ' ' -f 1)"
if [ "sha256:$got" != "$digest" ]; then
    echo "::error::the downloaded wingetcreate $tag does not match its published $digest (got sha256:$got)" >&2
    exit 1
fi
echo "submit-winget: wingetcreate $tag matches its published $digest"

chmod +x "$exe"
base="https://github.com/$GITHUB_REPOSITORY/releases/download/v$version"
# Git Bash must hand the URLs to a Windows program as they are written.
MSYS2_ARG_CONV_EXCL='*' "$exe" update AntimatterStudios.ext4-win-driver \
    --version "$version" \
    --urls "$base/ext4-win-driver-$version-x64-Setup.exe|x64" \
    "$base/ext4-win-driver-$version-arm64-Setup.exe|arm64" \
    --submit --token "$WINGET_TOKEN"
