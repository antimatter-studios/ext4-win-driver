# ext4-win-driver

## Overview

This project provides Windows-first userspace tooling for ext4 volumes, built on the `fs-ext4` Rust library.

![Raspberry Pi SD card auto-mounted as drive F: on Windows 11 ARM64](docs/img/vmware-arm64-windows11-raspberrypi-sdcard-throughmount.png)

*A Raspberry Pi root-filesystem SD card plugged into a Windows 11 ARM64
host, auto-mounted on `F:` by the `ExtFsWatcher` service and browsable in
Explorer the moment it appeared.*

Scope:

1. **Auto-mount service** -- plug an ext4 SD card or USB stick into Windows
   and the `ExtFsWatcher` service mounts it on a free drive letter in the
   active console session. Detach and it unmounts cleanly.
2. **Right-click verb** -- "Mount as ext4" on `.img` files in Explorer for
   offline disk images.
3. **CLI browser** -- open an ext4 image or raw device; list/stat/read
   files without mounting. Cross-platform (macOS/Linux work too -- handy
   for testing).
4. **Setup.exe** -- bundles WinFsp via a Burn bootstrapper, so end users
   only run one installer.

The `fs-ext4` library lives at [`../rust-fs-ext4/`](../rust-fs-ext4)
(a sibling checkout of [antimatter-studios/rust-fs-ext4](https://github.com/antimatter-studios/rust-fs-ext4),
pinned in `chores.yml`) and is path-depended; this crate is the distribution unit.

The Windows-driver scaffolding (SCM service, disk-arrival watcher,
WinFsp.Launcher integration, partition-table walker, raw-device I/O,
installer + CI templates) lives in
[winfsp-fs-skeleton](https://github.com/antimatter-studios/winfsp-fs-skeleton),
checked out as a sibling at [`../winfsp-fs-skeleton/`](../winfsp-fs-skeleton).
ext4-win-driver is the **first consumer** of that skeleton -- it was
extracted from this project once the auto-mount path was working
end-to-end. See [The skeleton split](#the-skeleton-split) below for the
boundary.

## Status

Shipped in [v0.1.0](https://github.com/antimatter-studios/ext4-win-driver/releases/tag/v0.1.0):

- [x] CLI: `info`, `ls`, `stat`, `cat`, `tree`, `parts`, `audit`
- [x] MBR/GPT partition parsing (5 unit tests)
- [x] `--part N` mounts a partition slice via the C ABI's callback mount
- [x] Win32 raw-device support (`\\.\X:`, `\\.\PhysicalDriveN`,
      `\\?\STORAGE#Disk#...`) with sector-aligned reads for 4Kn /
      advanced-format drives
- [x] **WinFsp read-only mount** -- verified on Windows 11 ARM64 with
      both VHD smoke tests and a real Raspberry Pi SD card
- [x] **WinFsp read-write mount** (manual-mount default; auto-mount is read-only) --
      create/pwrite/truncate/rename/unlink/rmdir/mkdir/utimens wired
      through the C ABI. Streaming positional writes land in fs-ext4
      via `pwrite`, so large-file workloads no longer round-trip the
      whole file.
- [x] **`ExtFsWatcher` SCM service** -- subscribes to disk-class
      arrivals (`GUID_DEVINTERFACE_DISK`), walks the partition table
      directly, probes each partition for the ext4 superblock magic,
      and asks WinFsp.Launcher to spawn a per-partition mount in the
      active console session
- [x] **Right-click .img -> Mount as ext4** verb registered under
      `HKCR\SystemFileAssociations\.img`
- [x] **MSI + Burn bundle** that auto-installs WinFsp if missing
      (chained via the official WinFsp redistributable MSI)
- [x] **x64 + arm64 Setup.exe** built per release tag by GH Actions
      (`.github/workflows/release.yml`) and attached to the release.

Not yet shipped:

- [ ] winget submission (manifests staged at [`winget/v0.2.0/`](./winget/v0.2.0))

Out of scope (intentionally):

- Code-signing certificate -- the per-year cost isn't justified for an
  unsponsored side project. Setup.exe will continue to trip SmartScreen
  on first download until that changes.

## Install (end users)

Download `ext4-win-driver-<ver>-<arch>-Setup.exe` (`arch` is `x64` or
`arm64`) from
[Releases](https://github.com/antimatter-studios/ext4-win-driver/releases),
run it, accept the GPL-3 prompt. The installer:

- chains the WinFsp MSI if WinFsp is absent or older than the bundled version,
- drops `ext4.exe` and `Mount-Ext4.ps1` into `C:\Program Files\ext4-win-driver\`,
- registers `ExtFsWatcher` as an automatic Windows service and starts it,
- registers the `ext4-mount` service-class with WinFsp.Launcher,
- registers the "Mount as ext4" right-click verb on `.img` files.

`Setup.exe /quiet` works for unattended installs. SCCM/Intune deploys
should push the bare MSI separately, after pushing WinFsp.

## Usage

Plug in an ext4 SD card or USB stick: nothing else needed. The service
picks it up, finds the ext4 partition(s), and mounts each on a free drive
letter (E: upward).

CLI (works on any host):

```
ext4 info   <image>                        # volume label, sizes, features
ext4 ls     <image> [path]                 # directory listing
ext4 stat   <image> <path>
ext4 cat    <image> <path>
ext4 tree   <image> [--canonical]            # --canonical: no inode numbers, sorted
ext4 parts  <image>                        # MBR/GPT partition table
ext4 audit  <image>                        # link-count + dirent integrity scan
ext4 ls     <whole-disk.img> --part 1 /    # browse partition 1
```

Manual WinFsp mount (Windows + `mount` feature):

```
ext4 mount <image> --drive X:                       # read-write (default)
ext4 mount <image> --drive X: --ro                  # read-only
ext4 mount <whole-disk.img> --drive X: --part 1     # mount partition 1
```

Then browse `X:` in Explorer, or `Get-ChildItem X:\`, etc. Ctrl-C to unmount.

### Toggling read-only / read-write

Manual mounts (`ext4 mount` and the right-click verb) are **read-write** by
default; pass `--ro` per-mount. The auto-mount service is **read-only** by
default. Use one of the system-wide knobs below to change either:

- **Auto-mount service.** The WinFsp.Launcher CommandLine for the
  `ext4-mount` service-class lives at
  `HKLM\SOFTWARE\WOW6432Node\WinFsp\Services\ext4-mount\CommandLine`
  (32-bit registry view). Default: `mount %2 --drive %1 --part %3 --ro`
  (read-only). Remove ` --ro` there to make every auto-mount read-write.
- **Right-click verb.** The shortcut runs
  [`Mount-Ext4.ps1`](./installer/Mount-Ext4.ps1) which takes a
  `-ReadOnly` switch. Edit
  `HKCR\SystemFileAssociations\.img\shell\MountAsExt4\command` to add
  `-ReadOnly` to the script invocation if you want the verb itself to
  default to RO.
- **Per-mount via PowerShell.** Run `Mount-Ext4.ps1 -ImagePath disk.img
  -ReadOnly` for one-off RO mounts.

The legacy `--rw` flag is still accepted (silently) so existing scripts
and `harness.toml` configs that pre-date the flip don't break.

### Linux permissions on Windows

The mount reports a protected Windows security descriptor for every entry,
built from its ext4 mode bits and ownership. SYSTEM and Administrators always
have full access. A root-owned entry (uid 0) is owned by Administrators; any
other entry is owned by the Windows user running the mount. The mode's owner
bits apply to the owner, group bits apply to Authenticated Users (with gid 0
covered by Administrators), and other bits apply to Everyone. A `0600` file or
`0700` directory therefore grants no access to a non-owner, non-admin user,
including root-owned files such as `/etc/shadow`.

There is no configured numeric Linux uid/gid to Windows account mapping, and
POSIX ACL extended attributes are not interpreted; only the owner, group and
other mode bits are mapped. A security descriptor supplied when a file is
created is validated and honoured for the lifetime of the mount. Changing a
security descriptor through Windows reports not supported because ext4 has no
Windows ACL store; changing permissions with `chmod`, or writing through
`set_basic_info`, updates the mode bits that the descriptor is derived from.

Extended attributes (xattrs) are exposed with their full Linux names
(for example `user.color`, `security.capability`, `trusted.*`,
`system.posix_acl_*`). Reads and listings show every namespace, but
unprivileged callers may only create, replace or remove `user.*`
attributes; mutations in `security.*`, `trusted.*` and `system.*` require
an elevated process (an administrator token). The CLI `setxattr` and
`removexattr` commands follow the same rule.

Watch mode (foreground variant of the service, useful for dev / debugging):

```
ext4 watch                                  # foreground; logs each arrival
```

## LUKS2 (read-only, experimental)

LUKS2 support is **experimental** and off unless `--experimental` is given.
With it, a LUKS2 volume — `--part` or not — is detected and unlocked with a
passphrase, so the same commands browse it:

```
ext4 ls  <image> / --experimental --luks-passphrase-file key.txt
ext4 cat <image> /hello.txt --experimental --luks-passphrase-file key.txt
ext4 mount <whole-disk.img> --part 2 --drive X: --experimental --luks-passphrase-file key.txt
```

A default (no `--ro`, no `--rw`) mount of a LUKS2 volume proceeds read-only
and prints one `note: LUKS2 volume mounted read-only` line. `--rw` on one is
refused — LUKS2 support is read-only, so nothing is mounted read-write and
the write path is never attached.

The passphrase file's bytes are the passphrase **verbatim**: no trailing
newline is stripped, so `printf '%s' secret > key.txt` and
`echo secret > key.txt` are different passphrases. It must be a regular file
no larger than 1 MiB; a directory, FIFO or oversized file is refused before
reading. With no `--luks-passphrase-file` and a terminal on stdin, the driver
prompts for one; with no file and no terminal (a service, a script) it
refuses and names the flag. The passphrase is never printed and is wiped
after use.

Supported: LUKS2 headers, keyslot KDFs argon2id, argon2i and
pbkdf2-sha256/pbkdf2-sha512, and `aes-xts-plain64` data segments with
256- or 512-bit keys and 512–4096-byte sectors. Refused by name: LUKS1,
non-`aes-xts` ciphers, integrity protection or a reencryption in progress,
detached headers, and any keyslot or segment type not listed above.

The auto-mount service probes both ext4 superblock magic and the LUKS2 header
so a LUKS2 partition is recognised. It unlocks one only when both
`--experimental` and a passphrase file are in its launcher command line
(append ` --experimental --luks-passphrase-file <FILE>` to the `ext4-mount`
CommandLine above); without those flags the mount attempt reports the
missing opt-in/passphrase rather than mounting the ciphertext as ext4. There
is no stored-key flow yet. Experimental means it has not been tried on real
hardware by anyone but us: test a dummy volume first, never the only copy of
your data.

## The skeleton split

After v0.1.0 was working end-to-end, the platform plumbing was
extracted into its own crate ([winfsp-fs-skeleton](https://github.com/antimatter-studios/winfsp-fs-skeleton))
so the same scaffolding can host future filesystem drivers (qcow2,
ntfs, ...) without copy-paste. The boundary:

| Lives in skeleton (reusable) | Lives here (ext4-specific) |
|---|---|
| `service::run<B>` -- SCM dispatcher + WinFsp.Launcher | [`src/main.rs`](./src/main.rs) -- `Ext4Backend` impl (4 const + 1 fn), CLI dispatch |
| `watch::run<B>` -- foreground variant | [`src/cmd.rs`](./src/cmd.rs) -- info/ls/stat/cat/tree/parts/audit subcommands |
| `partition` -- MBR/GPT parsing | [`src/mount.rs`](./src/mount.rs) -- WinFsp `FileSystemContext` impl, fs-ext4 callbacks |
| `device` -- `BlockSource` + sector-aligned `FileSource` | [`src/probe.rs`](./src/probe.rs) -- `is_ext4` magic-byte predicate |
| `probe` -- drive-letter selection, `GUID_DEVINTERFACE_DISK`, `DEV_BROADCAST_DEVICEINTERFACE_W` parsing | |
| `templates/installer/` -- WiX MSI + Burn shapes | [`installer/`](./installer/) -- ext4-customised copies of the templates |
| `templates/release.yml` -- GH Actions x64 + arm64 build matrix | [`.github/workflows/release.yml`](./.github/workflows/release.yml) |
| `templates/winget/` -- manifest skeleton | [`winget/v0.1.0/`](./winget/v0.1.0/) -- the actual submission |

The public seam is one trait + four constants:

```rust
use winfsp_fs_skeleton::FsBackend;

struct Ext4Backend;
impl FsBackend for Ext4Backend {
    const FS_NAME: &'static str = "ext4";
    const SERVICE_NAME: &'static str = "ExtFsWatcher";
    const LAUNCHER_SERVICE_CLASS: &'static str = "ext4-mount";
    const FILE_EXTENSION: &'static str = "img";
    fn detect(bytes: &[u8]) -> bool { probe::is_ext4(bytes) }
}
```

`Cmd::Watch` and `Cmd::Service` in [`src/main.rs`](./src/main.rs) just
hand off:

```rust
Cmd::Watch   => winfsp_fs_skeleton::watch::run::<Ext4Backend>(),
Cmd::Service => winfsp_fs_skeleton::service::run::<Ext4Backend>(),
```

## Build

CLI only (any platform):

```
cargo build --release
```

WinFsp mount + auto-mount service (Windows only):

```
cargo build --release --features mount,service
```

The release profile statically links the C runtime via
[`.cargo/config.toml`](./.cargo/config.toml) so the binary has no
`libunwind.dll` import -- required for the SCM session-0 launch path
where the LocalSystem PATH doesn't reach the LLVM-MinGW runtime dir.
`panic = "abort"` is set in `Cargo.toml` for the same release profile.

### WinFsp build prerequisites

- **WinFsp 2.1+** installed on the build/run machine
  ([winfsp.dev](https://winfsp.dev/) -> MSI, or `winget install WinFsp.WinFsp`).
- A forked
  [winfsp-rs](https://github.com/antimatter-studios/winfsp-rs) is checked
  out as a sibling at [`../winfsp-rs/`](../winfsp-rs), pinned to a commit
  from the `fix/guard-strategy-constant-type` branch (path-depended; the upstream PR is pending).
  The fork also requires:
  - `LLVM` for `libclang.dll` (`winget install LLVM.LLVM`)
  - LLVM-MinGW (`winget install MartinStorsjo.LLVM-MinGW.UCRT`)
- `LIBCLANG_PATH=C:\Program Files\LLVM\bin` so bindgen can find `libclang.dll`.
- [winfsp-fs-skeleton](https://github.com/antimatter-studios/winfsp-fs-skeleton)
  is checked out as a sibling at [`../winfsp-fs-skeleton/`](../winfsp-fs-skeleton);
  pure Rust, no extra toolchain requirements.

### Building the installer

After `cargo build --release --features mount,service` finishes:

```powershell
installer\build.ps1 -ExePath target\release\ext4.exe -Arch arm64
```

Produces `dist\ext4-win-driver-<ver>-arm64.msi` and
`dist\ext4-win-driver-<ver>-arm64-Setup.exe`. The script PE-sniffs
`-ExePath` to catch arch mismatches before WiX does. See
[`installer/README.md`](./installer/README.md) for the longer walkthrough
(WiX 7 install, WinFsp redist pin, etc).

## Testing

Scenarios live in [`test-matrix.json`](./test-matrix.json) and the per-project
adapter config in [`fs-windows-test-harness.toml`](./fs-windows-test-harness.toml). Both are
consumed by the shared
[`fs-windows-test-harness`](https://github.com/antimatter-studios/fs-windows-test-harness),
checked out as a sibling repo at
[`../fs-windows-test-harness/`](../fs-windows-test-harness) -- not a submodule.
Its URL and pinned tag (`HARNESS_URL` / `HARNESS_REF`) live in
[`chores.yml`](./chores.yml), next to the other family pins.

After cloning, check out the siblings at their pinned refs:

```sh
chore siblings          # clone or move each sibling to its pin; refuses to touch a dirty one
chore siblings:check    # report where each sibling is, changing nothing
```

CI does not run `chore` (there is no Windows build of it); the workflows read
the same `*_URL` / `*_REF` values out of `chores.yml` and clone the siblings
directly.

Run the test matrix (Mac -> SSH -> Windows VM -> diag pull):

```sh
chore matrix                          # full matrix, quietly
chore matrix -- basic-ro-list         # one scenario (substring filter)
chore matrix -- rw- --verbose         # stream the run as well
```

`chore matrix` builds the host CLI the verifiers use, then runs
`scripts/run-matrix.sh`, which starts the Alpine VM that builds each
scenario's ext4 image and hands off to the harness's `run-tests.sh`. It is
quiet: the whole run (every SSH session, echoed PowerShell command line and
verifier) goes to `tmp/logs/matrix.log`, and what is printed is one verdict
line and the executed-scenario count against its floor. A run that passed
but printed more than the tier's measured budget fails with status 65; the
budgets are the table in `scripts/tier-budgets.txt`, and the runner and
wrapper are rust-fs-core's `scripts/tier.sh` and `scripts/output-budget.sh`,
run in place from `../rust-fs-core`, not copies.

CI runs the same matrix on every pull request, in the `matrix` job on
`windows-latest`: the runner is its own Windows VM over SSH to `localhost`,
and the images are built by the same `_vm-builder.sh` on an Ubuntu runner
first (`EXT4_PREBUILT_IMAGES`), because a Windows runner cannot start the
builder VM.

The first run needs the VM's details. A quiet run has no terminal for the
harness to prompt on, so pass them once as flags and the harness writes
`.test-env` (gitignored) for every later run:

```sh
chore matrix -- --vm-host=USER@IP --ssh-key=/path/to/key --vm-workdir=C:/path/on/vm
```

After a VM IP change or key rotation, pass the new value the same way; any
flag given is written back to `.test-env`.

Diagnostics land under `test-diagnostics/run-<UTC>/`. See the harness's
[`docs/triage-protocol.md`](../fs-windows-test-harness/docs/triage-protocol.md)
for how to read a failure, and
[`docs/multi-agent-protocol.md`](../fs-windows-test-harness/docs/multi-agent-protocol.md)
for running multiple agents against the same matrix.

To move to a new harness release, edit `HARNESS_REF` in `chores.yml` to the
new tag, then re-run `chore siblings` to check it out locally. That one line
is the whole bump: CI picks the new ref up from the same file.

## License

GPL-3.0-or-later -- inherited from the WinFsp Rust bindings. The CLI alone (without
the `mount` feature) doesn't link winfsp and could be relicensed if split
out, but the single-license declaration keeps the distribution unit simple.
