//! LUKS2 plumbing between the block sources this driver reads through and
//! the decryption in `disk_partitions::luks`.
//!
//! The driver selects a region to read — the whole image, or one partition
//! slice of it — then asks [`unlock_if_luks`] whether that region is LUKS.
//! A LUKS2 volume is unlocked with the passphrase and handed back as the
//! same kind of source the ext4 mount already reads, so nothing above this
//! module knows the bytes were encrypted.
//!
//! The volume is never written to: [`SliceReader`] borrows the source
//! read-only, and [`luks::UnlockedVolume`] serves decrypted bytes from it.

use std::io::{IsTerminal, Read};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use disk_partitions::luks::{self, LuksError, LuksProbe};
use disk_partitions::BlockRead;
use winfsp_fs_skeleton::device::BlockSource;
use zeroize::Zeroizing;

use crate::MountArgs;

/// A LUKS2 volume, decrypted on demand, as a block source for the ext4
/// mount.
///
/// `read_at` can only fail with an I/O error, so the block device's error
/// becomes one, carrying its message.
pub struct DecryptedSource {
    volume: luks::UnlockedVolume<SliceReader>,
}

impl DecryptedSource {
    /// The header the volume was unlocked from — its UUID and label, the
    /// only metadata available before the ext4 superblock is read.
    #[cfg_attr(not(all(windows, feature = "mount")), allow(dead_code))]
    pub fn header(&self) -> &luks::LuksHeaderInfo {
        self.volume.header()
    }
}

impl BlockSource for DecryptedSource {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.volume
            .read_at(offset, buf)
            .map_err(std::io::Error::other)
    }

    fn size(&self) -> u64 {
        self.volume.size_bytes()
    }
}

/// A window `[base, base + len)` of a [`BlockSource`], as a rust-fs-core
/// [`BlockRead`].
///
/// The LUKS reader wants the volume's own byte offsets, so the region the
/// user selected is presented to it as a device of its own.
pub struct SliceReader {
    src: Arc<dyn BlockSource>,
    base: u64,
    len: u64,
}

impl SliceReader {
    pub fn new(src: Arc<dyn BlockSource>, base: u64, len: u64) -> Self {
        Self { src, base, len }
    }
}

impl BlockRead for SliceReader {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> fs_core::Result<()> {
        let short = fs_core::Error::ShortRead {
            offset,
            want: buf.len(),
            got: 0,
        };
        match offset.checked_add(buf.len() as u64) {
            Some(end) if end <= self.len => {}
            _ => return Err(short),
        }
        self.src
            .read_at(self.base + offset, buf)
            .map_err(|e| e.into())
    }

    fn size_bytes(&self) -> u64 {
        self.len
    }
}

/// The passphrase to try, from `--luks-passphrase-file` or, failing that,
/// a terminal prompt.
///
/// A file's bytes are the passphrase verbatim: no trailing newline is
/// stripped, and an empty file is an empty passphrase. That is what makes
/// `printf '%s' secret > key.txt` and `echo secret > key.txt` different
/// passphrases, which is how cryptsetup treats its key files too.
///
/// With no file and no terminal, this fails rather than reading a script
/// or a service's empty stdin as the passphrase.
pub fn read_passphrase(mt: &MountArgs) -> Result<Zeroizing<Vec<u8>>> {
    read_passphrase_elsewhere(mt, std::io::stdin().is_terminal())
}

/// Largest passphrase file accepted from `--luks-passphrase-file`. A
/// passphrase is tiny compared with a disk image; bounding the read keeps
/// an accidental path to a huge file from allocating without limit.
const MAX_PASSPHRASE_FILE_SIZE: u64 = 1024 * 1024;

/// Read a passphrase file only when it is a regular file of bounded size.
/// Check the metadata before opening so a FIFO does not block the process,
/// then re-check the opened handle and cap the read to defend against a
/// path that changes between the stat and the open.
fn read_passphrase_file(path: &std::path::Path) -> Result<Zeroizing<Vec<u8>>> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("reading the LUKS2 passphrase file {path:?}"))?;
    if !meta.is_file() {
        bail!("the LUKS2 passphrase file {path:?} is not a regular file");
    }
    if meta.len() > MAX_PASSPHRASE_FILE_SIZE {
        bail!(
            "the LUKS2 passphrase file {path:?} is larger than \
             {MAX_PASSPHRASE_FILE_SIZE} bytes"
        );
    }
    let file = std::fs::File::open(path)
        .with_context(|| format!("reading the LUKS2 passphrase file {path:?}"))?;
    let opened = file
        .metadata()
        .with_context(|| format!("reading the LUKS2 passphrase file {path:?}"))?;
    if !opened.is_file() {
        bail!("the LUKS2 passphrase file {path:?} is not a regular file");
    }
    if opened.len() > MAX_PASSPHRASE_FILE_SIZE {
        bail!(
            "the LUKS2 passphrase file {path:?} is larger than \
             {MAX_PASSPHRASE_FILE_SIZE} bytes"
        );
    }
    let mut bytes = Vec::new();
    file.take(MAX_PASSPHRASE_FILE_SIZE + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading the LUKS2 passphrase file {path:?}"))?;
    if bytes.len() as u64 > MAX_PASSPHRASE_FILE_SIZE {
        bail!(
            "the LUKS2 passphrase file {path:?} is larger than \
             {MAX_PASSPHRASE_FILE_SIZE} bytes"
        );
    }
    Ok(Zeroizing::new(bytes))
}

/// The body of [`read_passphrase`], with "is there a terminal" passed in so
/// a test can state the case instead of inheriting whatever stdin `cargo
/// test` was given.
fn read_passphrase_elsewhere(
    mt: &MountArgs,
    stdin_is_terminal: bool,
) -> Result<Zeroizing<Vec<u8>>> {
    if let Some(path) = &mt.luks_passphrase_file {
        return read_passphrase_file(path);
    }
    if stdin_is_terminal {
        let pass = rpassword::prompt_password("LUKS2 passphrase: ")
            .context("reading the LUKS2 passphrase")?;
        return Ok(Zeroizing::new(pass.into_bytes()));
    }
    bail!(
        "this LUKS2 volume needs a passphrase, and stdin is not a terminal: \
         pass --luks-passphrase-file <FILE>"
    );
}

/// What `probe` found at the selected region, if it is LUKS at all.
///
/// A damaged header is an error rather than "not LUKS": the volume says it
/// is encrypted and cannot be read, which is not a plain ext4 image.
pub fn luks_kind(src: Arc<dyn BlockSource>, base: u64, len: u64) -> Result<Option<LuksProbe>> {
    let reader = SliceReader::new(src, base, len);
    match luks::probe(&reader) {
        Ok(found) => Ok(found),
        Err(LuksError::DamagedHeader(detail)) => {
            bail!("damaged LUKS2 header: {detail}")
        }
        Err(e) => Err(e).context("probing for a LUKS header"),
    }
}

/// Unlock a LUKS2 region that [`luks_kind`] already recognised, and
/// return it decrypted.
pub fn unlock_region(
    src: Arc<dyn BlockSource>,
    base: u64,
    len: u64,
    mt: &MountArgs,
) -> Result<Arc<dyn BlockSource>> {
    let passphrase = read_passphrase(mt)?;
    let reader = SliceReader::new(src, base, len);
    let volume = match luks::unlock(reader, passphrase.as_slice()) {
        Ok(v) => v,
        Err(LuksError::WrongPassphrase) => bail!(
            "wrong passphrase: no keyslot on this LUKS2 volume opens with \
             the passphrase given"
        ),
        Err(LuksError::Unsupported(detail)) => bail!("unsupported: {detail}"),
        Err(LuksError::DamagedHeader(detail)) => bail!("damaged LUKS2 header: {detail}"),
        Err(LuksError::Block(e)) => return Err(e).context("reading the LUKS2 volume"),
    };
    Ok(Arc::new(DecryptedSource { volume }))
}

/// Probe the selected region and, when it is a LUKS volume, return the
/// decrypted source to mount instead.
///
/// `None` means "not LUKS, use the source as it is". LUKS1 is refused by
/// name; it is recognised, not read. Everything about the unlock is
/// read-only.
pub fn unlock_if_luks(
    src: Arc<dyn BlockSource>,
    base: u64,
    len: u64,
    mt: &MountArgs,
) -> Result<Option<Arc<dyn BlockSource>>> {
    match luks_kind(Arc::clone(&src), base, len)? {
        None => Ok(None),
        Some(LuksProbe::Luks1 { uuid }) => bail!(
            "LUKS1 volume {uuid} is not supported: only LUKS2 volumes are \
             unlocked, and always read-only"
        ),
        Some(LuksProbe::Luks2(_)) => Ok(Some(unlock_region(src, base, len, mt)?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn args_with_file(path: Option<PathBuf>) -> MountArgs {
        MountArgs {
            image: PathBuf::from("unused.img"),
            part: None,
            luks_passphrase_file: path,
            experimental: true,
        }
    }

    /// A scratch directory that is removed when the test ends, so the
    /// passphrase files do not outlive the assertions.
    struct Scratch(PathBuf);

    impl Scratch {
        fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let p = self.0.join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!(
            "ext4-win-driver-luks-io-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    #[test]
    fn passphrase_file_bytes_are_verbatim() {
        let s = scratch("verbatim");
        let p = s.file("key.txt", b"correct horse battery staple");
        let got = read_passphrase(&args_with_file(Some(p))).unwrap();
        assert_eq!(got.as_slice(), b"correct horse battery staple");
    }

    #[test]
    fn a_trailing_newline_is_part_of_the_passphrase() {
        let s = scratch("newline");
        let p = s.file("key.txt", b"correct horse battery staple\n");
        let got = read_passphrase(&args_with_file(Some(p))).unwrap();
        assert_eq!(got.as_slice(), b"correct horse battery staple\n");
    }

    #[test]
    fn an_empty_file_is_an_empty_passphrase() {
        let s = scratch("empty");
        let p = s.file("key.txt", b"");
        let got = read_passphrase(&args_with_file(Some(p))).unwrap();
        assert!(got.is_empty(), "empty file should give empty passphrase");
    }

    #[test]
    fn no_file_and_no_terminal_names_the_flag() {
        // Stated, not inherited: `cargo test` from a terminal would
        // otherwise have a terminal on stdin and this would block on a
        // prompt instead of testing the refusal.
        let err = read_passphrase_elsewhere(&args_with_file(None), false).unwrap_err();
        let text = format!("{err:#}");
        assert!(
            text.contains("--luks-passphrase-file"),
            "error should name the flag, got: {text}"
        );
    }

    #[test]
    fn a_missing_passphrase_file_is_an_error() {
        let s = scratch("missing");
        let p = s.0.join("not-there.txt");
        let err = read_passphrase(&args_with_file(Some(p))).unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("passphrase file"), "got: {text}");
    }

    #[test]
    fn a_non_regular_passphrase_file_is_refused() {
        let s = scratch("directory");
        let dir = s.0.join("a-directory");
        std::fs::create_dir_all(&dir).unwrap();
        let err = read_passphrase(&args_with_file(Some(dir))).unwrap_err();
        let text = format!("{err:#}");
        assert!(
            text.contains("regular file"),
            "a non-regular passphrase file should be refused by name, got: {text}"
        );
    }

    #[test]
    fn an_oversized_passphrase_file_is_refused() {
        let s = scratch("oversized");
        let p = s.0.join("huge.txt");
        let bytes = vec![b'a'; 1024 * 1024 + 1];
        std::fs::write(&p, &bytes).unwrap();
        let err = read_passphrase(&args_with_file(Some(p))).unwrap_err();
        let text = format!("{err:#}");
        assert!(
            text.contains("larger") || text.contains("too large"),
            "an oversized passphrase file should be refused by name, got: {text}"
        );
    }
}
