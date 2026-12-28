### Fixed

- **Open file handles are keyed by inode and generation.** Rename, recreate
  and symlink deletion no longer redirect reads, writes or deletes to the
  wrong directory entry, and the delete disposition is tracked through
  cleanup.
