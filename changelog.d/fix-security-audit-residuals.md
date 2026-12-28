### Security

- **The installer version-gates WinFsp and verifies its exact publisher.** The bundled WinFsp MSI is skipped when an equal or newer version is installed and installed when absent or older; `build.ps1` requires a valid Authenticode signature whose organization is exactly NAVIMATICS LLC, rejects an empty computed SHA256, and invokes the resolved `wix` path.
- **Installer and CI trust paths are hardened.** Signing temp files live in a private per-run directory and are removed in `finally` without a PFX password in argv; the mount helper no longer resolves `ext4.exe` through PATH; PowerShell entries use the full path with `-NoProfile`; CI pins WinFsp and checks its installed version and publisher signature.
- **LUKS passphrase files and volume arithmetic are bounded.** Passphrase files must be regular files no larger than 1 MiB; cat offset/length, volume byte counts and allocation-size rounding no longer overflow; the auto-mount watcher detects LUKS2 headers.
