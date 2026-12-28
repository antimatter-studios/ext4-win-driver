### Fixed

- Partition mounts compute their byte offset and length from the partition table's logical sector size with checked arithmetic, so 4Kn media mount at the right region and overflowing or out-of-range geometry is refused cleanly.
- Extended attribute mutations in the `security.*`, `trusted.*` and `system.*` namespaces require an elevated process; unprivileged callers are limited to `user.*`.
