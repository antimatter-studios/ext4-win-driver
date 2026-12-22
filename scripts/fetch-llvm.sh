#!/usr/bin/env bash
#
# fetch-llvm.sh -- LLVM-MinGW and LLVM for a Windows runner, each checked
# against its pinned SHA-256 and kept in tmp/kept-downloads (#71).
#
#   fetch-llvm.sh x86_64|aarch64
#
# LLVM-MinGW gives the gnullvm runtime and sysroot, and goes on PATH. Its zip
# has no libclang.dll, so bindgen's libclang comes from LLVM, unpacked to
# $RUNNER_TEMP/llvm for install-llvm-action to set up (`cached: 'true'`): that
# action's own download has no checksum and nothing to fall back on.
#
# Bumping LLVM-MinGW requires verifying winfsp-rs still builds against it.
# LLVM stays at 18.1: the last release with stable Windows ARM64 binaries in
# the action, and old enough to parse LLVM-MinGW's clang-22 sysroot headers
# without the AVX-512 errors a same-version libclang trips on.
#
# The LLVM-MinGW checksums are the digests GitHub publishes for the release's
# assets. LLVM 18.1.8 has neither digests nor signatures for its installers;
# its checksums are those in winget's LLVM.LLVM 18.1.8 manifest, and a
# download on 2026-12-22 matched them.
set -euo pipefail

mingw_version=20260421
llvm_version=18.1.8
case "${1:-}" in
    x86_64)
        mingw_sha256=0c47b9fc1043b68a8d7e8e022b878f11306ed35beacf858864b36b096a0acd95
        llvm_arch=win64
        llvm_sha256=94af030060d88cc17e9f00ef1663ebdc1126b35e16bebdfa1e807984b70abd8f ;;
    aarch64)
        mingw_sha256=ee653021bdc0d0223acc5dd8423f734a4954b87d0717f22bb0f08da4fd763eb1
        llvm_arch=woa64
        llvm_sha256=e25bf44d67fe86708490cf08de085fe1d6e1e50f3249c212c9077a06247cdc9e ;;
    *) echo "usage: fetch-llvm.sh x86_64|aarch64" >&2; exit 2 ;;
esac
mingw="llvm-mingw-$mingw_version-ucrt-$1"
llvm="LLVM-$llvm_version-$llvm_arch.exe"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
kept=tmp/kept-downloads
# Both are tried before failing, so one run names everything that is wrong.
failed=0
bash "$here/kept-download.sh" \
    "https://github.com/mstorsjo/llvm-mingw/releases/download/$mingw_version/$mingw.zip" \
    "$mingw_sha256" "$kept" || failed=1
bash "$here/kept-download.sh" \
    "https://github.com/llvm/llvm-project/releases/download/llvmorg-$llvm_version/$llvm" \
    "$llvm_sha256" "$kept" || failed=1
[ "$failed" -eq 0 ] || exit 1

7z x "$kept/$mingw.zip" "-o$RUNNER_TEMP/llvm-mingw" -y -bso0 -bsp0
7z x "$kept/$llvm" "-o$RUNNER_TEMP/llvm" -y -bso0 -bsp0
[ -f "$RUNNER_TEMP/llvm/bin/libclang.dll" ] ||
    { echo "::error::$llvm unpacked without bin/libclang.dll" >&2; exit 1; }
cygpath -w "$RUNNER_TEMP/llvm-mingw/$mingw/bin" >>"$GITHUB_PATH"
