# PK2 tools for Silkroad Online

[![Release](https://img.shields.io/github/v/release/Veykril/pk2)](https://github.com/Veykril/pk2/releases/latest)
[![CI](https://github.com/Veykril/pk2/actions/workflows/ci.yml/badge.svg)](https://github.com/Veykril/pk2/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/pk2.svg)](https://crates.io/crates/pk2)
[![Docs.rs](https://docs.rs/pk2/badge.svg)](https://docs.rs/pk2)

Browse, search, and edit Silkroad Online `.pk2` archives without unpacking the
whole archive. Use the [CLI](#pk2-cli) from a terminal, connect an AI agent
through the [MCP server](#pk2-mcp), or build your own tools with the
[Rust libraries](#rust-libraries).

**[Download the latest release](https://github.com/Veykril/pk2/releases/latest)**
for Windows, Linux, or macOS on x86-64 or ARM64. Each `pk2-cli-*` download
contains **both `pk2-cli` and `pk2-mcp`**. Extract the archive and put the
executables on your `PATH`, or use their full paths.

## pk2-cli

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

## pk2-mcp

`pk2-mcp` is a [Model Context Protocol](https://modelcontextprotocol.io/)
server with 23 tools. It keeps archives open between calls so an agent can
search files, inspect binary data, and review changes before saving.

Use the downloaded executable or build it with `cargo build -p pk2-mcp`.
Configure your MCP client to launch it over stdio. This example starts in
read-only mode. Replace both paths with local paths:

```json
{
  "mcpServers": {
    "pk2": {
      "command": "/path/to/pk2-mcp",
      "args": ["--archive-root", "/data/archives", "--read-only"]
    }
  }
}
```

Try asking your agent: *Open `/data/archives/Media.pk2` as `media`, find
`itemdata*.txt` files, and show the first five matches for `ITEM_CH_SWORD`.*

Remove `--read-only` to allow edits. The first edit creates a working copy
beside the original, so allow space for a second archive. To exchange files
with the host, also add `"--transfer-root", "/data/work"` to `args`.

Host paths, including relative roots and paths passed to tools, are resolved
relative to the **server process's working directory**, not an archive root.
`--archive-root DIR` is repeatable and defaults to the server's working
directory. `--transfer-root DIR` is repeatable and enables import and extract
within the specified directories; without it, both tools are disabled.
Transfer roots must already exist, but an extraction destination within a
transfer root can be new. `--read-only` disables writes, including extraction.
Set `PK2_KEY` in the server's environment for archives using a non-default
key (default: `169841`).

### Working with archives

1. Call `pk2_open` with `{"name":"media","path":"/data/archives/Media.pk2"}`.
2. Use `"archive":"media"` in subsequent calls. Archive paths start with `/`
   and use `/` separators. For example, `pk2_ls` accepts
   `{"archive":"media","path":"/"}` and `pk2_edit` accepts
   `{"archive":"media","path":"/config.txt","old":"Enabled=0","new":"Enabled=1"}`.
3. Changes are staged in a working copy beside the original. Reads see staged
   changes. Call `pk2_diff` to compare the working copy with the original,
   then `pk2_save` to validate and publish it, or `pk2_discard` to drop all
   unsaved changes. If a mutation fails partway through, the server blocks
   further changes and saving until you discard the working copy.
   Extraction writes to the host immediately and is not part of this
   transaction.
4. Call `pk2_close` when done. A dirty archive must be saved or discarded
   first. `pk2_archives` takes `{}` and lists open sessions as
   `{name,path,dirty}` records.

| Tools | Arguments besides `archive` |
| --- | --- |
| `pk2_info`, `pk2_verify`, `pk2_diff`, `pk2_save`, `pk2_discard`, `pk2_close` | None |
| `pk2_ls`, `pk2_du` | Optional `path` (default `/`) |
| `pk2_tree` | Optional `path` (default `/`), `depth` |
| `pk2_stat`, `pk2_rm` | `paths` array |
| `pk2_glob` | `patterns` array |
| `pk2_read` | `path`; optional `lines` (inclusive one-based `[start,end]`) or `tail`, and `encoding` |
| `pk2_grep` | `pattern`; optional `paths` and `glob` arrays, `fixed_strings`, `context`, `files_with_matches`, `count`, `ignore_case`, `encoding` |
| `pk2_hex` | `path`; optional `offset`, `length` (bytes) |
| `pk2_write` | `path`, UTF-8 `content` string |
| `pk2_edit` | `path`, `old`, `new`; optional `all`, `encoding` |
| `pk2_cp`, `pk2_mv` | Archive `source` and `dest` paths |
| `pk2_import` | Host `source`, archive `path` |
| `pk2_extract` | Archive `paths` array, host destination directory `to`; optional `depth`, `write_time` |

Successful calls return JSON text with `records` and `truncated`. Queries
also accept optional `skip` (number of records to skip) and `limit`. Pages
default to 100 records, with a maximum of 500 and a 64 KiB response budget.
If the response includes `next_skip`, use it as `skip` with the same query
to continue. Failed calls are marked with MCP `isError`.

## Rust libraries

- [`pk2-sync`](https://docs.rs/pk2-sync/) provides synchronous file and directory
  operations for archives on disk or in memory.
- [`pk2`](https://docs.rs/pk2/) provides the underlying format parser and writer.
  It supports `no_std` with `alloc`. The default `euc-kr` feature uses
  [`encoding_rs`](https://crates.io/crates/encoding_rs) for the EUC-KR filenames
  found in original game archives.

See the [architecture and testing guide](ARCHITECTURE.md) and
[changelog](CHANGELOG.md).

## License

[MIT](LICENSE)
