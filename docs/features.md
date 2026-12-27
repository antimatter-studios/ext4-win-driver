# Features

What this driver does today, what it refuses, and what is coming. **Every
pull request that adds, fixes, refuses or removes behaviour adds its row to
[`features.d/`](../features.d/README.md), in the same pull request**, and the
next release writes it here (AGENTS.md). The reasoning behind each change
is in [CHANGELOG.md](../CHANGELOG.md).

**Since** is the release a row's current state shipped in, with the issue or
pull request that landed it where the history names one. Work merged after
the last release is **Unreleased (#N)** in its `features.d/` fragment until
the next one. **Tracking** names the open issue for anything not finished.

States:

- **Supported**: works, and is checked against an independent oracle.
- **Experimental**: works in every test, but is new.
- **Partial**: works for part of the case, and the row says which part.
- **Refused**: recognised and refused by name, rather than misread.
- **Not supported**: neither read nor refused by name.
- **Upcoming**: an open issue with a plan.

## Mounting

| Feature | State | Since | Tracking | Checked by |
|---|---|---|---|---|
| LUKS2 volumes, unlocked with a passphrase and mounted read-only | Experimental | 0.3.1 (#67) | | `tests/luks2_cli.rs` |
| Signed installers, and `ext4.exe` with a Windows version resource | Supported | 0.3.2 | | `installer/verify-silent.ps1` |
| The volume serial number is the volume's own, from its UUID | Supported | 0.3.2 (#72) | | `mount-volume-serial` in `test-matrix.json` |
