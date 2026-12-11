### Added

- **LUKS2 volumes are browsed and mounted read-only.** A LUKS2 image is
  detected automatically, unlocked with a passphrase from
  `--luks-passphrase-file` (bytes taken verbatim) or a terminal prompt, and
  the ext4 filesystem inside is read through the decrypted bytes by every
  read subcommand. A default `mount` of one proceeds read-only with a
  one-line notice; an explicit `--rw` is refused. LUKS1, other ciphers,
  integrity protection, reencryption and detached headers are refused by
  name.