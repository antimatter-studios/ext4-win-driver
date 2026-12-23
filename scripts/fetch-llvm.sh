#!/usr/bin/env bash
#
# fetch-llvm.sh -- the newest LLVM-MinGW and LLVM for a Windows runner, each
# verified, recorded and kept in tmp/kept-downloads by fetch-newest.sh.
#
#   fetch-llvm.sh x86_64|aarch64
#
# LLVM-MinGW gives the gnullvm runtime and sysroot, and goes on PATH. Its zip
# has no libclang.dll, so bindgen's libclang comes from LLVM, with the clang.exe
# and builtin headers of the same release, ahead of LLVM-MinGW's on PATH.
set -euo pipefail

case "${1:-}" in
    x86_64 | aarch64) ;;
    *) echo "usage: fetch-llvm.sh x86_64|aarch64" >&2; exit 2 ;;
esac
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
kept=tmp/kept-downloads
# Both are tried before failing, so one run names everything that is wrong.
failed=0
bash "$here/fetch-newest.sh" "$kept" llvm-mingw "$1" || failed=1
bash "$here/fetch-newest.sh" "$kept" llvm "$1" || failed=1
[ "$failed" -eq 0 ] || exit 1
mingw="$(cut -f 2 "$kept/llvm-mingw.record")"
llvm="$(cut -f 2 "$kept/llvm.record")"

7z x "$kept/$mingw" "-o$RUNNER_TEMP/llvm-mingw" -y -bso0 -bsp0
# Only what bindgen and the linker read; the archive holds all of LLVM.
7z x "$kept/$llvm" -so -bsp0 |
    7z x -si -ttar "-o$RUNNER_TEMP/llvm" -y -bso0 -bsp0 \
        '-ir!*/bin/clang.exe' '-ir!*/bin/libclang.dll' '-ir!*/bin/lld-link.exe' '-ir!*/lib/clang/*'
libclang="$(find "$RUNNER_TEMP/llvm" -path '*/bin/libclang.dll')"
[ -f "$libclang" ] ||
    { echo "::error::$llvm unpacked without bin/libclang.dll" >&2; exit 1; }
bin="$(cygpath -w "$(dirname "$libclang")")"
# The last line written is the first on PATH.
cygpath -w "$RUNNER_TEMP/llvm-mingw/${mingw%.zip}/bin" >>"$GITHUB_PATH"
echo "$bin" >>"$GITHUB_PATH"
[ -z "${GITHUB_ENV:-}" ] || echo "LIBCLANG_PATH=$bin" >>"$GITHUB_ENV"
