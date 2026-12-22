### Fixed

- **A mounted volume has its own serial number.** It is the first eight digits
  of the ext4 UUID, as `vol X:` prints it. The mount gave none, so Windows had
  nothing to tell two mounted volumes apart by.
