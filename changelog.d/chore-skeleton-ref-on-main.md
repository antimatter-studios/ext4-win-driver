### Fixed

- **A corrupt GPT no longer overflows the partition parser.** An entry array
  past the last addressable byte is an error naming its LBA, where a release
  build could accept a table elsewhere on the disk.
- **`ext4 service` fails in a build without the `service` feature.** It printed
  a hint and exited 0 with nothing mounted.
