#!/usr/bin/env bash
#
# submit-winget.sh -- submit a released version to winget locally, with the
# newest wingetcreate, once that is known to be the published one.
#
#   submit-winget.sh TAG
#
# Run this locally, after the owner decides a release should be submitted
# (#93, owner decision 2026-12-29): the release pipeline never submits to
# winget automatically. TAG is the release tag (with or without the leading
# `v`).
#
# Reads GITHUB_REPOSITORY (defaults to antimatter-studios/ext4-win-driver),
# WINGET_TOKEN (a token that can push to the winget-pkgs fork; when unset,
# `gh auth token` is used) and, optionally, GITHUB_API_TOKEN, which only
# raises the rate limit of the one API call. The token is given to `gh` and
# wingetcreate through the environment, never printed.
#
# wingetcreate runs holding the token, so what is downloaded is checked
# first (#74). The newest release is wanted, so no checksum is pinned: the
# file must match the SHA-256 that microsoft/winget-create's release lists for
# it, and a release that lists none is refused.
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: submit-winget.sh TAG" >&2; exit 2; }
tag="$1"
version="${tag#v}"
[ -n "$version" ] || { echo "submit-winget: TAG is empty" >&2; exit 2; }

repo="${GITHUB_REPOSITORY:-antimatter-studios/ext4-win-driver}"

token="${WINGET_TOKEN-}"
if [ -z "${WINGET_TOKEN+x}" ]; then
    # Local trigger: use the maintainer's/agent's gh login unless a token was
    # passed explicitly. An explicitly empty WINGET_TOKEN still means "do
    # nothing", which keeps the no-token path usable by callers and tests.
    if command -v gh >/dev/null 2>&1; then
        token="$(gh auth token 2>/dev/null || true)"
    fi
    if [ -z "$token" ]; then
        echo "::error::no WINGET_TOKEN is set and gh auth token returned none; run gh auth login as a user that can push to the winget-pkgs fork, or set WINGET_TOKEN" >&2
        exit 1
    fi
fi

if [ -z "$token" ]; then
    echo "::notice::WINGET_TOKEN is not configured, so this version is not submitted to winget. Run submit-winget.sh locally with a token that can push to the winget-pkgs fork, or with gh authenticated."
    exit 0
fi

# The fork outlives the token: wingetcreate submits from the token user's
# winget-pkgs fork and refuses once it has fallen behind microsoft/winget-pkgs.
# Sync it locally with the same credentials first; a failed sync only warns,
# because wingetcreate tries the same sync and reports the reason itself.
if command -v gh >/dev/null 2>&1; then
    me="$(GH_TOKEN="$token" gh api user --jq .login 2>/dev/null | tr -d '\r' || true)"
    if [ -n "$me" ]; then
        echo "submit-winget: syncing $me/winget-pkgs with microsoft/winget-pkgs (master)"
        sync_status=0
        sync_out="$(GH_TOKEN="$token" gh repo sync "$me/winget-pkgs" --source microsoft/winget-pkgs --branch master 2>&1)" || sync_status=$?
        if [ -n "$sync_out" ]; then
            printf '%s\n' "$sync_out"
        fi
        if [ "$sync_status" -ne 0 ]; then
            if printf '%s' "$sync_out" | grep -qE 'workflow changes|workflow scope'; then
                echo "submit-winget: warning: $me/winget-pkgs could not be synced because the token lacks the workflow scope upstream workflow changes need (for local gh auth, run gh auth refresh -s workflow); wingetcreate will try the same sync and report it" >&2
            else
                echo "submit-winget: warning: $me/winget-pkgs could not be synced; wingetcreate will try the same sync and report it" >&2
            fi
        fi
    else
        echo "submit-winget: warning: the token could not name its user; wingetcreate will report the fork itself" >&2
    fi
else
    echo "submit-winget: warning: gh is not installed, so the winget-pkgs fork is not pre-synced; wingetcreate will try the same sync and report it" >&2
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
wtag="$(jq -r '.tag_name' "$work/release.json" | tr -d '\r')"
url="$(asset browser_download_url)"
digest="$(asset digest)"
if ! [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]]; then
    echo "::error::wingetcreate $wtag lists no SHA-256 for wingetcreate.exe, so it cannot be verified" >&2
    exit 1
fi

exe="$work/wingetcreate.exe"
if ! fetch -o "$exe" "$url"; then
    echo "::error::wingetcreate $wtag cannot be downloaded" >&2
    exit 1
fi
# openssl is on every runner; macOS has no sha256sum of its own.
got="$(openssl dgst -sha256 -r <"$exe" | cut -d ' ' -f 1)"
if [ "sha256:$got" != "$digest" ]; then
    echo "::error::the downloaded wingetcreate $wtag does not match its published $digest (got sha256:$got)" >&2
    exit 1
fi
echo "submit-winget: wingetcreate $wtag matches its published $digest"

chmod +x "$exe"
base="https://github.com/$repo/releases/download/v$version"
# Git Bash must hand the URLs to a Windows program as they are written.
MSYS2_ARG_CONV_EXCL='*' "$exe" update AntimatterStudios.ext4-win-driver \
    --version "$version" \
    --urls "$base/ext4-win-driver-$version-x64-Setup.exe|x64" \
    "$base/ext4-win-driver-$version-arm64-Setup.exe|arm64" \
    --submit --token "$token"
