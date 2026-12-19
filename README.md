# pk2

[![Crates.io](https://img.shields.io/crates/v/pk2.svg)](https://crates.io/crates/pk2)
[![Docs.rs](https://docs.rs/pk2/badge.svg)](https://docs.rs/pk2)
![CI](https://github.com/veykril/pk2/workflows/CI/badge.svg)

A rust crate for reading and writing Silkroad Online's pk2 format.

By default the crate pulls in [encoding_rs](https://crates.io/crates/encoding_rs) to properly work with the original pk2 files, since those use the [EUC-KR](https://en.wikipedia.org/wiki/Extended_Unix_Code#EUC-KR) encoding for file names. This dependency is feature gated behind the `euc-kr` feature.

## pk2-cli

Download the [latest release](https://github.com/Veykril/pk2/releases/latest)
for Windows, Linux or macOS (x86-64 and ARM64).

Build with `cargo build -p pk2-cli`. Use `pk2-cli ARCHIVE COMMAND --help`
for command options. Host paths use the local filesystem; archive paths start
with `/` and use `/` separators. `--key` overrides `PK2_KEY` (default `169841`).

```sh
pk2-cli Media.pk2 info
pk2-cli Media.pk2 ls / --json
pk2-cli Media.pk2 tree /server_dep --depth 2
pk2-cli Media.pk2 stat /a.txt /b.txt
pk2-cli Media.pk2 du /server_dep
pk2-cli Media.pk2 glob '**/*.txt' --limit 50
pk2-cli Media.pk2 grep 'ITEM_CH_SWORD' -F -g '**/*.txt' -C 2 --jsonl
pk2-cli Media.pk2 read /a.txt --lines 10:30 --encoding utf-16le
pk2-cli Data.pk2 hex /asset.bsr --length 128
pk2-cli Data.pk2 cat /asset.bsr --offset 32 --length 64 > header.bin
pk2-cli Data.pk2 extract /asset.bsr --to work/
```

`read` numbers lines from 1, inclusive; `--tail N` selects the last N.
`cat` writes bytes to stdout in plain mode. `--json` returns an object with
`records` and `truncated`; `--jsonl` streams records followed by a
`{"truncated":true}` marker only when needed. `--limit` limits records, not
changes. Diagnostics go to stderr. Exit codes: 0 success, 1 operation error,
2 command-line syntax error.

### Changes

```sh
pk2-cli New.pk2 create assets/
pk2-cli New.pk2 import local.txt /sub/config.txt
pk2-cli New.pk2 write /data.bin < data.bin
pk2-cli New.pk2 edit /sub/config.txt --old Enabled=0 --new Enabled=1 --dry-run
pk2-cli New.pk2 cp /sub /copy
pk2-cli New.pk2 mv /copy /renamed
pk2-cli New.pk2 rm /data.bin --backup
pk2-cli New.pk2 repack --output compact.pk2
pk2-cli New.pk2 verify
pk2-cli New.pk2 diff compact.pk2
```

`import` uses an exact destination; directory contents merge there. `edit`
requires exactly one literal match unless `--all` is supplied. `cp` and `mv`
require a new destination. **`rm` removes directories recursively.**

By default, changes are staged beside the destination, checked and published
by replacement. Allow space for a second archive. `--dry-run` stages but
discards the result. `--output FILE` creates a new archive instead of
replacing the original. `--backup` saves `ARCHIVE.bak` first. Existing
outputs and backups are never overwritten. `--in-place` skips staging for
file mutations **without rollback**, even for a failed `apply`. Repack keeps
the encryption setting unless `--output-key` is supplied.

### Multiple operations, one process

`pk2-cli Media.pk2 batch` reads one JSON request per stdin line and flushes
one JSON response per line. It opens the index once, supports inspection and
text commands, and exits at EOF. A failed request returns `{"error":"..."}` and
doesn't stop subsequent requests. Callers must check each response.

```jsonl
{"op":"stat","path":"/config.txt"}
{"op":"read","path":"/config.txt","lines":[1,20]}
{"op":"glob","pattern":"**/*.bsr","limit":10}
{"op":"grep","pattern":"SWORD","glob":"**/*.txt"}
```

`pk2-cli Media.pk2 apply changes.json` applies a JSON array in order on one
staged archive. Use `-` for stdin. Host paths are relative to the working directory.

```json
[
  {"op":"import","source":"local.txt","path":"/config.txt"},
  {"op":"edit","path":"/config.txt","old":"Enabled=0","new":"Enabled=1"},
  {"op":"write","path":"/note.txt","content":"updated\n"},
  {"op":"cp","source":"/note.txt","dest":"/copy.txt"},
  {"op":"mv","source":"/copy.txt","dest":"/extra.txt"},
  {"op":"rm","paths":["/extra.txt","/note.txt"]}
]
```

## License

Licensed under the MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)
