//! Regression guards for the private security advisory's three findings.
//!
//! These tests read the installer source, the mount implementation and the
//! README as data, so they run on every host without a Windows build.

const PRODUCT_WXS: &str = include_str!("../installer/Product.wxs");
const MOUNT_RS: &str = include_str!("../src/mount.rs");
const README: &str = include_str!("../README.md");

#[test]
fn launcher_service_dacl_allows_only_system_and_administrators() {
    assert!(
        PRODUCT_WXS.contains("D:P(A;;RPWPLC;;;SY)(A;;RPWPLC;;;BA)"),
        "ext4-mount launcher DACL must grant Start/Stop/List only to SYSTEM and Administrators"
    );
    assert!(
        !PRODUCT_WXS.contains("D:P(A;;RPWPLC;;;WD)"),
        "ext4-mount launcher DACL must not grant Everyone start/stop/list rights"
    );
}

#[test]
fn winfsp_dll_is_loaded_from_the_registry_install_dir_by_full_path() {
    assert!(
        MOUNT_RS.contains("LoadLibraryExW"),
        "mount.rs must load the WinFsp DLL by full path with LoadLibraryExW"
    );
    assert!(
        MOUNT_RS.contains("SOFTWARE\\\\WOW6432Node\\\\WinFsp"),
        "mount.rs must resolve WinFsp InstallDir from the WOW6432Node registry key"
    );
    for dll in ["winfsp-x64.dll", "winfsp-x86.dll", "winfsp-a64.dll"] {
        assert!(
            MOUNT_RS.contains(dll),
            "mount.rs must cover {dll} for its architecture"
        );
    }
    let preload = MOUNT_RS
        .find("preload_winfsp_dll()")
        .expect("mount.rs must preload the WinFsp DLL before winfsp_init");
    let init = MOUNT_RS
        .find("winfsp::winfsp_init()")
        .expect("mount.rs must call winfsp_init");
    assert!(
        preload < init,
        "the full-path preload must run before winfsp_init()"
    );
}

#[test]
fn auto_mount_is_read_only_by_default_and_permissions_are_documented() {
    let command_line_line = PRODUCT_WXS
        .lines()
        .find(|l| l.contains("Name=\"CommandLine\""))
        .expect("Product.wxs must register a launcher CommandLine");
    let _ = command_line_line;
    let command_line = PRODUCT_WXS
        .split("Name=\"CommandLine\"")
        .nth(1)
        .and_then(|rest| rest.split("Value=\"").nth(1))
        .and_then(|rest| rest.split('"').next())
        .expect("Product.wxs CommandLine must have a Value");
    assert!(
        command_line.split_whitespace().any(|arg| arg == "--ro"),
        "auto-mount CommandLine must pass --ro by default, got: {command_line}"
    );
    let lower = README.to_lowercase();
    assert!(
        lower.contains("linux ownership and permissions are not applied")
            || lower.contains("linux permissions are not applied"),
        "README must state that Linux ownership and permissions are not applied"
    );
}

#[test]
fn preload_winfsp_dll_calls_the_parent_module_helper_by_path() {
    let start = MOUNT_RS
        .find("fn preload_winfsp_dll()")
        .expect("mount.rs must define preload_winfsp_dll");
    let body = &MOUNT_RS[start..];
    let call = &body[..body
        .find("let wide")
        .expect("preload_winfsp_dll must build the wide path")];
    assert!(
        call.contains("super::winfsp_dll_path(")
            || call.contains("crate::mount::winfsp_dll_path("),
        "preload_winfsp_dll must call winfsp_dll_path through the parent module path"
    );
}
