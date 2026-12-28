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
        lower.contains("security descriptor")
            && lower.contains("mode bits")
            && lower.contains("posix acl"),
        "README must document how Linux mode bits map to Windows access control"
    );
    assert!(
        !lower.contains("linux ownership and permissions are not applied"),
        "README must not claim Linux permissions are ignored"
    );
}

#[test]
fn winfsp_access_control_uses_real_descriptors_and_enforces_access() {
    assert!(
        !MOUNT_RS.contains("sz_security_descriptor: 0"),
        "get_security_by_name still returns a permissive empty descriptor"
    );
    assert!(
        MOUNT_RS.contains("fn build_security_descriptor("),
        "mount.rs must build a per-entry self-relative security descriptor"
    );
    assert!(
        MOUNT_RS.contains("fn validate_self_relative_security_descriptor("),
        "caller-supplied security descriptors must be validated"
    );
    assert!(
        MOUNT_RS.contains("fn check_requested_access("),
        "requested access rights must be checked against ext4 mode bits"
    );
    assert!(
        MOUNT_RS.contains("fn get_security("),
        "open handles must report their security descriptor"
    );
    let set_security = MOUNT_RS
        .find("fn set_security(")
        .expect("mount.rs must implement set_security");
    let set_body = &MOUNT_RS[set_security..];
    let end = set_body
        .find("fn ")
        .map(|i| i + set_body[i..].find('}').unwrap_or(0))
        .unwrap_or(set_body.len());
    assert!(
        set_body[..end].contains("STATUS_NOT_SUPPORTED"),
        "set_security must report unsupported rather than returning false success"
    );
    assert!(
        MOUNT_RS.contains("security_descriptors"),
        "create-supplied descriptors must be retained for get_security"
    );
}

#[test]
fn handles_are_keyed_by_inode_and_generation_with_delete_disposition() {
    for api in [
        "fs_ext4_lookup_at",
        "fs_ext4_stat_ino",
        "fs_ext4_pread_ino",
        "fs_ext4_pwrite_ino",
        "fs_ext4_truncate_ino",
        "fs_ext4_unlink_at",
        "fs_ext4_rmdir_at",
        "fs_ext4_rename_at",
    ] {
        assert!(MOUNT_RS.contains(api), "handles must use {api}");
    }
    assert!(
        MOUNT_RS.contains("generation") && MOUNT_RS.contains("delete_pending"),
        "handles must store generation and delete disposition"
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
