### Security

- **The launcher mount class is restricted to SYSTEM and Administrators.**
  The `ext4-mount` WinFsp.Launcher service DACL no longer grants Everyone
  start, stop and list rights; the right-click verb still runs directly as
  the signed-in user.
- **WinFsp is loaded from its install directory by full path.** The mount
  process reads `InstallDir` from the WinFsp registry key and loads the
  architecture's DLL from `<InstallDir>\bin` before `winfsp_init()`, so a
  writable `PATH` directory cannot supply a DLL to the SYSTEM service.
- **Auto-mounted volumes are read-only by default.** The launcher
  CommandLine passes `--ro`; manual mounts remain read-write unless `--ro`
  is given. The README now states that Linux ownership and permissions are
  not applied on Windows.
