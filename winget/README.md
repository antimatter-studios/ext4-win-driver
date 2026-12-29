# winget manifests

Per-version submission manifests for [winget-pkgs](https://github.com/microsoft/winget-pkgs).
One subdirectory per release tag.

## Structure

`v<X.Y.Z>/` mirrors the on-disk layout that winget-pkgs expects under
`manifests/a/AntimatterStudios/ext4-win-driver/<X.Y.Z>/`:

- `AntimatterStudios.ext4-win-driver.yaml` -- version manifest (points
  at the locale + installer files).
- `AntimatterStudios.ext4-win-driver.locale.en-US.yaml` -- description,
  license, tags.
- `AntimatterStudios.ext4-win-driver.installer.yaml` -- per-arch
  installer URL + SHA256.

## Submission flow

The release pipeline builds, verifies and attaches the installers but **never
submits to winget automatically**. Owner decision (2026-12-29, #93): pipelines
never get permission to auto-reply to winget, just like they never do with
Homebrew; the submission is triggered locally by an agent or script after the
owner decides to do it.

1. Tag the release; the GH Actions `release.yml` workflow uploads the per-arch
   Setup.exe installers to the GitHub Release. It has no winget job and needs no
   `WINGET_TOKEN` secret.
2. After the owner decides to submit that release, run locally on a host that
   can execute `wingetcreate.exe` (a Windows host or the dev VM, inside Git
   Bash):
   `bash scripts/submit-winget.sh v<X.Y.Z>`
   The script syncs your `winget-pkgs` fork with `microsoft/winget-pkgs`, then
   downloads the newest `wingetcreate`, verifies it against its published
   SHA-256, and opens the winget-pkgs update PR for
   `AntimatterStudios.ext4-win-driver`. It uses `WINGET_TOKEN` if set, otherwise
   `gh auth token` (your local GitHub login); no Actions secret is involved.
3. For a first listing (when the package is not in winget-pkgs yet) or to
   inspect the manifests by hand, the staged files under `winget/v<X.Y.Z>/` are
   the template: compute the installer SHA256s
   (`shasum -a 256 dist/ext4-win-driver-<ver>-<arch>-Setup.exe`), replace
   `TBD-AFTER-CI-UPLOAD` in `installer.yaml`, validate with
   `winget validate --manifest .\winget\v<X.Y.Z>\`, copy the three YAML files
   into `manifests/a/AntimatterStudios/ext4-win-driver/<X.Y.Z>/` in your
   winget-pkgs fork, and open the PR.

## Notes

- `InstallerType: burn` matches our Setup.exe (a WiX Burn bootstrapper).
- `Scope: machine` -- the MSI is per-machine, requires admin elevation.
- `UpgradeBehavior: install` -- newer versions invoke the new installer
  and our MSI's MajorUpgrade rule replaces the old install in-place.
- Code-signing is intentionally not done. winget reviewers may require
  some additional disclosure for unsigned Burn bundles; if the
  submission is rejected on that ground, the installer will need a
  signing cert before resubmitting.
