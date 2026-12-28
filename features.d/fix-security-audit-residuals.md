## Mounting

| Feature | State | Since | Tracking | Checked by |
|---|---|---|---|---|
| Installer skips WinFsp when equal or newer, verifies the exact NAVIMATICS LLC publisher, and CI pins WinFsp with signature verification | Supported | Unreleased (#105) | | `tests/security_audit_residuals.rs` |
| LUKS2 auto-mount detection, bounded regular-file passphrases, and checked volume arithmetic | Experimental | Unreleased (#105) | | `the_service_detects_luks2_and_ext4_only` and `luks_io` tests |
