//! A LUKS2 volume, read through the CLI.
//!
//! `fixtures/luks2/luks2-basic.img` is a cryptsetup-made LUKS2 volume
//! (argon2id, aes-xts-plain64, 512-bit key) holding an ext4 filesystem the
//! kernel wrote; `MANIFEST.json` beside it has the commands and the
//! expected contents. These are the same assertions the Windows matrix
//! makes through a WinFsp mount, so a regression shows up on a dev host
//! before it reaches a VM.
//!
//! Every assertion needs the fixtures, and a missing fixture fails the
//! test naming it — there is no skip path.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest, Sha256};

/// The LUKS2 image's sha256 as built (MANIFEST.json, `image.sha256`).
const IMAGE_SHA256: &str = "6ac0b5ff5c9c3534de4de705b7c3d16ba3c3f18467198427a89f8d1d98751954";
/// `/big.bin` is 100000 bytes of `i % 256` (MANIFEST.json, `files`).
const BIG_BIN_SHA256: &str = "db8f1d69251d95e2c88268d3c540533cc5182e0e33065a6f3f322f606a574489";

fn fixture(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/luks2")
        .join(name);
    assert!(
        path.exists(),
        "missing fixture {path:?}: run `chore fixtures` or check out fixtures/luks2/ \
         (see fixtures/luks2/MANIFEST.json)"
    );
    path
}

fn ext4(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ext4"))
        .args(args)
        .output()
        .expect("spawning the ext4 binary")
}

fn image_and_passphrase() -> (PathBuf, PathBuf) {
    (fixture("luks2-basic.img"), fixture("passphrase.txt"))
}

/// `cat <image> <path> --experimental --luks-passphrase-file <file>`, with
/// the two paths appended after the arguments the caller gave.
fn cat(image: &Path, file: &str, passphrase: &Path) -> Output {
    ext4(&[
        "cat".as_ref(),
        image.as_os_str(),
        file.as_ref(),
        "--experimental".as_ref(),
        "--luks-passphrase-file".as_ref(),
        passphrase.as_os_str(),
    ])
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn cat_reads_a_file_through_the_volume() {
    let (image, passphrase) = image_and_passphrase();
    let out = cat(&image, "/hello.txt", &passphrase);
    assert!(
        out.status.success(),
        "cat failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"hello from a luks2 volume\n");
}

#[test]
fn cat_reads_a_multi_block_file_intact() {
    let (image, passphrase) = image_and_passphrase();
    let out = cat(&image, "/big.bin", &passphrase);
    assert!(
        out.status.success(),
        "cat failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout.len(), 100_000);
    assert_eq!(sha256_hex(&out.stdout), BIG_BIN_SHA256);
}

#[test]
fn ls_lists_the_volume() {
    let (image, passphrase) = image_and_passphrase();
    let out = ext4(&[
        "ls".as_ref(),
        image.as_os_str(),
        "/".as_ref(),
        "--experimental".as_ref(),
        "--luks-passphrase-file".as_ref(),
        passphrase.as_os_str(),
    ]);
    assert!(
        out.status.success(),
        "ls failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    // Each line ends with the entry name: "<inode> <type> <name>".
    let names: Vec<&str> = text
        .lines()
        .filter_map(|line| line.split_whitespace().last())
        .collect();
    for want in ["hello.txt", "lost+found", "subdir", "big.bin"] {
        assert!(
            names.contains(&want),
            "ls did not list {want:?}; got {text:?}"
        );
    }
}

#[test]
fn a_wrong_passphrase_is_refused() {
    let image = fixture("luks2-basic.img");
    let wrong = fixture("wrong-passphrase.txt");
    let out = cat(&image, "/hello.txt", &wrong);
    assert!(
        !out.status.success(),
        "a wrong passphrase must exit non-zero"
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("wrong passphrase"),
        "error should say 'wrong passphrase', got: {text}"
    );
}

#[test]
fn reading_leaves_the_image_untouched() {
    let (image, passphrase) = image_and_passphrase();
    let before = sha256_hex(&std::fs::read(&image).expect("reading the fixture image"));
    assert_eq!(
        before, IMAGE_SHA256,
        "the fixture image is not the built one"
    );

    // A list and two reads, through different code paths (directory walk,
    // small file, multi-block file).
    assert!(cat(&image, "/hello.txt", &passphrase).status.success());
    assert!(cat(&image, "/big.bin", &passphrase).status.success());
    let _ = ext4(&[
        "tree".as_ref(),
        image.as_os_str(),
        "--experimental".as_ref(),
        "--luks-passphrase-file".as_ref(),
        passphrase.as_os_str(),
    ]);

    let after = sha256_hex(&std::fs::read(&image).expect("re-reading the fixture image"));
    assert_eq!(after, before, "a read-only LUKS2 mount modified the image");
}

#[test]
fn without_experimental_the_passphrase_file_is_refused() {
    let (image, passphrase) = image_and_passphrase();
    let out = ext4(&[
        "cat".as_ref(),
        image.as_os_str(),
        "/hello.txt".as_ref(),
        "--luks-passphrase-file".as_ref(),
        passphrase.as_os_str(),
    ]);
    assert!(
        !out.status.success(),
        "a passphrase file without --experimental must be refused"
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("--experimental"),
        "the refusal should name --experimental, got: {text}"
    );
}

#[test]
fn without_experimental_a_luks2_volume_is_not_read() {
    let image = fixture("luks2-basic.img");
    let out = ext4(&["cat".as_ref(), image.as_os_str(), "/hello.txt".as_ref()]);
    assert!(
        !out.status.success(),
        "a LUKS2 volume without --experimental must not mount"
    );
    assert!(
        !out.stdout
            .windows(b"hello from a luks2 volume".len())
            .any(|w| w == b"hello from a luks2 volume"),
        "the plaintext was exposed without the experimental opt-in"
    );
}
