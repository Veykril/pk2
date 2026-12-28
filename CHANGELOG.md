# Changelog

Notable changes to `pk2`, `pk2-sync`, `pk2-cli`, and `pk2-mcp` are recorded here.

## Unreleased

- `pk2` and `pk2-sync`: Repeated block continuations and named directory cycles no longer prevent reading or extracting reachable files. Mutations refuse the recovered index. Normal `.` and `..` links remain usable.
- `pk2-sync`: Added directory creation, empty-directory deletion and directory timestamp copying. Empty file creation and truncation now persist.

- `pk2-sync`: `create_file`, `create_file_truncate` and `create_dir` return `InvalidInput` when they would have to create a name that does not read back unchanged: empty, `.` or `..`, containing NUL, longer than 88 encoded bytes, or not representable in EUC-KR. Such files used to be written under a shortened or altered name.
- `pk2`: Added `PackEntry::can_store_name`. `NonEmptyEntry::set_name` now applies the same rule instead of limiting names to 88 UTF-8 bytes.
- `pk2-sync`: Accessing the root directory no longer panics when its `.` entry is missing or damaged.

- `pk2-sync`: Failed reads no longer append zeroes to the caller's buffer or leave incomplete file contents cached for a subsequent write.

## pk2-mcp and pk2-cli 0.3.0 (2026-12-19)

- Each platform download includes both `pk2-mcp` and `pk2-cli`. Existing `pk2-cli` archive names are unchanged.
- Launch `pk2-mcp` over stdio to browse, search and edit PK2 archives through 23 tools. Use `--archive-root` to scope access and `--read-only` to disable writes. Host imports and extractions require `--transfer-root`.
- Review staged edits with `pk2_diff`, then publish with `pk2_save` or revert with `pk2_discard`. Saving refuses external archive changes.

## pk2-cli 0.2.0 (2026-12-19)

- **Breaking:** Renamed the package and executable from `pk2_mate` to `pk2-cli`. Use `pk2-cli ARCHIVE COMMAND`. Replace `pack` with `create`, `list` with `ls` or `tree`, and `patch` with `import SOURCE DEST`.
- Search and inspect archive entries with `glob`, `grep`, `read`, `cat` and `hex`. Use `--json`, `--jsonl` or `batch` for automation.
- Preview changes with `--dry-run`, stage several mutations together with `apply`, or save a separate archive with `--output`. **`repack` now replaces the original unless given `--output`.**
- `verify` reports conflicting links. Reachable files can still be extracted, but modifications and repacking refuse damaged indexes.

## pk2 0.4.0, pk2-sync 0.2.0, pk2_mate 0.1.0 (2026-11-28)

### Added

- `pk2`: Added `Blowfish::new_with_salt` for caller-supplied salts and exposed the default salt as `Blowfish::PK2_SALT`. `Blowfish::new` continues to use the default PK2 salt.
- `pk2-sync`: Added `PageAligned`, an io wrapper that keeps a stream zero-padded to a multiple of `PK2_PAGE_SIZE` (4096 bytes), as the Silkroad client requires. `Pk2::create_new` and `Pk2::open` use it automatically; wrap other streams in it before passing them to `Pk2::open_in` or `Pk2::create_new_in`. Appends are written into the padding left by earlier writes, so files are still stored contiguously.

### Fixed

- `pk2`: Corrected the archive entry layout to use an 89-byte filename field instead of an 81-byte filename followed by an access timestamp. Writing now supports filenames of up to 88 encoded bytes plus a null terminator. Entry size and the offsets of creation time, modification time, and subsequent fields are unchanged.
- `pk2_mate`: Stopped restoring access times during extraction, since PK2 archives do not store them.
- `pk2-sync`, `pk2_mate`: Archives created or opened for writing from a path, including by `pack`, `repack` and `patch`, now stay zero-padded to a multiple of 4096 bytes. The Silkroad client reads archives in 4096-byte pages and fails reads that touch a trailing partial page, which could corrupt or crash on files stored near the end of the archive.

### Removed

- **Breaking:** Removed `pk2::entry::NonEmptyEntry::access_time`.
- **Breaking:** Removed `access_time()` from `pk2-sync`'s `File`, `FileMut`, and `Directory`, and `set_access_time()` from `FileMut`. Callers must stop reading or setting archive access times; creation and modification times remain supported.

### Changed

- **Breaking:** `pk2-sync`'s `Pk2::create_new` and `Pk2::open` now return `Pk2<PageAligned<std::fs::File>>`, and the default `Buffer` type parameter of the writable `Pk2`, `File`, `FileMut`, `DirEntry` and `Directory` aliases is now `PageAligned<std::fs::File>`. Code naming `Pk2<std::fs::File>` explicitly must switch to the new type or the default. `Pk2::open_readonly` and the `readonly` aliases are unchanged.
