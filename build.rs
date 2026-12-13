// build.rs — wire WinFsp's delayload flags when the `mount` feature is
// enabled and the target is Windows, and embed a Windows version resource in
// `ext4.exe`. No-op on any other platform.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    #[cfg(windows)]
    {
        if std::env::var("CARGO_FEATURE_MOUNT").is_ok() {
            let target = std::env::var("TARGET").unwrap_or_default();
            if target.contains("windows") {
                winfsp::build::winfsp_link_delayload();
            }
        }
    }

    // THE VERSION RESOURCE. A self-contained gnullvm executable that installs
    // a Windows service had no FileVersion, ProductVersion, CompanyName or
    // OriginalFilename at all. Microsoft's installer scan reads a PE with no
    // version resource — and no signature — as a file nobody stands behind,
    // which is one of the signals behind the v0.3.1 false positive. The
    // resource costs nothing and every build gets it; `embed-resource`
    // compiles the .rc with the LLVM-MinGW `llvm-rc`/`windres` that the
    // Windows toolchain already provides.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by cargo"));

        let version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION is set by cargo");
        let mut parts = version.split('.');
        let major: u64 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let minor: u64 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let patch: u64 = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let numeric = format!("{major}, {minor}, {patch}, 0");

        let rc = out.join("ext4.rc");
        let text = format!(
            r#"1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEFLAGSMASK 0x3f
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "Antimatter Studios"
      VALUE "FileDescription", "ext4 filesystem driver"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "ext4"
      VALUE "LegalCopyright", "Copyright (c) Chris Thomas / Antimatter Studios"
      VALUE "OriginalFilename", "ext4.exe"
      VALUE "ProductName", "ext4-win-driver"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
        );
        fs::write(&rc, text).expect("write ext4.rc");

        // `llvm-rc` directly, not `embed-resource`/`windres`: the GNU
        // windres the crate drives rejects `--target=pe-aarch64-little` (its
        // own source says the string is there but unsupported), while
        // `llvm-rc` compiles the same .rc for every machine the LLVM-MinGW
        // toolchain targets. The .res is architecture-neutral; the linker
        // includes it as one more input.
        let res = out.join("ext4.res");
        let status = Command::new("llvm-rc")
            .arg("/fo")
            .arg(&res)
            .arg(&rc)
            .status()
            .expect("spawn llvm-rc (it ships with LLVM-MinGW)");
        if !status.success() {
            panic!("llvm-rc failed for {rc:?}: {status}");
        }
        println!("cargo:rustc-link-arg={}", res.display());
    }
}
