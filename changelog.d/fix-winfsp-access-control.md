### Fixed

- **WinFsp access control is enforced from ext4 ownership and mode bits.** Each entry reports a protected self-relative security descriptor granting SYSTEM and Administrators full access and mapping owner, group and other mode bits, so root-owned and owner-only `0600`/`0700` entries are not readable by other Windows users. Requested access is checked on open and create, caller-supplied create descriptors are validated and retained for the mount, and `set_security` reports not supported instead of false success.
