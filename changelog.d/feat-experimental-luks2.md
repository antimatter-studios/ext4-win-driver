### Changed

- **LUKS2 support is behind `--experimental`.** Without the flag a LUKS2
  header is not recognised, no passphrase is read and none of the LUKS2 code
  runs; `--luks-passphrase-file` without `--experimental` is refused with an
  error that names it. With the flag the read-only LUKS2 flow is exactly as
  before: a default mount is read-only with one notice, `--rw` is refused, a
  wrong passphrase mounts nothing, and LUKS1, other ciphers, integrity,
  reencryption and detached headers are refused by name. The auto-mount service
  needs both flags in its launcher command line.
