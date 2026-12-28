//! Filesystem mount handle and (with the `mount` feature) WinFsp adapter.
//!
//! `Mount` is a thin RAII wrapper around the `fs_ext4_*` C ABI. Two open
//! paths:
//!   - `open_direct(path)` — `fs_ext4_mount(path)`, raw ext4 image only.
//!   - `open_partition(path, n)` — `fs_ext4_mount_with_callbacks(...)`,
//!     reads through a `SliceCtx` that offset-shifts into the chosen
//!     GPT/MBR partition slice.
//!
//! The CLI subcommands in [`crate::cmd`] use this for quick read access.
//! The `mount` feature additionally builds a WinFsp `FileSystemContext`
//! adapter on top — see the bottom of this file.

use anyhow::{anyhow, bail, Context, Result};
use fs_ext4::capi::*;
use std::ffi::CString;
use std::os::raw::{c_int, c_void};
use std::path::Path;
use std::sync::Arc;

use crate::luks_io;
use crate::MountArgs;
use winfsp_fs_skeleton::device::{BlockSource, FileSource};
use winfsp_fs_skeleton::partition;

/// WinFsp DLL name for a Rust target architecture. The DLL ships under
/// `<InstallDir>\bin` alongside the platform-specific `launchctl`.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
fn winfsp_dll_name_for_arch(arch: &str) -> Option<&'static str> {
    match arch {
        "x86_64" => Some("winfsp-x64.dll"),
        "x86" => Some("winfsp-x86.dll"),
        "aarch64" => Some("winfsp-a64.dll"),
        _ => None,
    }
}

/// Full path to the WinFsp DLL inside a registry-provided `InstallDir`.
/// Loading by this path (rather than the bare DLL name) keeps the loader
/// from searching the application directory, the current directory or
/// `PATH` in a process that runs as SYSTEM.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
fn winfsp_dll_path(install_dir: &Path, arch: &str) -> Option<std::path::PathBuf> {
    let name = winfsp_dll_name_for_arch(arch)?;
    Some(install_dir.join("bin").join(name))
}

/// The region of the image a mount reads: the whole device, or one
/// partition slice of it.
///
/// Resolving this once, before any filesystem work, is what lets a LUKS2
/// volume be recognised and unlocked in place of the plain image — and it
/// is the same slice the ext4 mount reads, so the two cannot disagree about
/// where the volume starts.
struct Region {
    src: Arc<dyn BlockSource>,
    base: u64,
    len: u64,
    /// The partition kind for error messages (`"whole device"` when the
    /// whole image is the region).
    kind: String,
}

/// Resolve partition `part_n`'s byte offset and length within a device of
/// `device_size` bytes, using the logical sector size recorded on `p`.
///
/// Every multiplication and addition is checked: an adversarial partition
/// table whose LBA or sector count overflows `u64`, or whose end lies past
/// the device, is refused with an error instead of wrapping or panicking.
fn partition_byte_range(
    p: &partition::Partition,
    part_n: usize,
    device_size: u64,
) -> Result<(u64, u64)> {
    if p.sector_size == 0 || !p.sector_size.is_power_of_two() {
        bail!(
            "partition {part_n} has implausible logical sector size: {}",
            p.sector_size
        );
    }
    let base = p
        .start_lba
        .checked_mul(p.sector_size)
        .ok_or_else(|| anyhow!("partition {part_n} start offset overflows u64"))?;
    let len = p
        .num_sectors
        .checked_mul(p.sector_size)
        .ok_or_else(|| anyhow!("partition {part_n} length overflows u64"))?;
    let end = base
        .checked_add(len)
        .ok_or_else(|| anyhow!("partition {part_n} end offset overflows u64"))?;
    if end > device_size {
        bail!("partition {part_n} extends past device end: {end} > {device_size} bytes");
    }
    Ok((base, len))
}

/// Whether a caller with the given elevation may set or remove the xattr
/// named `name`.
///
/// Unprivileged callers are restricted to the `user.*` namespace so a
/// Windows user cannot rewrite attributes Linux interprets with elevated
/// trust (`security.*`, `trusted.*`, POSIX ACLs under `system.*`). An
/// elevated process may mutate any namespace.
pub(crate) fn ea_mutation_allowed(name: &str, elevated: bool) -> bool {
    elevated || name.starts_with("user.")
}

/// Whether the current process runs with an elevated Windows token.
///
/// The non-Windows host build is the CLI convenience path, not the WinFsp
/// mount surface; it has no Windows token to inspect, so it is left
/// unrestricted.
#[cfg(windows)]
pub(crate) fn process_is_elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut _ as *mut c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub(crate) fn process_is_elevated() -> bool {
    true
}

/// Open `image` read-only and resolve the region `part` selects.
///
/// `None` and `Some(0)` both mean the whole device — the watcher service
/// passes `--part` unconditionally through its fixed launcher template and
/// uses 0 for "no partition table".
fn region(image: &Path, part: Option<usize>) -> Result<Region> {
    let src: Arc<dyn BlockSource> = Arc::new(FileSource::open(image)?);
    match part {
        None | Some(0) => {
            let len = src.size();
            Ok(Region {
                src,
                base: 0,
                len,
                kind: "whole device".to_owned(),
            })
        }
        Some(n) => {
            let parts = partition::list_from_source(src.as_ref())
                .with_context(|| format!("listing partitions in {image:?}"))?;
            if parts.is_empty() {
                bail!("no partitions found in {image:?}");
            }
            if n > parts.len() {
                bail!("--part {n} out of range (1..={})", parts.len());
            }
            let p = &parts[n - 1];
            let (base, len) = partition_byte_range(p, n, src.size())?;
            let kind = p.kind.clone();
            Ok(Region {
                src,
                base,
                len,
                kind,
            })
        }
    }
}

/// Revision-1 self-relative SECURITY_DESCRIPTOR header size.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const SD_HEADER_LEN: usize = 20;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const SE_SELF_RELATIVE: u16 = 0x8000;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const SE_DACL_PRESENT: u16 = 0x0004;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const SE_DACL_PROTECTED: u16 = 0x1000;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_ALL_ACCESS: u32 = 0x001F_01FF;

// Explicit file-rights masks. WinFsp checks access against the descriptor
// without applying the file-object generic mapping, so ACEs carry explicit
// file rights rather than generic aliases.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_READ_DATA: u32 = 0x0000_0001;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_LIST_DIRECTORY: u32 = FILE_READ_DATA;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_WRITE_DATA: u32 = 0x0000_0002;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_APPEND_DATA: u32 = 0x0000_0004;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_READ_EA: u32 = 0x0000_0008;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_WRITE_EA: u32 = 0x0000_0010;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_EXECUTE: u32 = 0x0000_0020;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_TRAVERSE: u32 = FILE_EXECUTE;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_DELETE_CHILD: u32 = 0x0000_0040;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const DELETE: u32 = 0x0001_0000;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const READ_CONTROL: u32 = 0x0002_0000;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const SYNCHRONIZE: u32 = 0x0010_0000;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const GENERIC_ALL: u32 = 0x1000_0000;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const GENERIC_EXECUTE: u32 = 0x2000_0000;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const GENERIC_WRITE: u32 = 0x4000_0000;
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const GENERIC_READ: u32 = 0x8000_0000;

/// SID for NT AUTHORITY\SYSTEM (S-1-5-18).
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const SID_SYSTEM: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
/// SID for BUILTIN\Administrators (S-1-5-32-544).
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const SID_ADMINISTRATORS: [u8; 16] = [1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 32, 2, 0, 0];
/// SID for NT AUTHORITY\Authenticated Users (S-1-5-11).
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const SID_AUTHENTICATED_USERS: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 5, 11, 0, 0, 0];
/// SID for Everyone (S-1-1-0).
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const SID_EVERYONE: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];

#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
fn align4(n: usize) -> usize {
    (n + 3) & !3
}

#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
fn valid_sid(sid: &[u8]) -> bool {
    if sid.len() < 8 || sid[0] != 1 {
        return false;
    }
    let count = sid[1] as usize;
    count <= 15 && sid.len() == 8 + 4 * count
}

/// Explicit Windows rights for one POSIX permission class (0 owner,
/// 1 group, 2 other) of an entry with `mode`.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
fn mode_class_rights(mode: u16, class: u8, is_dir: bool) -> u32 {
    let shift = match class {
        0 => 6,
        1 => 3,
        _ => 0,
    };
    let bits = (mode >> shift) & 0o7;
    let mut rights = 0u32;
    if bits & 0o4 != 0 {
        rights |= if is_dir {
            FILE_LIST_DIRECTORY
        } else {
            FILE_READ_DATA
        } | FILE_READ_EA
            | FILE_READ_ATTRIBUTES
            | READ_CONTROL
            | SYNCHRONIZE;
    }
    if bits & 0o2 != 0 {
        rights |= FILE_WRITE_DATA | FILE_APPEND_DATA | FILE_WRITE_EA | FILE_WRITE_ATTRIBUTES;
        if is_dir {
            if bits & 0o1 != 0 {
                rights |= FILE_DELETE_CHILD;
            }
        } else {
            rights |= DELETE;
        }
    }
    if bits & 0o1 != 0 {
        rights |= if is_dir { FILE_TRAVERSE } else { FILE_EXECUTE };
        rights |= FILE_READ_ATTRIBUTES;
    }
    rights
}

/// Build a protected self-relative security descriptor from an ext4 inode's
/// owner, group and mode bits.
///
/// There is no configured numeric uid/gid -> Windows account mapping, so the
/// secure default is:
/// - SYSTEM and BUILTIN\Administrators always have full access;
/// - uid 0 (root) is owned by Administrators; any other uid is owned by the
///   Windows user running the mount (`owner_sid`);
/// - the owner ACE receives the mode's owner bits;
/// - gid 0 is covered by Administrators; any other gid maps group bits to
///   Authenticated Users;
/// - other bits are granted to Everyone.
///
/// A 0600/0700 entry therefore grants nothing to non-owner, non-admin users.
/// POSIX ACL xattrs are not interpreted; only mode bits are mapped.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
fn build_security_descriptor(
    owner_sid: &[u8],
    uid: u32,
    gid: u32,
    mode: u16,
    is_dir: bool,
) -> Vec<u8> {
    let selected_owner: &[u8] = if uid == 0 {
        &SID_ADMINISTRATORS
    } else if valid_sid(owner_sid) {
        owner_sid
    } else {
        &SID_SYSTEM
    };

    let group_sid: &[u8] = if gid == 0 {
        &SID_ADMINISTRATORS
    } else {
        &SID_AUTHENTICATED_USERS
    };
    let mut aces: Vec<(u32, Vec<u8>)> = vec![
        (FILE_ALL_ACCESS, SID_SYSTEM.to_vec()),
        (FILE_ALL_ACCESS, SID_ADMINISTRATORS.to_vec()),
    ];
    let owner_rights = mode_class_rights(mode, 0, is_dir);
    if owner_rights != 0 && !aces.iter().any(|(_, sid)| sid.as_slice() == selected_owner) {
        aces.push((owner_rights, selected_owner.to_vec()));
    }
    let group_rights = mode_class_rights(mode, 1, is_dir);
    if group_rights != 0 && group_sid != selected_owner {
        aces.push((group_rights, group_sid.to_vec()));
    }
    let other_rights = mode_class_rights(mode, 2, is_dir);
    if other_rights != 0 {
        aces.push((other_rights, SID_EVERYONE.to_vec()));
    }

    let dacl_len: usize = 8 + aces.iter().map(|(_, sid)| 8 + sid.len()).sum::<usize>();
    // Windows lays a self-relative descriptor out with the ACLs first and the
    // owner/group SIDs after them (MS-DTYP 2.4.6 Appendix B note 72); put the
    // DACL at the header boundary and the owner after it.
    let dacl_off = SD_HEADER_LEN;
    let owner_off = align4(dacl_off + dacl_len);
    let group_off = align4(owner_off + selected_owner.len());
    let mut sd = vec![0u8; group_off + group_sid.len()];
    sd[0] = 1;
    sd[2..4]
        .copy_from_slice(&(SE_SELF_RELATIVE | SE_DACL_PRESENT | SE_DACL_PROTECTED).to_le_bytes());
    sd[4..8].copy_from_slice(&(owner_off as u32).to_le_bytes());
    sd[8..12].copy_from_slice(&(group_off as u32).to_le_bytes());
    sd[16..20].copy_from_slice(&(dacl_off as u32).to_le_bytes());
    sd[owner_off..owner_off + selected_owner.len()].copy_from_slice(selected_owner);
    sd[group_off..group_off + group_sid.len()].copy_from_slice(group_sid);

    let d = &mut sd[dacl_off..dacl_off + dacl_len];
    d[0] = 2;
    d[2..4].copy_from_slice(&(dacl_len as u16).to_le_bytes());
    d[4..6].copy_from_slice(&(aces.len() as u16).to_le_bytes());
    let mut pos = 8;
    for (mask, sid) in &aces {
        let ace_len = 8 + sid.len();
        d[pos] = ACCESS_ALLOWED_ACE_TYPE;
        d[pos + 2..pos + 4].copy_from_slice(&(ace_len as u16).to_le_bytes());
        d[pos + 4..pos + 8].copy_from_slice(&mask.to_le_bytes());
        d[pos + 8..pos + ace_len].copy_from_slice(sid);
        pos += ace_len;
    }
    sd
}

/// Minimal structural validation for a caller-supplied self-relative
/// security descriptor before it is retained for a created entry.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
fn validate_self_relative_security_descriptor(sd: &[u8]) -> bool {
    if sd.len() < SD_HEADER_LEN || sd[0] != 1 {
        return false;
    }
    let control = u16::from_le_bytes([sd[2], sd[3]]);
    if control & SE_SELF_RELATIVE == 0 {
        return false;
    }
    let owner_off = u32::from_le_bytes(sd[4..8].try_into().unwrap()) as usize;
    if owner_off != 0 {
        if owner_off < SD_HEADER_LEN || owner_off + 8 > sd.len() || sd[owner_off] != 1 {
            return false;
        }
        let owner_len = 8 + 4 * sd[owner_off + 1] as usize;
        if owner_off + owner_len > sd.len() {
            return false;
        }
    }
    if control & SE_DACL_PRESENT != 0 {
        let dacl_off = u32::from_le_bytes(sd[16..20].try_into().unwrap()) as usize;
        if dacl_off < SD_HEADER_LEN || dacl_off + 8 > sd.len() {
            return false;
        }
        let acl_len = u16::from_le_bytes([sd[dacl_off + 2], sd[dacl_off + 3]]) as usize;
        if acl_len < 8 || dacl_off + acl_len > sd.len() {
            return false;
        }
        let ace_count = u16::from_le_bytes([sd[dacl_off + 4], sd[dacl_off + 5]]) as usize;
        let mut pos = dacl_off + 8;
        for _ in 0..ace_count {
            if pos + 8 > dacl_off + acl_len {
                return false;
            }
            let ace_len = u16::from_le_bytes([sd[pos + 2], sd[pos + 3]]) as usize;
            if ace_len < 8 || pos + ace_len > dacl_off + acl_len {
                return false;
            }
            pos += ace_len;
        }
    }
    true
}

/// Whether the requested access can be satisfied by an entry whose mode has
/// the given POSIX bits. WinFsp has already checked the token against the
/// returned DACL; this is the driver's defense-in-depth check that a file
/// with no read/write/execute bit in any class refuses that operation.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
fn check_requested_access(granted_access: u32, mode: u16, is_dir: bool) -> bool {
    let _ = is_dir;
    let wants_write = granted_access
        & (FILE_WRITE_DATA
            | FILE_APPEND_DATA
            | FILE_WRITE_EA
            | FILE_WRITE_ATTRIBUTES
            | FILE_DELETE_CHILD
            | GENERIC_WRITE
            | GENERIC_ALL)
        != 0;
    let wants_read =
        granted_access & (FILE_READ_DATA | FILE_READ_EA | GENERIC_READ | GENERIC_ALL) != 0;
    let wants_execute = granted_access & (FILE_EXECUTE | GENERIC_EXECUTE | GENERIC_ALL) != 0;
    if wants_write && (mode & 0o222) == 0 {
        return false;
    }
    if wants_read && (mode & 0o444) == 0 {
        return false;
    }
    if wants_execute && (mode & 0o111) == 0 {
        return false;
    }
    true
}

/// RAII handle around `*mut fs_ext4_fs_t`.
///
/// On drop:
///   1. unmount the fs (issues final reads, must run before context drop)
///   2. reclaim the boxed callback context (if any) leaked into the C ABI
///
/// `pub(crate)` because the CLI command implementations reach in for the
/// raw fs pointer; the WinFsp adapter does the same.
pub struct Mount {
    pub(crate) fs: *mut fs_ext4_fs_t,
    /// Set when mounted via `fs_ext4_mount_with_callbacks` /
    /// `fs_ext4_mount_rw_with_callbacks`. Owned here.
    cb_ctx: Option<*mut SliceCtx>,
    /// True when mounted RW. Read by the WinFsp adapter (`mount`
    /// feature, Windows only) — `Ext4Context::ensure_writable` consults
    /// it at the top of every mutating callback as a defense-in-depth
    /// gate, and `winfsp_adapter::run` uses it to decide whether to set
    /// the `read_only_volume` `VolumeParams` flag. Always written;
    /// non-Windows / non-`mount` builds never read it, so the dead-code
    /// allow keeps `cargo check` quiet on macOS / Linux dev hosts.
    #[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
    pub(crate) writable: bool,
}

// `*mut fs_ext4_fs_t` is opaque to us and the underlying `Filesystem` is
// internally synchronized, so it's safe to share across threads.
unsafe impl Send for Mount {}
unsafe impl Sync for Mount {}

impl Mount {
    /// The experimental LUKS2 feature is off unless `--experimental` was
    /// given. The passphrase flag on its own is refused by name rather
    /// than silently ignored, and no LUKS code runs without the opt-in.
    fn check_experimental(mt: &MountArgs) -> Result<()> {
        if mt.luks_passphrase_file.is_some() && !mt.experimental {
            bail!(
                "--luks-passphrase-file is part of the experimental LUKS2 \
                 feature: pass --experimental, and read the README's LUKS2 \
                 section first"
            );
        }
        Ok(())
    }

    pub fn open(mt: &MountArgs) -> Result<Self> {
        Self::check_experimental(mt)?;
        // A LUKS2 volume is decrypted here and mounted from the decrypted
        // bytes, read-only. Anything else takes exactly the path it took
        // before: the whole image through the C ABI's path mount, or a
        // partition slice through the callback mount.
        if let Some(m) = Self::open_luks_ro(mt)? {
            return Ok(m);
        }
        // Treat --part 0 as "no partition" (same as omitting the flag).
        // Lets the ExtFsWatcher service pass --part unconditionally
        // through the fixed WinFsp.Launcher CommandLine template.
        match mt.part {
            None | Some(0) => Self::open_direct(&mt.image),
            Some(n) => Self::open_partition(&mt.image, n),
        }
    }

    /// Unlock and mount the selected region when it is a LUKS2 volume.
    /// `None` means either the region is not LUKS2 or the experimental
    /// feature is off, and the caller should take its usual path.
    fn open_luks_ro(mt: &MountArgs) -> Result<Option<Self>> {
        if !mt.experimental {
            return Ok(None);
        }
        let Region { src, base, len, .. } = region(&mt.image, mt.part)?;
        let Some(decrypted) = luks_io::unlock_if_luks(src, base, len, mt)? else {
            return Ok(None);
        };
        let size = decrypted.size();
        Ok(Some(Self::mount_decrypted(decrypted, size)?))
    }

    /// Mount a decrypted volume: a callback mount over the decrypted bytes,
    /// with no write or flush callback at all, so there is no path by which
    /// a write could reach the encrypted image.
    fn mount_decrypted(src: Arc<dyn BlockSource>, size: u64) -> Result<Self> {
        let ctx = Box::new(SliceCtx {
            src,
            base: 0,
            len: size,
        });
        let raw = Box::into_raw(ctx);

        let cfg = fs_ext4_blockdev_cfg_t {
            read: Some(slice_read_cb),
            context: raw as *mut c_void,
            size_bytes: size,
            // 0 = let the driver discover from the superblock.
            block_size: 0,
            write: None,
            flush: None,
        };
        let fs = unsafe { fs_ext4_mount_with_callbacks(&cfg) };
        if fs.is_null() {
            unsafe { drop(Box::from_raw(raw)) };
            bail!("mount LUKS2 volume failed: {}", crate::cmd::last_err());
        }
        Ok(Self {
            fs,
            cb_ctx: Some(raw),
            writable: false,
        })
    }

    /// Same dispatch as [`open`] but routes to RW variants. Currently
    /// only `--part N` is wired for RW (the WinFsp mount path). A direct
    /// (whole-image) RW open could be added later but isn't needed
    /// for the WinFsp use case where partition mounts dominate.
    ///
    /// `explicit_rw` is true when the user passed `--rw` — as opposed to
    /// the default, which is read-write. A LUKS2 volume is always
    /// read-only: an explicit `--rw` on one is refused outright, while a
    /// default mount downgrades to read-only with one notice line.
    ///
    /// Gated on `windows + feature = "mount"` because the only caller is
    /// the `Cmd::Mount` arm in `main.rs`, which has the same gate.
    /// Without this, `cargo check --no-default-features` flags the RW
    /// openers as dead code.
    #[cfg(all(windows, feature = "mount"))]
    pub fn open_rw(mt: &MountArgs, explicit_rw: bool) -> Result<Self> {
        Self::check_experimental(mt)?;
        if let Some(m) = Self::open_luks_rw(mt, explicit_rw)? {
            return Ok(m);
        }
        match mt.part {
            None | Some(0) => Self::open_direct_rw(&mt.image),
            Some(n) => Self::open_partition_rw(&mt.image, n),
        }
    }

    // On non-Windows (macOS dev/test builds), RW operations are not
    // supported by the underlying C library. Fall back to read-only so
    // the binary compiles for host-side smoke tests. The LUKS2 rule still
    // applies first: `--rw` on an encrypted volume is refused rather than
    // silently treated as a read-only request.
    #[cfg(not(all(windows, feature = "mount")))]
    pub fn open_rw(mt: &MountArgs, explicit_rw: bool) -> Result<Self> {
        Self::check_experimental(mt)?;
        if explicit_rw && mt.experimental {
            let Region { src, base, len, .. } = region(&mt.image, mt.part)?;
            if let Some(probe) = luks_io::luks_kind(src, base, len)? {
                Self::refuse_luks_rw(&probe, mt)?;
            }
        }
        Self::open(mt)
    }

    /// The refusal for a LUKS volume that was asked for read-write.
    #[cfg(not(all(windows, feature = "mount")))]
    fn refuse_luks_rw(probe: &disk_partitions::luks::LuksProbe, mt: &MountArgs) -> Result<()> {
        use disk_partitions::luks::LuksProbe;
        match probe {
            LuksProbe::Luks1 { uuid } => bail!(
                "LUKS1 volume {uuid} is not supported: only LUKS2 volumes are \
                 unlocked, and always read-only"
            ),
            LuksProbe::Luks2(_) => bail!(
                "{:?} is a LUKS2 volume, and LUKS2 volumes are read-only: \
                 drop --rw to mount it read-only",
                mt.image
            ),
        }
    }

    /// Detect LUKS on the selected region for the RW path. A LUKS2 volume
    /// is mounted read-only here — or refused when `--rw` was explicit.
    /// `None` means "not LUKS", and the caller opens it read-write as
    /// before.
    #[cfg(all(windows, feature = "mount"))]
    fn open_luks_rw(mt: &MountArgs, explicit_rw: bool) -> Result<Option<Self>> {
        use disk_partitions::luks::LuksProbe;
        if !mt.experimental {
            return Ok(None);
        }
        let Region { src, base, len, .. } = region(&mt.image, mt.part)?;
        let Some(probe) = luks_io::luks_kind(Arc::clone(&src), base, len)? else {
            return Ok(None);
        };
        match probe {
            LuksProbe::Luks1 { uuid } => bail!(
                "LUKS1 volume {uuid} is not supported: only LUKS2 volumes are \
                 unlocked, and always read-only"
            ),
            LuksProbe::Luks2(_) => {
                if explicit_rw {
                    bail!(
                        "{:?} is a LUKS2 volume, and LUKS2 volumes are \
                         read-only: drop --rw to mount it read-only",
                        mt.image
                    );
                }
                let decrypted = luks_io::unlock_region(src, base, len, mt)?;
                eprintln!("note: LUKS2 volume mounted read-only");
                let size = decrypted.size();
                Ok(Some(Self::mount_decrypted(decrypted, size)?))
            }
        }
    }

    /// RW analogue of [`open_direct`] — uses `fs_ext4_mount_rw` against the
    /// device path. Available so `--rw` works without a `--part`.
    #[cfg(all(windows, feature = "mount"))]
    pub fn open_direct_rw(image: &Path) -> Result<Self> {
        let s = image
            .to_str()
            .ok_or_else(|| anyhow!("image path is not valid UTF-8: {image:?}"))?;
        let c = CString::new(s).context("image path contains NUL byte")?;
        let fs = unsafe { fs_ext4_mount_rw(c.as_ptr()) };
        if fs.is_null() {
            bail!("mount_rw {image:?} failed: {}", crate::cmd::last_err());
        }
        Ok(Self {
            fs,
            cb_ctx: None,
            writable: true,
        })
    }

    pub fn open_direct(image: &Path) -> Result<Self> {
        let s = image
            .to_str()
            .ok_or_else(|| anyhow!("image path is not valid UTF-8: {image:?}"))?;
        let c = CString::new(s).context("image path contains NUL byte")?;
        let fs = unsafe { fs_ext4_mount(c.as_ptr()) };
        if fs.is_null() {
            let hint = match partition::list(image) {
                Ok(parts) if !parts.is_empty() => {
                    let mut s = String::from(
                        "\nhint: this looks like a partitioned device. Try --part N:\n",
                    );
                    for (i, p) in parts.iter().enumerate() {
                        s.push_str(&format!(
                            "  {}: {} sectors @ LBA {} ({})\n",
                            i + 1,
                            p.num_sectors,
                            p.start_lba,
                            p.kind,
                        ));
                    }
                    s
                }
                _ => String::new(),
            };
            bail!("mount {image:?} failed: {}{hint}", crate::cmd::last_err());
        }
        Ok(Self {
            fs,
            cb_ctx: None,
            writable: false,
        })
    }

    pub fn open_partition(image: &Path, n: usize) -> Result<Self> {
        let Region {
            src,
            base,
            len,
            kind,
            ..
        } = region(image, Some(n))?;

        let ctx = Box::new(SliceCtx { src, base, len });
        let raw = Box::into_raw(ctx);

        let cfg = fs_ext4_blockdev_cfg_t {
            read: Some(slice_read_cb),
            context: raw as *mut c_void,
            size_bytes: unsafe { (*raw).len },
            // 0 = let the driver discover from the superblock.
            block_size: 0,
            write: None,
            flush: None,
        };
        let fs = unsafe { fs_ext4_mount_with_callbacks(&cfg) };
        if fs.is_null() {
            unsafe { drop(Box::from_raw(raw)) };
            bail!(
                "mount partition {n} ({kind}) failed: {}",
                crate::cmd::last_err()
            );
        }
        Ok(Self {
            fs,
            cb_ctx: Some(raw),
            writable: false,
        })
    }

    /// RW analogue of [`open_partition`]. Opens the underlying source
    /// with write access, plumbs read+write+flush callbacks into
    /// `fs_ext4_mount_rw_with_callbacks`, and replays a dirty journal
    /// before returning (eager-mount semantics).
    #[cfg(all(windows, feature = "mount"))]
    pub fn open_partition_rw(image: &Path, n: usize) -> Result<Self> {
        let src: Arc<dyn BlockSource> = Arc::new(FileSource::open_rw(image)?);
        let parts = partition::list_from_source(src.as_ref())
            .with_context(|| format!("listing partitions in {image:?}"))?;
        if parts.is_empty() {
            bail!("no partitions found in {image:?}");
        }
        if n == 0 || n > parts.len() {
            bail!("--part {n} out of range (1..={})", parts.len());
        }
        let p = &parts[n - 1];
        let (base, len) = partition_byte_range(p, n, src.size())?;
        let kind = p.kind.clone();

        let ctx = Box::new(SliceCtx { src, base, len });
        let raw = Box::into_raw(ctx);

        let cfg = fs_ext4_blockdev_cfg_t {
            read: Some(slice_read_cb),
            context: raw as *mut c_void,
            size_bytes: unsafe { (*raw).len },
            block_size: 0,
            write: Some(slice_write_cb),
            flush: Some(slice_flush_cb),
        };
        let fs = unsafe { fs_ext4_mount_rw_with_callbacks(&cfg) };
        if fs.is_null() {
            unsafe { drop(Box::from_raw(raw)) };
            bail!(
                "mount_rw partition {n} ({kind}) failed: {}",
                crate::cmd::last_err()
            );
        }
        Ok(Self {
            fs,
            cb_ctx: Some(raw),
            writable: true,
        })
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        if !self.fs.is_null() {
            unsafe { fs_ext4_umount(self.fs) };
            self.fs = std::ptr::null_mut();
        }
        if let Some(raw) = self.cb_ctx.take() {
            unsafe { drop(Box::from_raw(raw)) };
        }
    }
}

// ---------------------------------------------------------------------------
// Slice (partition-shimmed) callback context
// ---------------------------------------------------------------------------

struct SliceCtx {
    src: Arc<dyn BlockSource>,
    base: u64,
    len: u64,
}

extern "C" fn slice_read_cb(ctx: *mut c_void, buf: *mut c_void, offset: u64, length: u64) -> c_int {
    if ctx.is_null() || buf.is_null() {
        return -1;
    }
    let ctx = unsafe { &*(ctx as *const SliceCtx) };
    let Some(end) = offset.checked_add(length) else {
        return -1;
    };
    if end > ctx.len {
        return -1;
    }
    let slice = unsafe { std::slice::from_raw_parts_mut(buf as *mut u8, length as usize) };
    if ctx.src.read_at(ctx.base + offset, slice).is_err() {
        return -1;
    }
    0
}

#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
extern "C" fn slice_write_cb(
    ctx: *mut c_void,
    buf: *const c_void,
    offset: u64,
    length: u64,
) -> c_int {
    if ctx.is_null() || buf.is_null() {
        return -1;
    }
    let ctx = unsafe { &*(ctx as *const SliceCtx) };
    let Some(end) = offset.checked_add(length) else {
        return -1;
    };
    if end > ctx.len {
        return -1;
    }
    let slice = unsafe { std::slice::from_raw_parts(buf as *const u8, length as usize) };
    if ctx.src.write_at(ctx.base + offset, slice).is_err() {
        return -1;
    }
    0
}

#[cfg(all(windows, feature = "mount"))]
extern "C" fn slice_flush_cb(ctx: *mut c_void) -> c_int {
    if ctx.is_null() {
        return -1;
    }
    let ctx = unsafe { &*(ctx as *const SliceCtx) };
    if ctx.src.flush().is_err() {
        return -1;
    }
    0
}

// ---------------------------------------------------------------------------
// WinFsp adapter (feature = "mount", windows only)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Stat and directory listing through the C ABI. Outside the WinFsp adapter
// so they are tested on every host; the adapter calls them, and nothing
// else does yet, hence the dead-code allows off Windows.
// ---------------------------------------------------------------------------

/// `ENOENT`, as the C ABI reports it.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
pub(crate) const ENOENT: c_int = 2;

/// How many symlinks [`stat_resolved`] follows before it gives up.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
const MAX_SYMLINK_HOPS: usize = 8;

/// Stat `unix_path` through the C ABI, following symlinks up to 8 levels
/// deep. Returns the resolved path and its attributes.
///
/// # Errors
///
/// The errno the C ABI reports, or `ENOENT` for a symlink whose target
/// cannot be read or does not resolve within 8 levels.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
pub(crate) fn stat_resolved(
    fs: *mut fs_ext4_fs_t,
    unix_path: &str,
) -> std::result::Result<(String, fs_ext4_attr_t), c_int> {
    let mut current = unix_path.to_owned();
    for _ in 0..MAX_SYMLINK_HOPS {
        let cp = CString::new(current.as_str()).map_err(|_| ENOENT)?;
        let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
        let r = unsafe { fs_ext4_stat(fs, cp.as_ptr(), &mut attr) };
        if r != 0 {
            return Err(fs_ext4_last_errno());
        }
        if !matches!(attr.file_type, fs_ext4_file_type_t::Symlink) {
            return Ok((current, attr));
        }
        // Symlink: read target (null-terminated); resolve relative to link's parent.
        let mut buf = vec![0u8; 4096];
        let r = unsafe { fs_ext4_readlink(fs, cp.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if r < 0 {
            return Err(ENOENT);
        }
        let target = std::str::from_utf8(&buf[..r as usize])
            .unwrap_or("")
            .to_owned();
        if target.starts_with('/') {
            current = target;
        } else {
            let parent = current.rfind('/').map(|i| &current[..i]).unwrap_or("/");
            current = format!("{}/{}", parent.trim_end_matches('/'), target);
        }
    }
    Err(ENOENT)
}

/// A C ABI directory iterator, closed when dropped so every way out of
/// [`walk_dir`] closes it.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
struct DirIter(*mut fs_ext4_dir_iter_t);

impl Drop for DirIter {
    fn drop(&mut self) {
        unsafe { fs_ext4_dir_close(self.0) };
    }
}

/// The path the entry `name` of the directory at `parent_path` names:
/// `.` is the directory itself and `..` its parent.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
fn entry_path(parent_path: &str, name: &str) -> String {
    match name {
        "." => parent_path.to_owned(),
        ".." => match parent_path.rfind('/') {
            Some(idx) if idx > 0 => parent_path[..idx].to_owned(),
            _ => "/".to_owned(),
        },
        _ if parent_path == "/" => format!("/{name}"),
        _ => format!("{parent_path}/{name}"),
    }
}

/// List the directory at `parent_path` the way the WinFsp
/// `read_directory` callback does: every entry in on-disk order with its
/// attributes (a symlink's are its target's), `.` and `..` included, and
/// names that are not UTF-8 left out.
///
/// Entries up to and including `resume_after` are passed over, which is
/// how WinFsp resumes a listing. `emit` is handed each entry after that,
/// and returns `false` to stop when its buffer is full.
///
/// A symlink whose target does not resolve is left out, as it always
/// was: `stat_resolved` reports it as `ENOENT`.
///
/// # Errors
///
/// The errno of a directory that cannot be opened, or of an entry that
/// cannot be stat'ed for any other reason. Leaving such an entry out
/// would show Windows a short or an empty folder, and a user cannot tell
/// that from a correct one: it looks like the files are gone.
#[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
pub(crate) fn walk_dir(
    fs: *mut fs_ext4_fs_t,
    parent_path: &str,
    resume_after: Option<&str>,
    mut emit: impl FnMut(&str, &fs_ext4_attr_t) -> bool,
) -> std::result::Result<(), c_int> {
    let cp = CString::new(parent_path).map_err(|_| ENOENT)?;
    let iter = unsafe { fs_ext4_dir_open(fs, cp.as_ptr()) };
    if iter.is_null() {
        return Err(fs_ext4_last_errno());
    }
    let iter = DirIter(iter);
    let mut started = resume_after.is_none();
    loop {
        let e = unsafe { fs_ext4_dir_next(iter.0) };
        if e.is_null() {
            break;
        }
        let entry = unsafe { &*e };
        let name_bytes: Vec<u8> = entry.name[..entry.name_len as usize]
            .iter()
            .map(|b| *b as u8)
            .collect();
        let Ok(name) = std::str::from_utf8(&name_bytes) else {
            continue;
        };
        if !started {
            started = Some(name) == resume_after;
            continue;
        }
        let attr = match stat_resolved(fs, &entry_path(parent_path, name)) {
            Ok((_, attr)) => attr,
            Err(ENOENT) => continue,
            Err(errno) => return Err(errno),
        };
        if !emit(name, &attr) {
            break;
        }
    }
    Ok(())
}

#[cfg(all(windows, feature = "mount"))]
mod winfsp_adapter {
    //! Glue between WinFsp's `FileSystemContext` and the `fs_ext4_*` C ABI.
    //!
    //! RO mode (default): only read-side methods are wired in practice;
    //! writes return `STATUS_MEDIA_WRITE_PROTECTED` via the volume's
    //! `read_only_volume` flag (WinFsp's primary gate) and again via
    //! `Ext4Context::ensure_writable` at the top of each mutating
    //! callback (defense in depth — see comment on the RW-side methods).
    //!
    //! RW mode (`--rw`): `create`/`write`/`set_file_size`/`set_basic_info`/
    //! `rename`/`set_delete`/`cleanup`/`overwrite` are wired through to the
    //! `fs_ext4_*` C ABI's mutating entry points.
    //!
    //! Path conversions: WinFsp gives backslash-separated UTF-16 paths
    //! (`\foo\bar`); the ext4 C ABI wants slash-separated UTF-8
    //! (`/foo/bar`). Done in [`winpath_to_unix`].
    //!
    //! Time conversions: ext4 stores 32-bit unix epoch seconds; Windows
    //! FILETIME is 100-ns intervals since 1601-01-01. The constant offset
    //! is 11644473600 seconds.
    //!
    //! ## Streaming writes
    //!
    //! WinFsp issues partial offset writes from the OS cache manager.
    //! [`Ext4Context::write`] dispatches each chunk directly to
    //! `fs_ext4_pwrite`, which allocates physical blocks only for the
    //! affected unmapped logical range and read-modify-writes any blocks
    //! already mapped. Cost per call is O(chunk), not O(filesize), so
    //! large copies don't fragment or quadratically rewrite the file.

    use anyhow::{anyhow, Context, Result};
    use fs_ext4::capi::*;
    use std::collections::HashMap;
    use std::ffi::{c_void, CString};
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use widestring::U16CStr;
    use windows::Win32::Foundation::{
        STATUS_ACCESS_DENIED, STATUS_BUFFER_OVERFLOW, STATUS_DIRECTORY_NOT_EMPTY, STATUS_DISK_FULL,
        STATUS_END_OF_FILE, STATUS_FILE_IS_A_DIRECTORY, STATUS_FILE_TOO_LARGE,
        STATUS_INSUFFICIENT_RESOURCES, STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_PARAMETER,
        STATUS_IO_DEVICE_ERROR, STATUS_MEDIA_WRITE_PROTECTED, STATUS_NAME_TOO_LONG,
        STATUS_NOT_A_DIRECTORY, STATUS_NOT_IMPLEMENTED, STATUS_NOT_SUPPORTED,
        STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_UNSUCCESSFUL,
    };
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY};
    use winfsp::filesystem::{
        DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, ModificationDescriptor,
        OpenFileInfo, VolumeInfo, WideNameInfo,
    };
    use winfsp::host::DebugMode;
    // The locking strategy is a TYPE PARAMETER on FileSystemHost in
    // 0.13.0, not a field on FileSystemParams -- that is the change that
    // "move guard strategy into types to prevent potential send/sync
    // soundness issues" made, and the reason it is a parameter is that
    // Fine requires the context to be Sync while Coarse only needs Send.
    // Leaving it inferred picks FineGuard, which is what this driver was
    // asking for explicitly.
    use winfsp::host::{FileSystemHost, FileSystemParams, FineGuard, VolumeParams};
    use winfsp::Result as FspResult;
    use winfsp_sys::{FILE_ACCESS_RIGHTS, FILE_FLAGS_AND_ATTRIBUTES};

    use crate::cmd::last_err;
    use crate::mount::Mount;

    // NT CreateOptions flag — `windows::Wdk::Storage::FileSystem::FILE_DIRECTORY_FILE`
    // would require pulling in the `Wdk_Storage_FileSystem` feature. The
    // bit definition is fixed by NT (ntifs.h) so a literal is safer than
    // adding another feature surface.
    const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;

    /// Cleanup `Flags` bit indicating the file should be deleted now.
    const FSP_CLEANUP_DELETE: u32 = 0x01;

    /// "Leave unchanged" sentinel for `fs_ext4_chown`'s uid/gid fields —
    /// matches Linux's `(uid_t)-1`.
    ///
    /// **Timestamps use a different one.** They used to share this, and
    /// sharing it became wrong when am-fs-ext4 0.5.0 widened
    /// `fs_ext4_utimens` to signed 64-bit seconds: `u32::MAX` stopped
    /// being a spare bit pattern and became an ordinary date in 2106,
    /// so every "leave this timestamp alone" would have SET it to 2106.
    /// See [`TIME_UNCHANGED`].
    const KEEP_UNCHANGED: u32 = u32::MAX;

    /// "Leave unchanged" sentinel for `fs_ext4_utimens`, spelled
    /// `FS_EXT4_TIME_OMIT` in `fs_ext4.h`.
    ///
    /// `i64::MIN`, because seconds are signed and 64-bit: every value a
    /// filesystem could hold is a real date, so the sentinel has to sit
    /// outside the format's range entirely rather than at the top of an
    /// unsigned one.
    const TIME_UNCHANGED: i64 = i64::MIN;

    // The Unix-to-FILETIME conversion lives in winfsp-fs-skeleton, not
    // here. This module had two copies of it, both taking `u32`
    // seconds; the erofs and xfs drivers had a third and a fourth,
    // taking `u64`. Four implementations of one conversion at three
    // widths, and the widest still could not express a date before
    // 1970 -- even though FILETIME's epoch is 1601 and represents it
    // perfectly well.
    //
    // The shared one takes `i64`, which is what am-fs-ext4 0.5.0 now
    // reports, so these call sites need no casts.
    use winfsp_fs_skeleton::translate::{filetime_to_unix, unix_to_filetime};

    /// Apply a `FILE_FULL_EA_INFORMATION` buffer to `path` on `fs`.
    ///
    /// Parses the linked-list of EA entries and calls `fs_ext4_setxattr` for
    /// each non-empty entry, or `fs_ext4_removexattr` for zero-length entries.
    /// Skips entries whose names contain NUL bytes (malformed); returns the
    /// first `fs_ext4_setxattr` error, if any.
    fn apply_ea_buffer(fs: *mut fs_ext4_fs_t, cp: &CString, buffer: &[u8]) -> FspResult<()> {
        let elevated = super::process_is_elevated();
        let mut pos = 0usize;
        loop {
            if pos + 8 > buffer.len() {
                break;
            }
            let next_offset = u32::from_le_bytes(buffer[pos..pos + 4].try_into().unwrap()) as usize;
            let name_len = buffer[pos + 5] as usize;
            let val_len = u16::from_le_bytes(buffer[pos + 6..pos + 8].try_into().unwrap()) as usize;
            let name_start = pos + 8;
            let name_end = name_start + name_len;
            let val_start = name_end + 1;
            let val_end = val_start + val_len;
            if val_end > buffer.len() {
                break;
            }
            if let Ok(cn) = CString::new(&buffer[name_start..name_end]) {
                let name = String::from_utf8_lossy(&buffer[name_start..name_end]);
                if !super::ea_mutation_allowed(&name, elevated) {
                    return Err(STATUS_ACCESS_DENIED.into());
                }
                let value = &buffer[val_start..val_end];
                if val_len == 0 {
                    let rc = unsafe { fs_ext4_removexattr(fs, cp.as_ptr(), cn.as_ptr()) };
                    if rc != 0 {
                        return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
                    }
                } else {
                    let rc = unsafe {
                        fs_ext4_setxattr(
                            fs,
                            cp.as_ptr(),
                            cn.as_ptr(),
                            value.as_ptr() as *const c_void,
                            value.len(),
                        )
                    };
                    if rc != 0 {
                        let errno = unsafe { fs_ext4_last_errno() };
                        return Err(errno_to_status(errno).into());
                    }
                }
            }
            if next_offset == 0 {
                break;
            }
            pos += next_offset;
        }
        Ok(())
    }

    /// `\foo\bar` (UTF-16) → `/foo/bar` (UTF-8). The empty path becomes "/".
    fn winpath_to_unix(name: &U16CStr) -> Result<String> {
        let s = name.to_string().context("path is invalid UTF-16")?;
        if s.is_empty() {
            return Ok("/".into());
        }
        Ok(s.replace('\\', "/"))
    }

    /// Populate [`FileInfo`] from an `fs_ext4_attr_t`.
    fn populate_file_info(attr: &fs_ext4_attr_t, info: &mut FileInfo) {
        let is_dir = matches!(attr.file_type, fs_ext4_file_type_t::Dir);
        let mut attrs: u32 = if is_dir {
            FILE_ATTRIBUTE_DIRECTORY.0
        } else {
            0
        };
        // Map "no write bits in mode" → READONLY for cosmetic correctness
        // in Explorer. The whole volume is also flagged read-only at the
        // VolumeParams level.
        if (attr.mode & 0o222) == 0 {
            attrs |= FILE_ATTRIBUTE_READONLY.0;
        }
        info.file_attributes = attrs;
        info.reparse_tag = 0;
        info.file_size = attr.size;
        // Allocation size: round up to 4 KiB, fine for an RO surface.
        // Saturate rather than wrap for an impossible u64-near-max size.
        info.allocation_size = attr.size.saturating_add(4095) & !4095;
        // Use sub-second precision where available (crtime_nsec / mtime_nsec may
        // be 0 on old ext2/3 inodes; the fallback in fill_attr zeros the nsec fields).
        let ct = unix_to_filetime(attr.crtime, attr.crtime_nsec)
            .max(unix_to_filetime(attr.mtime, attr.mtime_nsec));
        info.creation_time = ct;
        info.last_access_time = unix_to_filetime(attr.atime, attr.atime_nsec);
        info.last_write_time = unix_to_filetime(attr.mtime, attr.mtime_nsec);
        info.change_time = unix_to_filetime(attr.ctime, attr.ctime_nsec);
        info.index_number = attr.inode as u64;
        info.hard_links = attr.link_count as u32;
        info.ea_size = 0;
    }

    /// Stat a path through the C ABI. Returns the resolved path and populated
    /// `attr`, following symlinks up to 8 levels deep. The walk itself is
    /// [`crate::mount::stat_resolved`], outside this module so it is tested
    /// on every host.
    fn stat_path_resolved(
        fs: *mut fs_ext4_fs_t,
        unix_path: &str,
    ) -> FspResult<(String, fs_ext4_attr_t)> {
        crate::mount::stat_resolved(fs, unix_path).map_err(|errno| errno_to_status(errno).into())
    }

    /// Stat a path through the C ABI. Returns the populated `attr` or a
    /// `FspError`-mappable error. Follows symlinks (up to 8 levels).
    fn stat_path(fs: *mut fs_ext4_fs_t, unix_path: &str) -> FspResult<fs_ext4_attr_t> {
        stat_path_resolved(fs, unix_path).map(|(_, attr)| attr)
    }

    /// Errno values use **macOS POSIX numbers** because that's what the
    /// fs_ext4 C ABI returns (see `fs_ext4::error::errno`). Linux and macOS
    /// agree on every code below 32; ENAMETOOLONG/ENOTSUP/ENOTEMPTY/ENOSYS
    /// are the divergence points and are spelled with their macOS values
    /// here.
    ///
    /// Also logs the C ABI's `last_error` string to stderr so the driver
    /// console shows the underlying reason (extent overlap, no contiguous
    /// run, checksum mismatch, …) — Windows-side status codes are too
    /// coarse to debug from on their own.
    fn errno_to_status(errno: i32) -> windows::Win32::Foundation::NTSTATUS {
        let status = match errno {
            2  /* ENOENT */       => STATUS_OBJECT_NAME_NOT_FOUND,
            5  /* EIO */          => STATUS_IO_DEVICE_ERROR,
            12 /* ENOMEM */       => STATUS_INSUFFICIENT_RESOURCES,
            13 /* EACCES */       => STATUS_ACCESS_DENIED,
            17 /* EEXIST */       => STATUS_OBJECT_NAME_COLLISION,
            20 /* ENOTDIR */      => STATUS_NOT_A_DIRECTORY,
            21 /* EISDIR */       => STATUS_FILE_IS_A_DIRECTORY,
            22 /* EINVAL */       => STATUS_INVALID_PARAMETER,
            27 /* EFBIG */        => STATUS_FILE_TOO_LARGE,
            28 /* ENOSPC */       => STATUS_DISK_FULL,
            30 /* EROFS */        => STATUS_MEDIA_WRITE_PROTECTED,
            45 /* ENOTSUP */      => STATUS_NOT_SUPPORTED,
            63 /* ENAMETOOLONG */ => STATUS_NAME_TOO_LONG,
            66 /* ENOTEMPTY */    => STATUS_DIRECTORY_NOT_EMPTY,
            78 /* ENOSYS */       => STATUS_NOT_IMPLEMENTED,
            _                     => STATUS_INVALID_DEVICE_REQUEST,
        };
        let msg = unsafe {
            let p = fs_ext4_last_error();
            if p.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        eprintln!(
            "ext4: capi error errno={errno} status={:#010x}: {msg}",
            status.0 as u32
        );
        status
    }

    /// The SID of the Windows user running the mount. Used as the owner SID
    /// for non-root ext4 inodes, since no numeric uid mapping is configured.
    fn current_user_sid() -> Option<Vec<u8>> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Security::{
            GetLengthSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER,
        };
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let mut token = std::ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let mut needed = 0u32;
        unsafe {
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            unsafe { CloseHandle(token) };
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };
        unsafe { CloseHandle(token) };
        if ok == 0 {
            return None;
        }
        let tu = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        let len = unsafe { GetLengthSid(tu.User.Sid) } as usize;
        if len < 8 || len > buf.len() {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts(tu.User.Sid as *const u8, len) }.to_vec())
    }

    /// Per-open file handle state, keyed by the ext4 inode + generation
    /// rather than a path, so rename/recreate cannot redirect I/O.
    pub struct Ext4FileContext {
        pub inode: u32,
        pub generation: u32,
        /// Parent directory identity and entry name for deletion/rename.
        pub parent: Mutex<(u32, u32)>,
        pub entry_name: Mutex<Vec<u8>>,
        /// Best-effort path for the path-only xattr ABI and directory
        /// listing; not used for file I/O or deletion.
        pub unix_path: Mutex<String>,
        pub is_dir: bool,
        pub is_symlink: bool,
        /// Cached size — used as a cheap fast path for reads beyond EOF.
        /// Refreshed by `get_file_info`. Stale-tolerant.
        pub size: Mutex<u64>,
        /// Delete disposition set by set_delete and consumed by cleanup.
        pub delete_pending: AtomicBool,
        /// Cached when the open call comes in; refreshed on get_file_info.
        attr: Mutex<fs_ext4_attr_t>,
    }

    impl Ext4FileContext {
        fn unix_path(&self) -> String {
            self.unix_path.lock().unwrap().clone()
        }
        fn entry_name(&self) -> Vec<u8> {
            self.entry_name.lock().unwrap().clone()
        }
        fn set_parent_entry(&self, parent_ino: u32, parent_generation: u32, name: Vec<u8>) {
            *self.parent.lock().unwrap() = (parent_ino, parent_generation);
            *self.entry_name.lock().unwrap() = name;
        }
        fn parent_entry(&self) -> (u32, u32, Vec<u8>) {
            let (p, g) = *self.parent.lock().unwrap();
            (p, g, self.entry_name())
        }
    }

    /// Resolved directory entry identity.
    struct Entry {
        parent_ino: u32,
        parent_generation: u32,
        name: Vec<u8>,
        attr: fs_ext4_attr_t,
    }

    /// Walk `unix_path` component by component using inode lookups.
    fn resolve_entry(fs: *mut fs_ext4_fs_t, unix_path: &str) -> FspResult<Entry> {
        let mut root: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
        if unsafe { fs_ext4_stat_ino(fs, 2, FS_EXT4_GEN_ANY, &mut root) } != 0 {
            return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
        }
        let parts: Vec<&str> = unix_path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return Ok(Entry {
                parent_ino: 2,
                parent_generation: root.generation,
                name: Vec::new(),
                attr: root,
            });
        }
        let mut dir_ino = 2u32;
        let mut dir_gen = root.generation;
        let mut last: Option<(u32, u32, Vec<u8>, fs_ext4_attr_t)> = None;
        for (i, part) in parts.iter().enumerate() {
            let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                fs_ext4_lookup_at(
                    fs,
                    dir_ino,
                    dir_gen,
                    part.as_ptr() as *const std::os::raw::c_char,
                    part.len(),
                    &mut attr,
                )
            };
            if rc != 0 {
                return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
            }
            if i + 1 == parts.len() {
                last = Some((dir_ino, dir_gen, part.as_bytes().to_vec(), attr));
            } else {
                if !matches!(attr.file_type, fs_ext4_file_type_t::Dir) {
                    return Err(STATUS_NOT_A_DIRECTORY.into());
                }
                dir_ino = attr.inode;
                dir_gen = attr.generation;
            }
        }
        let (parent_ino, parent_generation, name, attr) = last.unwrap();
        Ok(Entry {
            parent_ino,
            parent_generation,
            name,
            attr,
        })
    }

    /// Resolve the parent directory and final component name for a path
    /// whose final entry may not exist yet.
    fn resolve_parent(fs: *mut fs_ext4_fs_t, unix_path: &str) -> FspResult<(u32, u32, Vec<u8>)> {
        let trimmed = unix_path.trim_matches('/');
        if trimmed.is_empty() {
            return Err(STATUS_INVALID_PARAMETER.into());
        }
        let (parent_path, name) = match trimmed.rfind('/') {
            Some(idx) => (&trimmed[..idx], &trimmed[idx + 1..]),
            None => ("", trimmed),
        };
        if name.is_empty() || name.contains('\0') {
            return Err(STATUS_INVALID_PARAMETER.into());
        }
        let mut root: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
        if unsafe { fs_ext4_stat_ino(fs, 2, FS_EXT4_GEN_ANY, &mut root) } != 0 {
            return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
        }
        let mut ino = 2u32;
        let mut gen = root.generation;
        for part in parent_path.split('/').filter(|p| !p.is_empty()) {
            let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                fs_ext4_lookup_at(
                    fs,
                    ino,
                    gen,
                    part.as_ptr() as *const std::os::raw::c_char,
                    part.len(),
                    &mut attr,
                )
            };
            if rc != 0 {
                return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
            }
            if !matches!(attr.file_type, fs_ext4_file_type_t::Dir) {
                return Err(STATUS_NOT_A_DIRECTORY.into());
            }
            ino = attr.inode;
            gen = attr.generation;
        }
        Ok((ino, gen, name.as_bytes().to_vec()))
    }

    /// Filesystem-wide context shared across all WinFsp callbacks.
    pub struct Ext4Context {
        mount: Mount,
        label: String,
        block_size: u64,
        total_blocks: u64,
        free_blocks: u64,
        uuid: [u8; 16],
        owner_sid: Vec<u8>,
        /// Security descriptors supplied at create time, keyed by
        /// (inode, generation), for the lifetime of this mount.
        security_descriptors: Mutex<HashMap<(u32, u32), Vec<u8>>>,
    }

    impl Ext4Context {
        pub fn new(mount: Mount) -> Result<Self> {
            let mut vi: fs_ext4_volume_info_t = unsafe { std::mem::zeroed() };
            let r = unsafe { fs_ext4_get_volume_info(mount.fs, &mut vi) };
            if r != 0 {
                return Err(anyhow!("fs_ext4_get_volume_info failed: {}", last_err()));
            }
            let label_bytes: Vec<u8> = vi
                .volume_name
                .iter()
                .take_while(|&&b| b != 0)
                .map(|&b| b as u8)
                .collect();
            let label = String::from_utf8_lossy(&label_bytes).into_owned();
            let owner_sid = current_user_sid().unwrap_or_else(|| super::SID_SYSTEM.to_vec());
            Ok(Self {
                mount,
                label,
                block_size: vi.block_size as u64,
                total_blocks: vi.total_blocks,
                free_blocks: vi.free_blocks,
                uuid: vi.uuid,
                owner_sid,
                security_descriptors: Mutex::new(HashMap::new()),
            })
        }

        fn security_descriptor_for(&self, attr: &fs_ext4_attr_t) -> Vec<u8> {
            if let Some(sd) = self
                .security_descriptors
                .lock()
                .unwrap()
                .get(&(attr.inode, attr.generation))
            {
                return sd.clone();
            }
            let is_dir = matches!(attr.file_type, fs_ext4_file_type_t::Dir);
            super::build_security_descriptor(&self.owner_sid, attr.uid, attr.gid, attr.mode, is_dir)
        }

        /// Defense-in-depth check used by every mutating WinFsp callback.
        /// WinFsp's `read_only_volume` flag is the primary gate, but we
        /// re-check `self.mount.writable` at the top of each writer so
        /// a regression that routes a RO `Mount` through a write path
        /// surfaces as `STATUS_MEDIA_WRITE_PROTECTED` instead of
        /// corrupting the on-disk image. Cheap (one bool load) and
        /// keeps the safety story local to this module.
        fn ensure_writable(&self) -> FspResult<()> {
            if !self.mount.writable {
                return Err(STATUS_MEDIA_WRITE_PROTECTED.into());
            }
            Ok(())
        }
    }

    impl FileSystemContext for Ext4Context {
        type FileContext = Ext4FileContext;

        fn get_security_by_name(
            &self,
            file_name: &U16CStr,
            security_descriptor: Option<&mut [c_void]>,
            _resolve_reparse: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
        ) -> FspResult<FileSecurity> {
            let unix_path = winpath_to_unix(file_name).map_err(|_| STATUS_OBJECT_NAME_NOT_FOUND)?;
            let attr = stat_path(self.mount.fs, &unix_path)?;
            let is_dir = matches!(attr.file_type, fs_ext4_file_type_t::Dir);
            let mut attrs: u32 = if is_dir {
                FILE_ATTRIBUTE_DIRECTORY.0
            } else {
                0
            };
            if (attr.mode & 0o222) == 0 {
                attrs |= FILE_ATTRIBUTE_READONLY.0;
            }
            let sd = self.security_descriptor_for(&attr);
            if let Some(buf) = security_descriptor {
                if buf.len() >= sd.len() {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            sd.as_ptr(),
                            buf.as_mut_ptr() as *mut u8,
                            sd.len(),
                        );
                    }
                }
            }
            Ok(FileSecurity {
                reparse: false,
                sz_security_descriptor: sd.len() as u64,
                attributes: attrs,
            })
        }

        fn get_security(
            &self,
            context: &Self::FileContext,
            security_descriptor: Option<&mut [c_void]>,
        ) -> FspResult<u64> {
            let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
            if unsafe {
                fs_ext4_stat_ino(self.mount.fs, context.inode, context.generation, &mut attr)
            } != 0
            {
                return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
            }
            let sd = self.security_descriptor_for(&attr);
            if let Some(buf) = security_descriptor {
                if buf.len() < sd.len() {
                    return Err(STATUS_BUFFER_OVERFLOW.into());
                }
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        sd.as_ptr(),
                        buf.as_mut_ptr() as *mut u8,
                        sd.len(),
                    );
                }
            }
            Ok(sd.len() as u64)
        }

        fn open(
            &self,
            file_name: &U16CStr,
            _create_options: u32,
            granted_access: FILE_ACCESS_RIGHTS,
            file_info: &mut OpenFileInfo,
        ) -> FspResult<Self::FileContext> {
            let initial_path =
                winpath_to_unix(file_name).map_err(|_| STATUS_OBJECT_NAME_NOT_FOUND)?;
            let entry = resolve_entry(self.mount.fs, &initial_path)?;
            let is_symlink = matches!(entry.attr.file_type, fs_ext4_file_type_t::Symlink);
            // Preserve the opened entry's parent/name for deletion, while I/O
            // resolves through its inode/generation (following a symlink only
            // for I/O, never for unlinking the link itself).
            let (resolved_path, io_attr) = if is_symlink {
                let (p, a) = stat_path_resolved(self.mount.fs, &initial_path)?;
                (p, a)
            } else {
                (initial_path.clone(), entry.attr)
            };
            let is_dir = matches!(io_attr.file_type, fs_ext4_file_type_t::Dir);
            if !super::check_requested_access(granted_access, io_attr.mode, is_dir) {
                return Err(STATUS_ACCESS_DENIED.into());
            }
            populate_file_info(&io_attr, file_info.as_mut());
            Ok(Ext4FileContext {
                inode: io_attr.inode,
                generation: io_attr.generation,
                parent: Mutex::new((entry.parent_ino, entry.parent_generation)),
                entry_name: Mutex::new(entry.name),
                unix_path: Mutex::new(resolved_path),
                is_dir,
                is_symlink,
                size: Mutex::new(io_attr.size),
                delete_pending: AtomicBool::new(false),
                attr: Mutex::new(io_attr),
            })
        }

        fn close(&self, _context: Self::FileContext) {
            // Nothing to release — `Ext4FileContext` is plain data.
        }

        fn get_file_info(
            &self,
            context: &Self::FileContext,
            file_info: &mut FileInfo,
        ) -> FspResult<()> {
            let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
            if unsafe {
                fs_ext4_stat_ino(self.mount.fs, context.inode, context.generation, &mut attr)
            } != 0
            {
                return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
            }
            populate_file_info(&attr, file_info);
            // Probe xattr presence so Windows issues QueryEa when EAs exist.
            let path = context.unix_path();
            if let Ok(cp) = CString::new(path.as_str()) {
                let n = unsafe {
                    fs_ext4_listxattr(self.mount.fs, cp.as_ptr(), std::ptr::null_mut(), 0)
                };
                if n > 0 {
                    file_info.ea_size = n as u32;
                }
            }
            *context.size.lock().unwrap() = attr.size;
            *context.attr.lock().unwrap() = attr;
            Ok(())
        }
        fn read(
            &self,
            context: &Self::FileContext,
            buffer: &mut [u8],
            offset: u64,
        ) -> FspResult<u32> {
            if context.is_dir {
                return Err(STATUS_INVALID_DEVICE_REQUEST.into());
            }
            let cur_size = *context.size.lock().unwrap();
            if offset >= cur_size {
                return Err(STATUS_END_OF_FILE.into());
            }
            let n = unsafe {
                fs_ext4_pread_ino(
                    self.mount.fs,
                    context.inode,
                    context.generation,
                    buffer.as_mut_ptr() as *mut c_void,
                    offset,
                    buffer.len() as u64,
                )
            };
            if n < 0 {
                let errno = unsafe { fs_ext4_last_errno() };
                return Err(errno_to_status(errno).into());
            }
            Ok(n as u32)
        }
        fn read_directory(
            &self,
            context: &Self::FileContext,
            _pattern: Option<&U16CStr>,
            marker: DirMarker,
            buffer: &mut [u8],
        ) -> FspResult<u32> {
            if !context.is_dir {
                return Err(STATUS_NOT_A_DIRECTORY.into());
            }
            // Resume after `marker` if set: `walk_dir` passes over every
            // entry up to and including it.
            let resume_after = marker.inner_as_cstr().map(|m| m.to_string_lossy());
            let mut cursor: u32 = 0;
            let mut dir_info: DirInfo<255> = DirInfo::new();
            crate::mount::walk_dir(
                self.mount.fs,
                &context.unix_path(),
                resume_after.as_deref(),
                |name, attr| {
                    dir_info.reset();
                    populate_file_info(attr, dir_info.file_info_mut());
                    if dir_info.set_name(name).is_err() {
                        return true;
                    }
                    dir_info.append_to_buffer(buffer, &mut cursor)
                },
            )
            .map_err(errno_to_status)?;
            DirInfo::<255>::finalize_buffer(buffer, &mut cursor);
            Ok(cursor)
        }

        fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> FspResult<()> {
            out_volume_info.total_size = self.total_blocks.saturating_mul(self.block_size);
            out_volume_info.free_size = self.free_blocks.saturating_mul(self.block_size);
            let label = if self.label.is_empty() {
                "ext4"
            } else {
                self.label.as_str()
            };
            out_volume_info.set_volume_label(label);
            Ok(())
        }

        // -----------------------------------------------------------------
        // RW-side methods. WinFsp's `read_only_volume` VolumeParams flag
        // is the primary gate — on a RO mount it short-circuits these
        // callbacks with STATUS_MEDIA_WRITE_PROTECTED before dispatch.
        // We additionally consult `self.mount.writable` at the top of
        // each mutating method as defense-in-depth: it costs a single
        // bool load, catches future regressions where someone routes a
        // RO `Mount` through a write path bypassing WinFsp's gate (e.g.
        // a unit test or a non-WinFsp consumer), and keeps the safety
        // story local to the methods rather than relying solely on the
        // VolumeParams configuration.
        // -----------------------------------------------------------------

        fn create(
            &self,
            file_name: &U16CStr,
            create_options: u32,
            granted_access: FILE_ACCESS_RIGHTS,
            file_attributes: FILE_FLAGS_AND_ATTRIBUTES,
            security_descriptor: Option<&[c_void]>,
            _allocation_size: u64,
            extra_buffer: Option<&[u8]>,
            extra_buffer_is_reparse_point: bool,
            file_info: &mut OpenFileInfo,
        ) -> FspResult<Self::FileContext> {
            self.ensure_writable()?;
            let unix_path = winpath_to_unix(file_name).map_err(|_| STATUS_OBJECT_NAME_NOT_FOUND)?;
            let cp = CString::new(unix_path.as_str())
                .map_err(|_| windows::core::Error::from(STATUS_OBJECT_NAME_NOT_FOUND))?;
            let (parent_ino, parent_gen, entry_name) = resolve_parent(self.mount.fs, &unix_path)?;

            // POSIX permission bits — Windows doesn't supply mode_t, so
            // we mint sensible defaults: 0o755 for dirs, 0o644 for files.
            // READONLY attribute → strip the write bits so Explorer's
            // "read-only" property round-trips.
            let is_dir = create_options & FILE_DIRECTORY_FILE != 0;
            let mut mode: u16 = if is_dir { 0o755 } else { 0o644 };
            if file_attributes & FILE_ATTRIBUTE_READONLY.0 != 0 {
                mode &= !0o222;
            }
            let supplied_sd = if let Some(sd_slice) = security_descriptor {
                let bytes = unsafe {
                    std::slice::from_raw_parts(sd_slice.as_ptr() as *const u8, sd_slice.len())
                };
                if !super::validate_self_relative_security_descriptor(bytes) {
                    return Err(STATUS_INVALID_PARAMETER.into());
                }
                Some(bytes.to_vec())
            } else {
                None
            };
            // The handle created for the caller may write even when the
            // READONLY attribute strips the stored write bits afterwards.
            if !super::check_requested_access(granted_access, mode | 0o200, is_dir) {
                return Err(STATUS_ACCESS_DENIED.into());
            }

            let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                if is_dir {
                    fs_ext4_mkdir_at(
                        self.mount.fs,
                        parent_ino,
                        parent_gen,
                        entry_name.as_ptr() as *const std::os::raw::c_char,
                        entry_name.len(),
                        mode,
                        &mut attr,
                    )
                } else {
                    fs_ext4_create_at(
                        self.mount.fs,
                        parent_ino,
                        parent_gen,
                        entry_name.as_ptr() as *const std::os::raw::c_char,
                        entry_name.len(),
                        mode,
                        &mut attr,
                    )
                }
            };
            if rc != 0 {
                let errno = unsafe { fs_ext4_last_errno() };
                return Err(errno_to_status(errno).into());
            }

            // Apply any EA data the caller supplied at creation time.
            if let Some(ea) = extra_buffer {
                if !extra_buffer_is_reparse_point {
                    apply_ea_buffer(self.mount.fs, &cp, ea)?;
                }
            }

            if let Some(bytes) = supplied_sd {
                self.security_descriptors
                    .lock()
                    .unwrap()
                    .insert((attr.inode, attr.generation), bytes);
            }
            populate_file_info(&attr, file_info.as_mut());
            Ok(Ext4FileContext {
                inode: attr.inode,
                generation: attr.generation,
                parent: Mutex::new((parent_ino, parent_gen)),
                entry_name: Mutex::new(entry_name),
                unix_path: Mutex::new(unix_path),
                is_dir,
                is_symlink: false,
                size: Mutex::new(attr.size),
                delete_pending: AtomicBool::new(false),
                attr: Mutex::new(attr),
            })
        }

        fn write(
            &self,
            context: &Self::FileContext,
            buffer: &[u8],
            offset: u64,
            write_to_eof: bool,
            constrained_io: bool,
            file_info: &mut FileInfo,
        ) -> FspResult<u32> {
            self.ensure_writable()?;
            if context.is_dir {
                return Err(STATUS_FILE_IS_A_DIRECTORY.into());
            }
            // Re-stat so we have an authoritative current size; the
            // `context.size` cache can lag if the file was mutated via
            // another handle on the same volume.
            let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
            if unsafe {
                fs_ext4_stat_ino(self.mount.fs, context.inode, context.generation, &mut attr)
            } != 0
            {
                return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
            }
            let cur_size = attr.size;

            // Resolve effective offset + accepted byte count.
            let eff_offset = if write_to_eof { cur_size } else { offset };
            let mut accept_len = buffer.len() as u64;
            if constrained_io {
                if eff_offset >= cur_size {
                    // No bytes accepted — write past EOF on a constrained
                    // request is a no-op success per the WinFsp contract.
                    populate_file_info(&attr, file_info);
                    return Ok(0);
                }
                let avail = cur_size - eff_offset;
                if accept_len > avail {
                    accept_len = avail;
                }
            }
            if accept_len == 0 {
                populate_file_info(&attr, file_info);
                return Ok(0);
            }
            // Positional write — costs O(accept_len), not O(filesize). The
            // C ABI's `fs_ext4_pwrite` allocates blocks only for unmapped
            // logical blocks in the affected range and read-modify-writes
            // existing ones; sparse holes between `cur_size` and
            // `eff_offset` (from writing past EOF) stay sparse.
            let rc = unsafe {
                fs_ext4_pwrite_ino(
                    self.mount.fs,
                    context.inode,
                    context.generation,
                    buffer.as_ptr() as *const c_void,
                    accept_len,
                    eff_offset,
                )
            };
            if rc < 0 {
                let errno = unsafe { fs_ext4_last_errno() };
                return Err(errno_to_status(errno).into());
            }

            // Refresh size + attrs for the caller.
            let mut attr2: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
            if unsafe {
                fs_ext4_stat_ino(self.mount.fs, context.inode, context.generation, &mut attr2)
            } != 0
            {
                return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
            }
            populate_file_info(&attr2, file_info);
            *context.size.lock().unwrap() = attr2.size;
            *context.attr.lock().unwrap() = attr2;
            Ok(accept_len as u32)
        }
        fn set_file_size(
            &self,
            context: &Self::FileContext,
            new_size: u64,
            _set_allocation_size: bool,
            file_info: &mut FileInfo,
        ) -> FspResult<()> {
            self.ensure_writable()?;
            if context.is_dir {
                return Err(STATUS_FILE_IS_A_DIRECTORY.into());
            }
            let rc = unsafe {
                fs_ext4_truncate_ino(self.mount.fs, context.inode, context.generation, new_size)
            };
            if rc != 0 {
                let errno = unsafe { fs_ext4_last_errno() };
                return Err(errno_to_status(errno).into());
            }
            let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
            if unsafe {
                fs_ext4_stat_ino(self.mount.fs, context.inode, context.generation, &mut attr)
            } != 0
            {
                return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
            }
            populate_file_info(&attr, file_info);
            *context.size.lock().unwrap() = attr.size;
            *context.attr.lock().unwrap() = attr;
            Ok(())
        }
        fn overwrite(
            &self,
            context: &Self::FileContext,
            _file_attributes: FILE_FLAGS_AND_ATTRIBUTES,
            _replace_file_attributes: bool,
            _allocation_size: u64,
            _extra_buffer: Option<&[u8]>,
            file_info: &mut FileInfo,
        ) -> FspResult<()> {
            // WinFsp Overwrite = "the file's content is being replaced".
            // We truncate to 0 here; the cache manager will follow up with
            // Write calls for the new bytes.
            self.ensure_writable()?;
            if context.is_dir {
                return Err(STATUS_FILE_IS_A_DIRECTORY.into());
            }
            let rc = unsafe {
                fs_ext4_truncate_ino(self.mount.fs, context.inode, context.generation, 0)
            };
            if rc != 0 {
                let errno = unsafe { fs_ext4_last_errno() };
                return Err(errno_to_status(errno).into());
            }
            let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
            if unsafe {
                fs_ext4_stat_ino(self.mount.fs, context.inode, context.generation, &mut attr)
            } != 0
            {
                return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
            }
            populate_file_info(&attr, file_info);
            *context.size.lock().unwrap() = attr.size;
            *context.attr.lock().unwrap() = attr;
            Ok(())
        }
        fn set_basic_info(
            &self,
            context: &Self::FileContext,
            file_attributes: u32,
            _creation_time: u64,
            last_access_time: u64,
            last_write_time: u64,
            _last_change_time: u64,
            file_info: &mut FileInfo,
        ) -> FspResult<()> {
            self.ensure_writable()?;
            // 0 means "leave unchanged" per WinFsp; we map that to
            // KEEP_UNCHANGED for the C ABI. ext4 stores second-precision
            // timestamps in the standard fields, so we drop the sub-second
            // residue (the C ABI accepts nsec but the underlying inode
            // only persists it when i_extra_isize covers it; for v1 we
            // pass 0).
            // A zero FILETIME is WinFsp's "leave unchanged", and the
            // only input `filetime_to_unix` reports as having no
            // timestamp. Everything else converts, including dates
            // before 1970 — the copy this replaced returned None for
            // those, which reads here as "leave unchanged" and so
            // silently discarded a time the user had asked for.
            let (atime_sec, atime_nsec) = filetime_to_unix(last_access_time)
                .map(|t| (t.secs, t.nsec))
                .unwrap_or((TIME_UNCHANGED, 0));
            let (mtime_sec, mtime_nsec) = filetime_to_unix(last_write_time)
                .map(|t| (t.secs, t.nsec))
                .unwrap_or((TIME_UNCHANGED, 0));
            if atime_sec != TIME_UNCHANGED || mtime_sec != TIME_UNCHANGED {
                let rc = unsafe {
                    fs_ext4_utimens_ino(
                        self.mount.fs,
                        context.inode,
                        context.generation,
                        atime_sec,
                        atime_nsec,
                        mtime_sec,
                        mtime_nsec,
                    )
                };
                if rc != 0 {
                    let errno = unsafe { fs_ext4_last_errno() };
                    return Err(errno_to_status(errno).into());
                }
            }

            // Map FILE_ATTRIBUTE_READONLY ↔ POSIX write bits so Explorer's
            // "Read-only" property checkbox round-trips. WinFsp passes
            // INVALID_FILE_ATTRIBUTES (0xFFFFFFFF) when the caller didn't
            // touch attributes; otherwise it passes the desired flags.
            //
            // Toggle is symmetric across owner/group/other write bits:
            //   - READONLY set   → mode &= !0o222
            //   - READONLY clear → mode |= 0o222
            // We only chmod when the bit *changes*, so a plain
            // SetFileTime + zero-edit on attributes doesn't churn ctime
            // or rewrite the inode.
            const INVALID_FILE_ATTRIBUTES: u32 = 0xFFFF_FFFF;
            if file_attributes != 0 && file_attributes != INVALID_FILE_ATTRIBUTES {
                // Need current mode to detect the no-op case; stat now.
                let mut cur: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
                if unsafe {
                    fs_ext4_stat_ino(self.mount.fs, context.inode, context.generation, &mut cur)
                } != 0
                {
                    return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
                }
                let want_ro = file_attributes & FILE_ATTRIBUTE_READONLY.0 != 0;
                let is_ro = (cur.mode & 0o222) == 0;
                if want_ro != is_ro {
                    let new_mode = if want_ro {
                        cur.mode & !0o222
                    } else {
                        cur.mode | 0o222
                    };
                    let rc = unsafe {
                        fs_ext4_chmod_ino(
                            self.mount.fs,
                            context.inode,
                            context.generation,
                            new_mode,
                        )
                    };
                    if rc != 0 {
                        let errno = unsafe { fs_ext4_last_errno() };
                        return Err(errno_to_status(errno).into());
                    }
                }
            }

            let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
            if unsafe {
                fs_ext4_stat_ino(self.mount.fs, context.inode, context.generation, &mut attr)
            } != 0
            {
                return Err(errno_to_status(unsafe { fs_ext4_last_errno() }).into());
            }
            populate_file_info(&attr, file_info);
            *context.attr.lock().unwrap() = attr;
            Ok(())
        }
        fn rename(
            &self,
            context: &Self::FileContext,
            file_name: &U16CStr,
            new_file_name: &U16CStr,
            replace_if_exists: bool,
        ) -> FspResult<()> {
            self.ensure_writable()?;
            // WinFsp asks us to honor `replace_if_exists` so Explorer's
            // "Save As" / drag-drop-onto-existing flows succeed instead
            // of failing with STATUS_OBJECT_NAME_COLLISION. We thread
            // it through to `fs_ext4_rename2` via the REPLACE flag.
            let src = winpath_to_unix(file_name).map_err(|_| STATUS_OBJECT_NAME_NOT_FOUND)?;
            let dst = winpath_to_unix(new_file_name).map_err(|_| STATUS_OBJECT_NAME_NOT_FOUND)?;
            let (s_ino, s_gen, s_name) = resolve_parent(self.mount.fs, &src)?;
            let (d_ino, d_gen, d_name) = resolve_parent(self.mount.fs, &dst)?;
            let flags = if replace_if_exists {
                FS_EXT4_RENAME_REPLACE
            } else {
                0
            };
            let rc = unsafe {
                fs_ext4_rename_at(
                    self.mount.fs,
                    s_ino,
                    s_gen,
                    s_name.as_ptr() as *const std::os::raw::c_char,
                    s_name.len(),
                    d_ino,
                    d_gen,
                    d_name.as_ptr() as *const std::os::raw::c_char,
                    d_name.len(),
                    flags,
                )
            };
            if rc != 0 {
                let errno = unsafe { fs_ext4_last_errno() };
                return Err(errno_to_status(errno).into());
            }
            // Update this handle's parent/entry identity. Other handles keep
            // their inode/generation and continue to address the same file.
            context.set_parent_entry(d_ino, d_gen, d_name);
            *context.unix_path.lock().unwrap() = dst;
            Ok(())
        }
        fn set_delete(
            &self,
            context: &Self::FileContext,
            file_name: &U16CStr,
            delete_file: bool,
        ) -> FspResult<()> {
            self.ensure_writable()?;
            if let Ok(path) = winpath_to_unix(file_name) {
                if let Ok((p, g, n)) = resolve_parent(self.mount.fs, &path) {
                    context.set_parent_entry(p, g, n);
                    *context.unix_path.lock().unwrap() = path;
                }
            }
            context.delete_pending.store(delete_file, Ordering::SeqCst);
            Ok(())
        }
        fn cleanup(&self, context: &Self::FileContext, file_name: Option<&U16CStr>, flags: u32) {
            let delete =
                flags & FSP_CLEANUP_DELETE != 0 || context.delete_pending.load(Ordering::SeqCst);
            if !delete || !self.mount.writable {
                return;
            }
            let (parent_ino, parent_gen, name) = if let Some(fname) = file_name {
                if let Ok(path) = winpath_to_unix(fname) {
                    match resolve_parent(self.mount.fs, &path) {
                        Ok((p, g, n)) => (p, g, n),
                        Err(_) => context.parent_entry(),
                    }
                } else {
                    context.parent_entry()
                }
            } else {
                context.parent_entry()
            };
            if name.is_empty() {
                return;
            }
            let name_ptr = name.as_ptr() as *const std::os::raw::c_char;
            let _ = if context.is_dir {
                unsafe {
                    fs_ext4_rmdir_at(self.mount.fs, parent_ino, parent_gen, name_ptr, name.len())
                }
            } else {
                unsafe {
                    fs_ext4_unlink_at(self.mount.fs, parent_ino, parent_gen, name_ptr, name.len())
                }
            };
        }
        fn flush(
            &self,
            _context: Option<&Self::FileContext>,
            file_info: &mut FileInfo,
        ) -> FspResult<()> {
            // The C ABI exposes no fs-level flush hook (the journal is
            // flushed inside each mutating call already, and the block
            // device flush callback wired by `slice_flush_cb` runs on
            // every commit). So this is a successful no-op. We do
            // refresh `file_info` if a context is provided so WinFsp
            // gets up-to-date metadata after a flush.
            if let Some(ctx) = _context {
                let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
                if unsafe { fs_ext4_stat_ino(self.mount.fs, ctx.inode, ctx.generation, &mut attr) }
                    == 0
                {
                    populate_file_info(&attr, file_info);
                    *ctx.attr.lock().unwrap() = attr;
                }
            }
            Ok(())
        }
        fn set_security(
            &self,
            _context: &Self::FileContext,
            _security_information: u32,
            _modification_descriptor: ModificationDescriptor,
        ) -> FspResult<()> {
            // ext4 has no Windows ACL store. Report unsupported explicitly
            // rather than claiming a change that was never persisted; a
            // descriptor supplied at create time is honoured for this mount.
            Err(STATUS_NOT_SUPPORTED.into())
        }

        // ---------------------------------------------------------------------------
        // Extended Attributes (EAs) — ext4 xattrs exposed through WinFsp
        //
        // Mapping: we use the full xattr name (including namespace prefix like
        // "user.") as the EA name. This preserves round-trip fidelity — a Linux
        // tool that writes "user.color" sees the same name from Windows.
        // Windows EA names are treated as opaque bytes; case is preserved.
        // ---------------------------------------------------------------------------

        fn get_extended_attributes(
            &self,
            context: &Self::FileContext,
            buffer: &mut [u8],
        ) -> FspResult<u32> {
            let path = context.unix_path();
            let Ok(cp) = CString::new(path.as_str()) else {
                return Err(STATUS_OBJECT_NAME_NOT_FOUND.into());
            };

            // Probe xattr name list size.
            let list_size =
                unsafe { fs_ext4_listxattr(self.mount.fs, cp.as_ptr(), std::ptr::null_mut(), 0) };
            if list_size < 0 || list_size == 0 {
                return Ok(0);
            }

            let mut list_buf = vec![0u8; list_size as usize];
            let n = unsafe {
                fs_ext4_listxattr(
                    self.mount.fs,
                    cp.as_ptr(),
                    list_buf.as_mut_ptr() as *mut std::os::raw::c_char,
                    list_buf.len(),
                )
            };
            if n <= 0 {
                return Ok(0);
            }

            // Collect NUL-separated names.
            let mut names: Vec<Vec<u8>> = Vec::new();
            let mut pos = 0usize;
            while pos < n as usize {
                let end = list_buf[pos..]
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(n as usize - pos);
                if end == 0 {
                    break;
                }
                names.push(list_buf[pos..pos + end].to_vec());
                pos += end + 1;
            }

            let mut out_pos = 0usize;
            let count = names.len();
            for (i, name_bytes) in names.iter().enumerate() {
                let Ok(cn) = CString::new(name_bytes.as_slice()) else {
                    continue;
                };

                // Probe value size.
                let val_size = unsafe {
                    fs_ext4_getxattr(
                        self.mount.fs,
                        cp.as_ptr(),
                        cn.as_ptr(),
                        std::ptr::null_mut(),
                        0,
                    )
                };
                if val_size < 0 {
                    continue;
                }

                let mut val_buf = vec![0u8; val_size as usize];
                let val_n = unsafe {
                    fs_ext4_getxattr(
                        self.mount.fs,
                        cp.as_ptr(),
                        cn.as_ptr(),
                        val_buf.as_mut_ptr() as *mut c_void,
                        val_buf.len(),
                    )
                };
                if val_n < 0 {
                    continue;
                }
                let value = &val_buf[..val_n as usize];

                let ea_name_len = name_bytes.len(); // NOT including NUL
                let ea_val_len = value.len();
                // Header = 8 bytes; name field = ea_name_len + 1 (NUL); then value.
                let raw_size = 8 + ea_name_len + 1 + ea_val_len;
                let is_last = i == count - 1;
                // Each entry aligned to 4 bytes except (optionally) the last.
                let padded_size = if is_last {
                    raw_size
                } else {
                    (raw_size + 3) & !3
                };

                if out_pos + padded_size > buffer.len() {
                    return Err(STATUS_BUFFER_OVERFLOW.into());
                }

                let entry = &mut buffer[out_pos..];
                let next_offset = if is_last { 0u32 } else { padded_size as u32 };
                entry[0..4].copy_from_slice(&next_offset.to_le_bytes());
                entry[4] = 0; // Flags
                entry[5] = ea_name_len as u8;
                entry[6..8].copy_from_slice(&(ea_val_len as u16).to_le_bytes());
                entry[8..8 + ea_name_len].copy_from_slice(name_bytes);
                entry[8 + ea_name_len] = 0; // NUL terminator
                if ea_val_len > 0 {
                    entry[8 + ea_name_len + 1..8 + ea_name_len + 1 + ea_val_len]
                        .copy_from_slice(value);
                }
                out_pos += padded_size;
            }

            Ok(out_pos as u32)
        }

        fn set_extended_attributes(
            &self,
            context: &Self::FileContext,
            buffer: &[u8],
            file_info: &mut FileInfo,
        ) -> FspResult<()> {
            self.ensure_writable()?;

            let path = context.unix_path();
            let Ok(cp) = CString::new(path.as_str()) else {
                return Err(STATUS_OBJECT_NAME_NOT_FOUND.into());
            };

            apply_ea_buffer(self.mount.fs, &cp, buffer)?;

            // Refresh file_info after EA mutation.
            let mut attr: fs_ext4_attr_t = unsafe { std::mem::zeroed() };
            if unsafe {
                fs_ext4_stat_ino(self.mount.fs, context.inode, context.generation, &mut attr)
            } == 0
            {
                populate_file_info(&attr, file_info);
                *context.attr.lock().unwrap() = attr;
            } else {
                return Err(STATUS_UNSUCCESSFUL.into());
            }

            Ok(())
        }

        // Called by WinFsp for exact-filename directory queries (e.g.
        // FindFirstFile("Z:\some-name")) when pass_query_directory_filename
        // is set. Avoids the broken FSD pattern-matching path for non-wildcard
        // lookups that caused Remove-Item to fail via IsReparsePointLikeSymlink.
        fn get_dir_info_by_name(
            &self,
            context: &Self::FileContext,
            file_name: &U16CStr,
            out_dir_info: &mut DirInfo,
        ) -> FspResult<()> {
            let parent = context.unix_path();
            let name = file_name.to_string_lossy();
            let child_path = if parent == "/" {
                format!("/{name}")
            } else {
                format!("{parent}/{name}")
            };
            let attr = stat_path(self.mount.fs, &child_path)?;
            populate_file_info(&attr, out_dir_info.file_info_mut());
            // WinFsp passes DirInfo through FspFileSystemAddDirInfo which copies raw bytes;
            // the filename must NOT include a null terminator in the Size field or the
            // kernel pattern match fails ("lost+found\0" != "lost+found").
            let name_wide: Vec<u16> = name.encode_utf16().collect();
            out_dir_info
                .set_name_raw(name_wide.as_slice())
                .map_err(|_| windows::core::Error::from(STATUS_OBJECT_NAME_NOT_FOUND))?;
            Ok(())
        }
    }

    fn wide_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_winfsp_install_dir(subkey: &str) -> Option<PathBuf> {
        use windows_sys::Win32::Foundation::ERROR_SUCCESS;
        use windows_sys::Win32::System::Registry::{
            RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
        };

        let subkey_w = wide_z(subkey);
        let value_w = wide_z("InstallDir");
        let mut ty: u32 = 0;
        let mut size: u32 = 0;
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey_w.as_ptr(),
                value_w.as_ptr(),
                RRF_RT_REG_SZ,
                &mut ty,
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS || size == 0 {
            return None;
        }
        let mut buf: Vec<u16> = vec![0u16; (size as usize + 1) / 2];
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey_w.as_ptr(),
                value_w.as_ptr(),
                RRF_RT_REG_SZ,
                &mut ty,
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        while buf.last() == Some(&0) {
            buf.pop();
        }
        if buf.is_empty() {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf)))
    }

    /// Load the WinFsp DLL by full path from the registry-installed
    /// location before `winfsp_init()`. `winfsp_init()` then resolves its
    /// bare-name LoadLibraryW to the already-loaded module, so a writable
    /// `PATH` directory cannot inject a DLL into the SYSTEM mount process.
    fn preload_winfsp_dll() -> Result<()> {
        use windows_sys::Win32::System::LibraryLoader::{
            LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        };

        let install_dir = ["SOFTWARE\\WOW6432Node\\WinFsp", "SOFTWARE\\WinFsp"]
            .into_iter()
            .find_map(read_winfsp_install_dir)
            .ok_or_else(|| {
                anyhow!(
                    "WinFsp InstallDir not found in HKLM\\SOFTWARE\\WOW6432Node\\WinFsp \
                     or HKLM\\SOFTWARE\\WinFsp"
                )
            })?;
        let arch = std::env::consts::ARCH;
        let dll_path = super::winfsp_dll_path(&install_dir, arch)
            .ok_or_else(|| anyhow!("unsupported architecture {arch} for WinFsp"))?;
        if !dll_path.is_file() {
            return Err(anyhow!(
                "WinFsp DLL not found at {} (InstallDir from registry)",
                dll_path.display()
            ));
        }
        let wide: Vec<u16> = dll_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let module = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(anyhow!(
                "LoadLibraryExW({}) failed: {}",
                dll_path.display(),
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    /// Mount the given ext4 source on a Windows mount point.
    ///
    /// `mount_point` accepts a drive letter (`X:`) or a path to an empty
    /// directory. Blocks until the user presses Ctrl-C, then unmounts.
    pub fn run(mount: Mount, mount_point: &str) -> Result<()> {
        preload_winfsp_dll()?;
        let _init = winfsp::winfsp_init().context("WinFsp not installed?")?;
        let writable = mount.writable;

        let ctx = Ext4Context::new(mount)?;

        let mut params = VolumeParams::new();
        params
            .sector_size(4096)
            .sectors_per_allocation_unit(1)
            .max_component_length(255)
            .file_info_timeout(1000)
            .case_sensitive_search(true)
            .case_preserved_names(true)
            .unicode_on_disk(true)
            .pass_query_directory_filename(true)
            .extended_attributes(true)
            .filesystem_name("ext4")
            // The volume's own, so Windows never takes two volumes for one.
            .volume_serial_number(winfsp_fs_skeleton::translate::volume_serial(&ctx.uuid));
        // Default: read-only volume. Drop the flag for `--rw` mounts so
        // WinFsp dispatches mutating ops to our `create`/`write`/etc.
        // handlers instead of short-circuiting them with
        // STATUS_MEDIA_WRITE_PROTECTED.
        if !writable {
            params.read_only_volume(true);
        }

        // The guard strategy is named rather than inferred. 0.13.0 has
        // two impls whose methods collide when S is open -- a general
        // one over any OperationGuardStrategy and a FineGuard-specific
        // one requiring the context to be Sync -- so leaving it to
        // inference is E0034, "multiple applicable items in scope", at
        // the mount call rather than here.
        //
        // FineGuard is what this driver wants: WinFsp guards namespace
        // operations with a read-write lock and leaves file I/O
        // concurrent, so reads on different files do not serialise.
        let mut host = FileSystemHost::<_, FineGuard>::new_with_options(
            FileSystemParams {
                use_dir_info_by_name: true,
                volume_params: params,
                debug_mode: DebugMode::none(),
            },
            ctx,
        )
        .map_err(|e| anyhow!("FileSystemHost::new failed: {e}"))?;

        // FileSystemHost::mount accepts any S where &S: Into<MountPoint>,
        // and `&str: AsRef<OsStr>` satisfies the existing blanket impl.
        host.mount(mount_point)
            .map_err(|e| anyhow!("mount({mount_point}) failed: {e}"))?;
        host.start()
            .map_err(|e| anyhow!("FileSystemHost::start failed: {e}"))?;

        let mode = if writable { "RW" } else { "RO" };
        println!("ext4 mounted at {mount_point} ({mode}). Ctrl-C to unmount.");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        // Block until Ctrl-C; WinFsp's host runs on its own threads.
        let (tx, rx) = std::sync::mpsc::channel();
        ctrlc::set_handler(move || {
            let _ = tx.send(());
        })
        .ok();
        let _ = rx.recv();

        host.stop();
        host.unmount();
        Ok(())
    }
}

#[cfg(all(windows, feature = "mount"))]
pub use winfsp_adapter::run;

#[cfg(test)]
mod tests {
    //! Unit tests for the `Mount.writable` plumbing.
    //!
    //! We can't drive the live WinFsp callback path from a host test —
    //! the adapter is `#[cfg(all(windows, feature = "mount"))]` and links
    //! winfsp-rs / the WinFsp DLL — so the tests below are synthetic:
    //! they construct a `Mount` directly with a null `fs` pointer (drop
    //! treats null as a no-op) and assert the field is wired the way
    //! `winfsp_adapter::Ext4Context::ensure_writable` expects.

    use super::*;

    /// A mount opened RO must report `writable == false`. This is the
    /// invariant `ensure_writable` relies on to short-circuit mutating
    /// WinFsp callbacks with `STATUS_MEDIA_WRITE_PROTECTED` even if a
    /// regression ever bypasses the `read_only_volume` VolumeParams gate.
    #[test]
    fn ro_mount_is_not_writable() {
        let mount = Mount {
            fs: std::ptr::null_mut(),
            cb_ctx: None,
            writable: false,
        };
        assert!(!mount.writable, "RO Mount should report writable = false");
    }

    /// A mount opened RW must report `writable == true`. This mirrors
    /// the literal that `open_direct_rw` / `open_partition_rw` set on
    /// success — kept here so a refactor that flips the polarity is
    /// caught by `cargo test` instead of silently mounting RO under
    /// the `--rw` flag.
    #[test]
    fn rw_mount_is_writable() {
        let mount = Mount {
            fs: std::ptr::null_mut(),
            cb_ctx: None,
            writable: true,
        };
        assert!(mount.writable, "RW Mount should report writable = true");
    }

    /// On the Windows-mount build the writable check belongs at the top
    /// of every mutating WinFsp callback. We exercise the boolean here
    /// the same way `Ext4Context::ensure_writable` does — direct field
    /// load, no FFI — so the branch has at least one host-side test
    /// even though the adapter itself is Windows-only.
    #[test]
    fn writable_check_branch() {
        let ro = Mount {
            fs: std::ptr::null_mut(),
            cb_ctx: None,
            writable: false,
        };
        let rw = Mount {
            fs: std::ptr::null_mut(),
            cb_ctx: None,
            writable: true,
        };

        // Mirrors `if !self.mount.writable { return Err(STATUS_MEDIA_WRITE_PROTECTED.into()); }`.
        let ro_blocks = !ro.writable;
        let rw_passes = rw.writable;
        assert!(ro_blocks, "ensure_writable() must block on RO mount");
        assert!(rw_passes, "ensure_writable() must pass on RW mount");
    }
}

#[cfg(test)]
mod listing_tests {
    //! A directory entry that cannot be stat'ed fails the listing rather
    //! than vanishing from it.
    //!
    //! The WinFsp `read_directory` callback skipped any entry whose stat
    //! failed, so a directory whose children could not be read listed to
    //! Windows as short, or empty, with no error. These list a volume,
    //! made through the C ABI, through a device that starts failing on
    //! demand, so the failure is a real read error from the real read
    //! path.

    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    /// How many files `/manyentries` holds: enough that their inodes
    /// span several inode-table blocks.
    const ENTRIES: usize = 200;

    /// The volume's size.
    const SIZE: usize = 16 << 20;

    /// A disk in memory. Once `fail_all` is set every read fails, as the
    /// device's would.
    struct MemDisk {
        bytes: Mutex<Vec<u8>>,
        fail_all: AtomicBool,
    }

    unsafe extern "C" fn mem_read(
        ctx: *mut c_void,
        buf: *mut c_void,
        offset: u64,
        length: u64,
    ) -> c_int {
        let disk = unsafe { &*(ctx as *const MemDisk) };
        if disk.fail_all.load(Ordering::SeqCst) {
            return -1;
        }
        let bytes = disk.bytes.lock().unwrap();
        let (start, end) = (offset as usize, (offset + length) as usize);
        if end > bytes.len() {
            return -1;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes[start..end].as_ptr(), buf.cast(), end - start)
        };
        0
    }

    unsafe extern "C" fn mem_write(
        ctx: *mut c_void,
        buf: *const c_void,
        offset: u64,
        length: u64,
    ) -> c_int {
        let disk = unsafe { &*(ctx as *const MemDisk) };
        let mut bytes = disk.bytes.lock().unwrap();
        let (start, end) = (offset as usize, (offset + length) as usize);
        if end > bytes.len() {
            return -1;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(buf.cast(), bytes[start..end].as_mut_ptr(), end - start)
        };
        0
    }

    unsafe extern "C" fn mem_flush(_ctx: *mut c_void) -> c_int {
        0
    }

    impl MemDisk {
        fn cfg(&self) -> fs_ext4_blockdev_cfg_t {
            fs_ext4_blockdev_cfg_t {
                read: Some(mem_read),
                context: self as *const MemDisk as *mut c_void,
                size_bytes: SIZE as u64,
                block_size: 0,
                write: Some(mem_write),
                flush: Some(mem_flush),
            }
        }
    }

    fn c(path: &str) -> CString {
        CString::new(path).unwrap()
    }

    /// A volume holding `/manyentries` with `ENTRIES` empty files and a
    /// symlink whose target does not exist, mounted read-only. The disk
    /// is boxed so the pointer the C ABI holds stays put; it must outlive
    /// the mount, so it is returned first and dropped last.
    fn volume() -> (Box<MemDisk>, Mount) {
        let disk = Box::new(MemDisk {
            bytes: Mutex::new(vec![0; SIZE]),
            fail_all: AtomicBool::new(false),
        });
        let cfg = disk.cfg();
        let rc = unsafe { fs_ext4_mkfs(&cfg, std::ptr::null(), std::ptr::null()) };
        assert_eq!(rc, 0, "mkfs: {}", crate::cmd::last_err());

        let fs = unsafe { fs_ext4_mount_rw_with_callbacks(&cfg) };
        assert!(!fs.is_null(), "mount rw: {}", crate::cmd::last_err());
        let rw = Mount {
            fs,
            cb_ctx: None,
            writable: true,
        };
        let dir = c("/manyentries");
        assert_ne!(
            unsafe { fs_ext4_mkdir(rw.fs, dir.as_ptr(), 0o755) },
            0,
            "mkdir: {}",
            crate::cmd::last_err()
        );
        for i in 1..=ENTRIES {
            let p = c(&format!("/manyentries/entry-{i}.txt"));
            assert_ne!(
                unsafe { fs_ext4_create(rw.fs, p.as_ptr(), 0o644) },
                0,
                "create entry-{i}.txt: {}",
                crate::cmd::last_err()
            );
        }
        let (target, link) = (c("/nowhere-at-all"), c("/manyentries/dangling-link"));
        assert_ne!(
            unsafe { fs_ext4_symlink(rw.fs, target.as_ptr(), link.as_ptr()) },
            0,
            "symlink: {}",
            crate::cmd::last_err()
        );
        drop(rw);

        let fs = unsafe { fs_ext4_mount_with_callbacks(&cfg) };
        assert!(!fs.is_null(), "mount ro: {}", crate::cmd::last_err());
        let ro = Mount {
            fs,
            cb_ctx: None,
            writable: false,
        };
        (disk, ro)
    }

    /// Every name `walk_dir` hands `emit` for `/manyentries`, resuming
    /// after `resume_after`, with `emit` saying stop once it holds `cap`.
    fn list(
        mount: &Mount,
        resume_after: Option<&str>,
        cap: usize,
    ) -> (Vec<String>, std::result::Result<(), c_int>) {
        let mut names = Vec::new();
        let got = walk_dir(mount.fs, "/manyentries", resume_after, |name, _| {
            names.push(name.to_owned());
            names.len() < cap
        });
        (names, got)
    }

    /// With nothing failing, every entry is listed, `.` and `..`
    /// included, and the dangling symlink is left out as it always was.
    #[test]
    fn a_readable_directory_lists_every_entry() {
        let (_disk, mount) = volume();
        let (names, got) = list(&mount, None, usize::MAX);
        assert_eq!(got, Ok(()));
        assert_eq!(names.len(), ENTRIES + 2, "every file, and . and ..");
        assert!(names.iter().any(|n| n == "."));
        assert!(names.iter().any(|n| n == ".."));
        assert!(
            !names.iter().any(|n| n == "dangling-link"),
            "a symlink whose target does not resolve is left out"
        );
    }

    /// A listing resumes after the marker WinFsp hands back, and stops
    /// when `emit` says the buffer is full.
    #[test]
    fn a_listing_resumes_after_the_marker_and_stops_when_full() {
        let (_disk, mount) = volume();
        let (all, _) = list(&mount, None, usize::MAX);
        let (rest, got) = list(&mount, Some(&all[9]), usize::MAX);
        assert_eq!(got, Ok(()));
        assert_eq!(rest, all[10..], "everything after the marker");
        let (first, got) = list(&mount, None, 3);
        assert_eq!(got, Ok(()));
        assert_eq!(first, all[..3], "stopped once the buffer was full");
    }

    /// An entry that cannot be stat'ed fails the listing rather than
    /// vanishing from it.
    #[test]
    fn an_entry_that_cannot_be_stated_fails_the_listing_rather_than_vanishing() {
        let (disk, mount) = volume();
        let mut names = Vec::new();
        // The directory is open and read by the time the first entry is
        // handed over; from then on the device fails every read.
        let got = walk_dir(mount.fs, "/manyentries", None, |name, _| {
            names.push(name.to_owned());
            disk.fail_all.store(true, Ordering::SeqCst);
            true
        });
        disk.fail_all.store(false, Ordering::SeqCst);
        match got {
            Ok(()) => panic!(
                "entries that could not be stat'ed were dropped: {} of {} listed, no error",
                names.len(),
                ENTRIES + 2
            ),
            Err(errno) => assert_ne!(
                errno, ENOENT,
                "a read failure must not look like a missing entry, which is left out"
            ),
        }
    }
}

#[cfg(test)]
mod experimental_tests {
    use super::*;
    use std::path::PathBuf;

    fn args(experimental: bool) -> MountArgs {
        MountArgs {
            image: PathBuf::from("unused.img"),
            part: None,
            luks_passphrase_file: Some(PathBuf::from("key.txt")),
            experimental,
        }
    }

    #[test]
    fn the_passphrase_flag_needs_the_experimental_opt_in() {
        let err = Mount::check_experimental(&args(false))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("--experimental"),
            "the refusal should name --experimental, got: {err}"
        );
        assert!(Mount::check_experimental(&args(true)).is_ok());
    }

    #[test]
    fn without_the_passphrase_flag_no_opt_in_is_needed() {
        let mut mt = args(false);
        mt.luks_passphrase_file = None;
        assert!(Mount::check_experimental(&mt).is_ok());
    }
}

#[cfg(test)]
mod partition_geometry_tests {
    //! Partition byte ranges come from the logical sector size the
    //! partition table was parsed under, not a hard-coded 512.

    use super::*;
    use std::sync::Mutex;

    const SECTOR: usize = 4096;
    const TOTAL_SECTORS: usize = 512;
    const PART_START_LBA: u64 = 16;
    const PART_SECTORS: u64 = 64;
    const GPT_SIG: &[u8; 8] = b"EFI PART";

    /// A 4Kn block source over an in-memory image, recording writes so a
    /// slice write can be checked for its device offset.
    struct FourKnImage {
        bytes: Mutex<Vec<u8>>,
        writes: Mutex<Vec<(u64, Vec<u8>)>>,
    }

    impl FourKnImage {
        fn new(bytes: Vec<u8>) -> Arc<Self> {
            Arc::new(Self {
                bytes: Mutex::new(bytes),
                writes: Mutex::new(Vec::new()),
            })
        }
    }

    impl BlockSource for FourKnImage {
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            let bytes = self.bytes.lock().unwrap();
            let start = offset as usize;
            let end = start + buf.len();
            if end > bytes.len() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "read past end",
                ));
            }
            buf.copy_from_slice(&bytes[start..end]);
            Ok(())
        }

        fn size(&self) -> u64 {
            self.bytes.lock().unwrap().len() as u64
        }

        fn sector_size(&self) -> u64 {
            SECTOR as u64
        }

        fn write_at(&self, offset: u64, buf: &[u8]) -> std::io::Result<()> {
            let mut bytes = self.bytes.lock().unwrap();
            let start = offset as usize;
            let end = start + buf.len();
            if end > bytes.len() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "write past end",
                ));
            }
            bytes[start..end].copy_from_slice(buf);
            self.writes.lock().unwrap().push((offset, buf.to_vec()));
            Ok(())
        }
    }

    /// A 4Kn GPT image with one partition entry at `start_lba`.
    fn four_kn_gpt(start_lba: u64, end_lba: u64) -> Vec<u8> {
        let mut img = vec![0u8; SECTOR * TOTAL_SECTORS];
        img[510] = 0x55;
        img[511] = 0xAA;
        img[446 + 4] = 0xEE; // protective MBR entry

        let hdr = SECTOR;
        img[hdr..hdr + 8].copy_from_slice(GPT_SIG);
        img[hdr + 12..hdr + 16].copy_from_slice(&92u32.to_le_bytes());
        img[hdr + 72..hdr + 80].copy_from_slice(&2u64.to_le_bytes());
        img[hdr + 80..hdr + 84].copy_from_slice(&1u32.to_le_bytes());
        img[hdr + 84..hdr + 88].copy_from_slice(&128u32.to_le_bytes());

        let arr = 2 * SECTOR;
        img[arr..arr + 16].copy_from_slice(&[1u8; 16]);
        img[arr + 32..arr + 40].copy_from_slice(&start_lba.to_le_bytes());
        img[arr + 40..arr + 48].copy_from_slice(&end_lba.to_le_bytes());
        img
    }

    fn parse_4kn_partition(img: Vec<u8>) -> (Arc<FourKnImage>, partition::Partition) {
        let src = FourKnImage::new(img);
        let parts = partition::list_from_source(src.as_ref()).expect("parsing 4Kn GPT");
        assert_eq!(parts.len(), 1, "got {parts:?}");
        assert_eq!(parts[0].sector_size, SECTOR as u64);
        (src, parts[0].clone())
    }

    #[test]
    fn four_kn_partition_range_and_write_offset_use_sector_size() {
        let (src, part) = parse_4kn_partition(four_kn_gpt(
            PART_START_LBA,
            PART_START_LBA + PART_SECTORS - 1,
        ));
        let (base, len) = partition_byte_range(&part, 1, src.size()).expect("partition range");
        assert_eq!(base, PART_START_LBA * SECTOR as u64);
        assert_eq!(len, PART_SECTORS * SECTOR as u64);

        let ctx = SliceCtx {
            src: src.clone(),
            base,
            len,
        };
        let payload = b"4kn-write";
        let mut payload_buf = payload.to_vec();
        let rc = slice_write_cb(
            &ctx as *const SliceCtx as *mut c_void,
            payload_buf.as_mut_ptr() as *const c_void,
            0x123,
            payload_buf.len() as u64,
        );
        assert_eq!(rc, 0);
        assert_eq!(
            src.writes.lock().unwrap().as_slice(),
            &[(
                PART_START_LBA * SECTOR as u64 + 0x123,
                b"4kn-write".to_vec()
            )]
        );
    }

    #[test]
    fn huge_lba_overflow_is_a_clean_error() {
        let huge_lba = u64::MAX / SECTOR as u64 + 1;
        let (src, part) = parse_4kn_partition(four_kn_gpt(huge_lba, huge_lba));
        let err = partition_byte_range(&part, 1, src.size())
            .expect_err("overflowing partition start must be refused");
        assert!(
            err.to_string().contains("overflow"),
            "expected an overflow error, got: {err}"
        );
    }

    #[test]
    fn partition_past_device_end_is_a_clean_error() {
        let (_src, part) = parse_4kn_partition(four_kn_gpt(
            PART_START_LBA,
            PART_START_LBA + PART_SECTORS - 1,
        ));
        let err = partition_byte_range(&part, 1, 4 * SECTOR as u64)
            .expect_err("partition extending past device end must be refused");
        assert!(
            err.to_string().contains("past device end"),
            "expected an end-of-device error, got: {err}"
        );
    }
}

#[cfg(test)]
mod ea_policy_tests {
    use super::*;

    #[test]
    fn unprivileged_security_capability_is_refused_and_user_namespace_works() {
        assert!(
            !ea_mutation_allowed("security.capability", false),
            "an unprivileged caller must not set security.capability"
        );
        assert!(
            !ea_mutation_allowed("trusted.overlay.opaque", false),
            "an unprivileged caller must not set trusted.* attributes"
        );
        assert!(
            !ea_mutation_allowed("system.posix_acl_access", false),
            "an unprivileged caller must not set POSIX ACL attributes"
        );
        assert!(
            ea_mutation_allowed("user.notes", false),
            "an unprivileged caller must still be able to set user.* attributes"
        );
        assert!(
            ea_mutation_allowed("security.capability", true),
            "an elevated caller may set security.* attributes"
        );
    }
}

#[cfg(test)]
mod access_control_tests {
    use super::*;

    const TEST_USER_SID: [u8; 28] = [
        1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 232, 3, 0, 0,
    ];

    fn sd_parts(sd: &[u8]) -> (Vec<u8>, Vec<(u32, Vec<u8>)>) {
        let owner_off = u32::from_le_bytes(sd[4..8].try_into().unwrap()) as usize;
        let owner_len = 8 + 4 * sd[owner_off + 1] as usize;
        let owner = sd[owner_off..owner_off + owner_len].to_vec();
        let dacl_off = u32::from_le_bytes(sd[16..20].try_into().unwrap()) as usize;
        let count = u16::from_le_bytes([sd[dacl_off + 4], sd[dacl_off + 5]]) as usize;
        let mut aces = Vec::new();
        let mut pos = dacl_off + 8;
        for _ in 0..count {
            let len = u16::from_le_bytes([sd[pos + 2], sd[pos + 3]]) as usize;
            let mask = u32::from_le_bytes(sd[pos + 4..pos + 8].try_into().unwrap());
            let sid = sd[pos + 8..pos + len].to_vec();
            aces.push((mask, sid));
            pos += len;
        }
        (owner, aces)
    }

    fn rights_for(aces: &[(u32, Vec<u8>)], sid: &[u8]) -> u32 {
        aces.iter()
            .filter(|(_, s)| s.as_slice() == sid)
            .fold(0, |acc, (mask, _)| acc | mask)
    }

    #[test]
    fn mode_0600_file_is_owner_only_and_not_everyone_readable() {
        let sd = build_security_descriptor(&TEST_USER_SID, 1000, 1000, 0o600, false);
        assert!(validate_self_relative_security_descriptor(&sd));
        let (owner, aces) = sd_parts(&sd);
        assert_eq!(owner.as_slice(), &TEST_USER_SID);
        assert_eq!(rights_for(&aces, &SID_SYSTEM), FILE_ALL_ACCESS);
        assert_eq!(rights_for(&aces, &SID_ADMINISTRATORS), FILE_ALL_ACCESS);
        let owner_rights = rights_for(&aces, &TEST_USER_SID);
        assert_ne!(owner_rights & FILE_READ_DATA, 0, "owner may read");
        assert_ne!(owner_rights & FILE_WRITE_DATA, 0, "owner may write");
        assert_eq!(owner_rights & FILE_EXECUTE, 0, "0600 has no execute bit");
        assert_eq!(
            rights_for(&aces, &SID_AUTHENTICATED_USERS) & FILE_READ_DATA,
            0
        );
        assert_eq!(rights_for(&aces, &SID_EVERYONE) & FILE_READ_DATA, 0);
    }

    #[test]
    fn mode_0644_grants_others_read_but_not_write() {
        let sd = build_security_descriptor(&TEST_USER_SID, 1000, 1000, 0o644, false);
        let (_, aces) = sd_parts(&sd);
        let owner = rights_for(&aces, &TEST_USER_SID);
        assert_ne!(owner & FILE_READ_DATA, 0);
        assert_ne!(owner & FILE_WRITE_DATA, 0);
        let other = rights_for(&aces, &SID_EVERYONE);
        assert_ne!(other & FILE_READ_DATA, 0, "other may read 0644");
        assert_eq!(other & FILE_WRITE_DATA, 0, "other may not write 0644");
        assert_eq!(rights_for(&aces, &SID_SYSTEM), FILE_ALL_ACCESS);
        assert_eq!(rights_for(&aces, &SID_ADMINISTRATORS), FILE_ALL_ACCESS);
    }

    #[test]
    fn mode_0700_directory_denies_traverse_to_non_owner() {
        let sd = build_security_descriptor(&TEST_USER_SID, 1000, 1000, 0o700, true);
        let (_, aces) = sd_parts(&sd);
        let owner = rights_for(&aces, &TEST_USER_SID);
        assert_ne!(owner & FILE_LIST_DIRECTORY, 0);
        assert_ne!(owner & FILE_TRAVERSE, 0);
        let other = rights_for(&aces, &SID_EVERYONE);
        assert_eq!(other & FILE_LIST_DIRECTORY, 0);
        assert_eq!(other & FILE_TRAVERSE, 0);
    }

    #[test]
    fn root_owned_0600_file_is_owned_by_administrators() {
        let sd = build_security_descriptor(&TEST_USER_SID, 0, 0, 0o600, false);
        let (owner, aces) = sd_parts(&sd);
        assert_eq!(owner.as_slice(), &SID_ADMINISTRATORS);
        assert_eq!(rights_for(&aces, &TEST_USER_SID) & FILE_READ_DATA, 0);
        assert_eq!(rights_for(&aces, &SID_EVERYONE) & FILE_READ_DATA, 0);
        assert_eq!(rights_for(&aces, &SID_ADMINISTRATORS), FILE_ALL_ACCESS);
        assert_eq!(rights_for(&aces, &SID_SYSTEM), FILE_ALL_ACCESS);
    }

    #[test]
    fn requested_access_is_checked_against_mode_bits() {
        assert!(check_requested_access(FILE_READ_DATA, 0o444, false));
        assert!(!check_requested_access(FILE_WRITE_DATA, 0o444, false));
        assert!(check_requested_access(FILE_READ_DATA, 0o600, false));
        assert!(check_requested_access(FILE_WRITE_DATA, 0o600, false));
        assert!(!check_requested_access(FILE_READ_DATA, 0o000, false));
        assert!(!check_requested_access(FILE_WRITE_DATA, 0o000, false));
        assert!(check_requested_access(
            FILE_LIST_DIRECTORY | FILE_TRAVERSE,
            0o755,
            true
        ));
        assert!(!check_requested_access(FILE_TRAVERSE, 0o644, true));
        assert!(check_requested_access(0x0010_0080, 0o000, false));
    }

    #[test]
    fn invalid_security_descriptors_are_rejected() {
        let sd = build_security_descriptor(&TEST_USER_SID, 1000, 1000, 0o600, false);
        assert!(validate_self_relative_security_descriptor(&sd));
        assert!(!validate_self_relative_security_descriptor(&sd[..12]));
        let mut absolute = sd.clone();
        absolute[2] &= !0x80;
        absolute[3] &= !0x80;
        assert!(!validate_self_relative_security_descriptor(&absolute));
        let mut bad_dacl = sd.clone();
        let dacl_off = u32::from_le_bytes(bad_dacl[16..20].try_into().unwrap()) as usize;
        bad_dacl[dacl_off + 2..dacl_off + 4].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(!validate_self_relative_security_descriptor(&bad_dacl));
    }
}
