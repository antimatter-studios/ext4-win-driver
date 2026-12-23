#!/usr/bin/env bash
#
# fetch-winfsp-msi.sh -- the newest WinFsp MSI, for the installer to bundle.
#
# Verified, recorded and kept in installer/redist by fetch-newest.sh. build.ps1
# reads the version and checksum from installer/redist/winfsp.record, checks
# the file against them again, and checks its Authenticode signature.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bash "$here/fetch-newest.sh" installer/redist winfsp
