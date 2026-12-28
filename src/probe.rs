//! ext4-specific superblock detection.
//!
//! Generic device probing (drive-letter selection, GUID_DEVINTERFACE_DISK,
//! device-interface name parsing, raw-block reading at any offset) lives
//! in [`winfsp_fs_skeleton`]'s `probe_at_offset`. This module exists only
//! to provide the byte-slice predicate that the skeleton calls back into
//! via the [`crate::Ext4Backend`] `FsBackend::detect` impl.

/// Byte offset of the ext4 superblock magic (`s_magic`) from the start
/// of the device. 1024 (superblock start) + 0x38 (s_magic offset).
const EXT4_MAGIC_OFFSET: usize = 1024 + 0x38;

/// ext4 superblock magic, little-endian (`0xEF53`).
const EXT4_MAGIC: [u8; 2] = [0x53, 0xEF];

/// Return true iff `bytes` carries an ext4 superblock magic at the
/// canonical offset. Pure byte-slice predicate so unit tests don't
/// need a device. This is the function we hand to
/// `FsBackend::detect` from [`crate::main`]'s `Ext4Backend` impl.
pub fn is_ext4(bytes: &[u8]) -> bool {
    if bytes.len() < EXT4_MAGIC_OFFSET + 2 {
        return false;
    }
    bytes[EXT4_MAGIC_OFFSET..EXT4_MAGIC_OFFSET + 2] == EXT4_MAGIC
}

/// LUKS header magic at offset 0, followed by the big-endian version.
const LUKS_MAGIC: [u8; 6] = *b"LUKS\xba\xbe";
const LUKS2_VERSION: [u8; 2] = [0x00, 0x02];

/// Return true iff `bytes` starts with a LUKS2 header (magic `LUKS\xba\xbe`
/// and version 2). LUKS1 is deliberately not reported: it is unsupported and
/// the service should not try to mount it.
pub fn is_luks2(bytes: &[u8]) -> bool {
    bytes.len() >= LUKS_MAGIC.len() + LUKS2_VERSION.len()
        && bytes[..LUKS_MAGIC.len()] == LUKS_MAGIC
        && bytes[LUKS_MAGIC.len()..LUKS_MAGIC.len() + LUKS2_VERSION.len()] == LUKS2_VERSION
}

/// Volumes the auto-mount watcher should hand to `ext4 mount`: a plain ext4
/// filesystem or a LUKS2 container (which the CLI can unlock only when its
/// launcher command line carries `--experimental` and a passphrase file).
pub fn is_supported_volume(bytes: &[u8]) -> bool {
    is_ext4(bytes) || is_luks2(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Buffer length the tests use to construct a synthetic superblock.
    /// Must be at least `EXT4_MAGIC_OFFSET + 2`; 1100 leaves headroom
    /// in case future tests want to set additional superblock fields.
    const TEST_BUF_LEN: usize = 1100;

    #[test]
    fn is_ext4_matches_magic_at_offset() {
        let mut buf = vec![0u8; TEST_BUF_LEN];
        buf[EXT4_MAGIC_OFFSET] = 0x53;
        buf[EXT4_MAGIC_OFFSET + 1] = 0xEF;
        assert!(is_ext4(&buf));
    }

    #[test]
    fn is_ext4_rejects_wrong_magic() {
        let mut buf = vec![0u8; TEST_BUF_LEN];
        buf[EXT4_MAGIC_OFFSET] = 0x42;
        buf[EXT4_MAGIC_OFFSET + 1] = 0x42;
        assert!(!is_ext4(&buf));
    }

    #[test]
    fn is_ext4_rejects_short_buffer() {
        let buf = vec![0x53u8; 16];
        assert!(!is_ext4(&buf));
    }
}
