use std::collections::HashSet;
use std::io;

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use pk2::block_chain::PackBlock;
use pk2::chain_index::ChainIndex;
use pk2::entry::{Backlink, NonEmptyEntry, PackEntry};
use pk2::{ChainOffset, FILETIME};
use pk2_sync::sync::readonly::DirEntry;
use serde_json::json;

use crate::{Archive, Output, PathArg};

/// Inspect archive contents without extracting files.
#[derive(Debug, clap::Subcommand, serde::Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Inspect {
    /// Show encryption, archive size, entry counts and total file bytes.
    Info {},
    /// List immediate children of an archive directory.
    Ls {
        #[arg(default_value = "/")]
        #[serde(default)]
        path: PathArg,
    },
    /// List a path and its descendants in depth-first order.
    Tree {
        #[arg(default_value = "/")]
        #[serde(default)]
        path: PathArg,
        /// Maximum depth below PATH (zero shows only PATH).
        #[arg(long)]
        depth: Option<usize>,
    },
    /// Show entry types, sizes and UTC timestamps in argument order.
    Stat {
        #[arg(required = true, value_name = "PATH")]
        #[serde(alias = "path", deserialize_with = "crate::one_or_many")]
        paths: Vec<PathArg>,
    },
    /// Match archive paths case-insensitively (* for one component, ** for recursion).
    Glob {
        #[arg(required = true, value_name = "PATTERN")]
        #[serde(alias = "pattern", deserialize_with = "crate::one_or_many")]
        patterns: Vec<String>,
    },
    /// Sum logical file sizes at or below an archive path.
    Du {
        #[arg(default_value = "/")]
        #[serde(default)]
        path: PathArg,
    },
    /// Check directory links, file bounds and readability of all file data.
    Verify {},
}

impl Inspect {
    /// Execute an inspection against the already-open archive.
    pub fn run(
        &self,
        archive: &Archive,
        out: &mut Output,
        encrypted: bool,
        archive_size: u64,
    ) -> Result<()> {
        let index = archive.chain_index();
        match self {
            Self::Info {} | Self::Du { .. } => {
                let root = PathArg::default();
                let path = if let Self::Du { path } = self { path } else { &root };
                let mut files = 0u64;
                let mut directories = 0u64;
                let mut size = 0u64;
                walk(index, path, usize::MAX, |_, entry, depth| {
                    if let Some((_, len)) = entry.file_data() {
                        files += 1;
                        size = size.checked_add(u64::from(len)).context("total size overflow")?;
                    } else if depth > 0 {
                        directories += 1;
                    }
                    Ok(true)
                })?;
                if matches!(self, Self::Info {}) {
                    out.emit(
                        || json!({"encrypted": encrypted, "archive_size": archive_size,
                            "files": files, "directories": directories, "size": size}),
                        format_args!("encrypted: {encrypted}\narchive bytes: {archive_size}\nfiles: {files}\ndirectories: {directories}\nfile bytes: {size}"),
                    )
                } else {
                    out.emit(
                        || json!({"path": path, "size": size, "files": files, "directories": directories}),
                        format_args!("{size}\t{path}"),
                    )
                }
            }
            Self::Ls { path } => walk(index, path, 1, |path, entry, depth| {
                if depth == 0 {
                    ensure!(entry.is_directory(), "{path}: not a directory");
                    return Ok(true);
                }
                emit_entry(out, path, entry, self)
            }),
            Self::Tree { path, depth } => {
                walk(index, path, depth.unwrap_or(usize::MAX), |path, entry, _| {
                    emit_entry(out, path, entry, self)
                })
            }
            Self::Stat { paths } => {
                ensure!(!paths.is_empty(), "stat needs at least one path");
                for path in paths {
                    if !emit_entry(out, path, resolve(index, path)?, self)? {
                        break;
                    }
                }
                Ok(())
            }
            Self::Glob { patterns } => {
                ensure!(!patterns.is_empty(), "glob needs at least one pattern");
                let patterns = globs(patterns)?;
                walk(index, &PathArg::default(), usize::MAX, |path, entry, depth| {
                    if depth == 0 || !patterns.is_match(path.as_ref()) {
                        return Ok(true);
                    }
                    emit_entry(out, path, entry, self)
                })
            }
            Self::Verify {} => {
                verify(archive, archive_size)?;
                let mut pending = vec![(PathArg::default(), archive.open_root_dir())];
                let mut files = 0u64;
                while let Some((path, dir)) = pending.pop() {
                    for entry in dir.entries() {
                        match entry {
                            DirEntry::Directory(dir) if dir.is_backlink() => continue,
                            DirEntry::Directory(dir) => pending.push((path.join(dir.name())?, dir)),
                            DirEntry::File(mut file) => {
                                let read =
                                    io::copy(&mut file, &mut io::sink()).with_context(|| {
                                        format!("reading {} in {path}", file.name())
                                    })?;
                                ensure!(
                                    read == u64::from(file.size()),
                                    "short read of {} in {path}",
                                    file.name()
                                );
                                files += 1;
                            }
                        }
                    }
                }
                out.emit(
                    || json!({"verified": true, "files": files}),
                    format_args!("verified {files} files"),
                )
            }
        }
    }
}

/// Compile archive-rooted patterns for use against absolute archive paths.
pub(crate) fn globs(patterns: &[String]) -> Result<GlobSet> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        let pattern = pattern.replace('\\', "/");
        let pattern = pattern.strip_prefix('/').unwrap_or(&pattern);
        ensure!(
            !pattern.split('/').any(|part| matches!(part, "" | "." | ".."))
                && !pattern.contains('\0'),
            "invalid archive glob: {pattern:?}"
        );
        set.add(
            GlobBuilder::new(&format!("/{pattern}"))
                .literal_separator(true)
                .case_insensitive(true)
                .build()?,
        );
    }
    Ok(set.build()?)
}

fn timestamp(FILETIME { dwLowDateTime: low, dwHighDateTime: high }: FILETIME) -> Option<String> {
    let ticks = (u64::from(high) << 32) | u64::from(low);
    if ticks == 0 {
        return None;
    }
    let seconds = (ticks / 10_000_000) as i64 - 11_644_473_600;
    let nanos = (ticks % 10_000_000) as u32 * 100;
    DateTime::from_timestamp(seconds, nanos)
        .map(|time| time.to_rfc3339_opts(SecondsFormat::AutoSi, true))
}

fn emit_entry(
    out: &mut Output,
    path: &PathArg,
    entry: &NonEmptyEntry,
    command: &Inspect,
) -> Result<bool> {
    if out.full() {
        return Ok(false);
    }
    let suffix = if entry.is_directory() && path.as_ref() != "/" { "/" } else { "" };
    if !out.structured() && !matches!(command, Inspect::Stat { .. }) {
        out.emit(|| serde_json::Value::Null, format_args!("{path}{suffix}"))?;
        return Ok(true);
    }
    let kind = if entry.is_directory() { "directory" } else { "file" };
    let size = entry.file_data().map(|(_, size)| size);
    let created = timestamp(entry.create_time);
    let modified = timestamp(entry.modify_time);
    if out.structured() {
        out.emit(
            || json!({"path": path, "type": kind, "size": size, "created": created, "modified": modified}),
            path,
        )?;
    } else {
        let created = created.as_deref().unwrap_or("-");
        let modified = modified.as_deref().unwrap_or("-");
        let size = size.map_or_else(|| "-".into(), |size| size.to_string());
        out.emit(
            || serde_json::Value::Null,
            format_args!("{path}\t{kind}\t{size}\tcreated={created}\tmodified={modified}"),
        )?;
    }
    Ok(!out.truncated())
}

const ROOT: ChainOffset = ChainIndex::PK2_ROOT_CHAIN_OFFSET;

fn resolve<'a>(index: &'a ChainIndex, path: &PathArg) -> Result<&'a NonEmptyEntry> {
    if path.as_ref() == "/" {
        let root = index
            .get_entry(ROOT, 0)
            .and_then(PackEntry::as_non_empty)
            .context("missing root entry")?;
        ensure!(root.backlink() == Some(Backlink::Current(ROOT)), "invalid root entry");
        return Ok(root);
    }
    let (_, _, entry) = index
        .resolve_path_to_entry_and_parent(ROOT, path.as_ref().trim_start_matches('/'))
        .with_context(|| format!("opening {path}"))?;
    entry.as_non_empty().with_context(|| format!("missing entry: {path}"))
}

fn walk(
    index: &ChainIndex,
    path: &PathArg,
    max_depth: usize,
    mut visit: impl FnMut(&PathArg, &NonEmptyEntry, usize) -> Result<bool>,
) -> Result<()> {
    let mut seen = HashSet::new();
    let mut pending = vec![(resolve(index, path)?, 0, None)];
    let mut parents: Vec<PathArg> = Vec::new();
    while let Some((entry, depth, parent)) = pending.pop() {
        parents.truncate(depth);
        let path = match parents.last() {
            Some(parent) => parent.join(entry.name())?,
            None => path.clone(),
        };
        if !visit(&path, entry, depth)? {
            break;
        }
        let Some(offset) = entry.directory_children_offset() else { continue };
        if depth == max_depth {
            continue;
        }
        ensure!(seen.insert(offset), "repeated directory chain at {path}");
        let chain =
            index.get(offset).with_context(|| format!("missing directory chain at {path}"))?;
        let start = pending.len();
        for child in chain.entries().filter_map(PackEntry::as_non_empty) {
            match child.backlink() {
                Some(Backlink::Current(target)) => {
                    ensure!(target == offset, "invalid self link in {path}");
                }
                Some(Backlink::Parent(target)) => {
                    ensure!(parent.is_none_or(|p| p == target), "invalid parent link in {path}");
                }
                None => pending.push((child, depth + 1, Some(offset))),
            }
        }
        let children = &mut pending[start..];
        children.sort_unstable_by(|(a, _, _), (b, _, _)| {
            b.name()
                .bytes()
                .map(|c| c.to_ascii_lowercase())
                .cmp(a.name().bytes().map(|c| c.to_ascii_lowercase()))
        });
        for pair in children.windows(2) {
            let name = pair[0].0.name();
            ensure!(
                !name.eq_ignore_ascii_case(pair[1].0.name()),
                "duplicate name {name:?} in {path}"
            );
        }
        parents.push(path);
    }
    Ok(())
}

/// Validate the directory graph and on-disk extents without reading file payloads.
pub(crate) fn verify(archive: &Archive, archive_size: u64) -> Result<()> {
    let index = archive.chain_index();
    index.check_block_links()?;
    let mut blocks = Vec::new();
    let mut directories = Vec::new();
    walk(index, &PathArg::default(), usize::MAX, |path, entry, _| {
        if let Some((offset, size)) = entry.file_data() {
            let start = offset.0.get();
            ensure!(
                start <= archive_size && u64::from(size) <= archive_size - start,
                "file outside archive: {path}"
            );
        }
        if let Some(offset) = entry.directory_children_offset() {
            let chain =
                index.get(offset).with_context(|| format!("missing directory chain at {path}"))?;
            directories.push(chain);
            for i in (0..chain.num_entries()).step_by(PackBlock::PK2_FILE_BLOCK_ENTRY_COUNT) {
                let block = chain.stream_offset_for_entry(i).context("missing directory block")?;
                blocks.push(block.0.get());
            }
        }
        Ok(true)
    })?;
    blocks.sort_unstable();
    let mut end = ROOT.0.get();
    for &block in &blocks {
        ensure!(block >= end, "overlapping directory block at {block}");
        end = block
            .checked_add(PackBlock::PK2_FILE_BLOCK_SIZE as u64)
            .context("directory block overflow")?;
        ensure!(end <= archive_size, "directory block outside archive at {block}");
    }
    for chain in directories {
        for entry in chain.entries().filter_map(PackEntry::as_non_empty) {
            let Some((offset, size)) = entry.file_data() else { continue };
            if size == 0 {
                continue;
            }
            let start = offset.0.get();
            let count = blocks.partition_point(|&block| block < start + u64::from(size));
            ensure!(
                count > 0 && start >= blocks[count - 1] + PackBlock::PK2_FILE_BLOCK_SIZE as u64,
                "file {:?} overlaps archive metadata at {start}",
                entry.name()
            );
        }
    }
    Ok(())
}
