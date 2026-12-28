//! Regression guards for the remaining security-audit residuals (#105).
//!
//! The installer, signing and CI scripts are read as text so these checks
//! run on any host without WiX, PowerShell or Windows. The CLI arithmetic
//! check runs the real binary against the LUKS2 fixture.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    let path = root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn attr_block<'a>(text: &'a str, marker: &str) -> &'a str {
    let start = text
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker:?}"));
    let end = text[start..]
        .find("/>")
        .map(|i| start + i)
        .unwrap_or(text.len());
    &text[start..end]
}

#[test]
fn the_bundle_skips_a_winfsp_that_is_already_new_enough() {
    let bundle = read("installer/Bundle.wxs");
    let winfsp = attr_block(&bundle, "Id=\"WinFsp\"");
    assert!(
        winfsp.contains("InstallCondition="),
        "the chained WinFsp MSI has no InstallCondition:\n{winfsp}"
    );
    assert!(
        winfsp.contains("WinFspInstalledVersion") && winfsp.contains("WinFspVersion"),
        "the WinFsp condition must compare the installed version with the bundled version:\n{winfsp}"
    );
    assert!(
        winfsp.contains("WinFspInstalledVersion &gt;= v$(var.WinFspVersion)")
            || winfsp.contains("WinFspInstalledVersion >= v$(var.WinFspVersion)"),
        "the WinFsp condition must use a version comparison:\n{winfsp}"
    );
    assert!(
        winfsp.contains("NOT ("),
        "the WinFsp package must install only when it is absent or older:\n{winfsp}"
    );
}

#[test]
fn winfsp_signature_requires_the_exact_publisher_and_resolved_wix() {
    let build = read("installer/build.ps1");
    assert!(
        build.contains("NAVIMATICS LLC"),
        "build.ps1 must require the exact WinFsp publisher organization"
    );
    assert!(
        !build.contains("O=\"?Navimatics"),
        "build.ps1 still accepts the weak Navimatics substring match"
    );
    assert!(
        build.contains("$wix.Source") || build.contains("$wix.Path"),
        "build.ps1 must invoke the resolved wix path, not bare `wix`"
    );
    assert!(
        !build.lines().any(|l| l.contains("& wix build")),
        "build.ps1 still invokes bare `wix` through PATH"
    );
    assert!(
        build.contains("$actual -notmatch '^[0-9a-f]{64}$'")
            || build.contains("$actual -notmatch \"^[0-9a-f]{64}$\""),
        "build.ps1 must reject an empty or malformed computed SHA256"
    );
}

#[test]
fn installer_signing_uses_a_private_temp_file_and_cleanup() {
    let script = read("scripts/sign-installers.ps1");
    assert!(
        script.contains("New-Guid") || script.contains("GetRandomFileName"),
        "the PFX must not live at a predictable RUNNER_TEMP path"
    );
    assert!(
        script.contains("SetAccessRuleProtection") || script.contains("icacls"),
        "the PFX directory must have restrictive ACLs"
    );
    assert!(
        script.contains("try {") && script.contains("finally {"),
        "the PFX and imported certificate must be removed in a finally block"
    );
    assert!(
        script.contains("/sha1"),
        "signtool should sign with the imported certificate thumbprint"
    );
    assert!(
        !script.contains("/f $pfx") && !script.contains("/p $env:SIGNING_CERTIFICATE_PASSWORD"),
        "signtool must not take the PFX path or password in argv"
    );
    let finally_at = script.find("finally {").expect("finally block");
    assert!(
        script[finally_at..].contains("Remove-Item"),
        "the finally block must remove the PFX and certificate"
    );
}

#[test]
fn the_mount_helper_has_no_path_fallback() {
    let helper = read("installer/Mount-Ext4.ps1");
    assert!(
        !helper.contains("Get-Command ext4.exe"),
        "Mount-Ext4.ps1 still resolves ext4.exe through PATH"
    );
    assert!(
        !helper.contains("or on PATH"),
        "Mount-Ext4.ps1 still documents a PATH fallback"
    );
}

#[test]
fn powershell_entries_are_full_path_and_suppress_profile() {
    let product = read("installer/Product.wxs");
    let mut seen = 0;
    for line in product.lines().filter(|l| l.contains("powershell")) {
        if line.trim_start().starts_with("<!--") || line.trim_start().starts_with('*') {
            continue;
        }
        seen += 1;
        assert!(
            line.contains("-NoProfile"),
            "PowerShell invocation lacks -NoProfile: {line}"
        );
        assert!(
            line.contains("WindowsPowerShell\\v1.0\\powershell.exe"),
            "PowerShell invocation is PATH-resolved: {line}"
        );
    }
    assert!(seen >= 2, "expected both the context-menu and shortcut entries");
}

#[test]
fn ci_winfsp_install_is_pinned_and_signature_checked() {
    let script = read("scripts/install-winfsp.ps1");
    assert!(
        script.contains("$WinFspVersion = '2.2.26323'"),
        "install-winfsp.ps1 must pin the current WinFsp version"
    );
    assert!(
        script.contains("--version"),
        "the choco install must request the pinned version"
    );
    assert!(
        script.contains("Get-AuthenticodeSignature") && script.contains("NAVIMATICS LLC"),
        "install-winfsp.ps1 must verify the installed WinFsp signature"
    );
    let docs = read("installer/README.md");
    assert!(
        docs.contains("2.2.26323") && docs.contains("install-winfsp.ps1"),
        "installer/README.md must document the CI WinFsp pin and update process"
    );
}

#[test]
fn cat_offset_plus_length_does_not_overflow() {
    let fixtures = root().join("fixtures/luks2");
    let image = fixtures.join("luks2-basic.img");
    let passphrase = fixtures.join("passphrase.txt");
    assert!(image.exists(), "missing fixture {}", image.display());
    assert!(
        passphrase.exists(),
        "missing fixture {}",
        passphrase.display()
    );
    let out = Command::new(env!("CARGO_BIN_EXE_ext4"))
        .arg("cat")
        .arg(&image)
        .arg("/hello.txt")
        .arg("--experimental")
        .arg("--luks-passphrase-file")
        .arg(&passphrase)
        .args(["--offset", "18446744073709551615", "--length", "1"])
        .output()
        .expect("run ext4");
    assert!(
        out.status.success(),
        "cat offset+length overflowed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty(), "an offset past EOF must print nothing");
}

#[test]
fn volume_and_allocation_arithmetic_is_checked() {
    let mount = read("src/mount.rs");
    let cmd = read("src/cmd.rs");
    assert!(
        !mount.contains("(attr.size + 4095) & !4095"),
        "populate_file_info still uses unchecked allocation rounding"
    );
    assert!(
        mount.contains("saturating_add(4095)") || mount.contains("checked_add(4095)"),
        "populate_file_info must check its allocation-size addition"
    );
    assert!(
        !mount.contains("self.total_blocks * self.block_size")
            && !mount.contains("self.free_blocks * self.block_size"),
        "get_volume_info still multiplies block counts without checking"
    );
    assert!(
        mount.contains("saturating_mul") || mount.contains("checked_mul"),
        "volume-size arithmetic must be checked or saturating"
    );
    assert!(
        !cmd.contains("vi.total_blocks * bs")
            && !cmd.contains("vi.free_blocks * bs")
            && !cmd.contains("(vi.total_blocks - vi.free_blocks) * bs"),
        "cmd info still multiplies block counts without checking"
    );
    assert!(
        !cmd.contains("offset + l"),
        "cat still computes offset + length unchecked"
    );
}
