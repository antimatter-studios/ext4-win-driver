#!/usr/bin/env bash
#
# newest-key.sh -- the actions/cache key for the newest releases of a toolchain.
#
#   newest-key.sh llvm x86_64|aarch64
#   newest-key.sh winfsp
#   newest-key.sh erofs-win-driver
#
# Writes `key=` to $GITHUB_OUTPUT: the versions, so a new release is saved as a
# new entry. actions/cache never rewrites one. When the release API is down the
# key is the run's own, which no entry has, and `restore-keys` finds the last
# one saved (#71).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
case "${1:-}" in
    llvm) tools="llvm-mingw llvm" ;;
    winfsp | erofs-win-driver) tools="$1" ;;
    *) echo "usage: newest-key.sh llvm x86_64|aarch64 | winfsp | erofs-win-driver" >&2; exit 2 ;;
esac
key=
for tool in $tools; do
    status=0
    row="$(bash "$here/newest-release.sh" "$tool" ${2:+"$2"})" || status=$?
    if [ "$status" -eq 3 ]; then
        key="unresolved-$GITHUB_RUN_ID"
        break
    fi
    [ "$status" -eq 0 ] || exit "$status"
    key="${key:+$key-}${row%%$'\t'*}"
done
echo "newest-key: $key"
echo "key=$key" >>"$GITHUB_OUTPUT"
