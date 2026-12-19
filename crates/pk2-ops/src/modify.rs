use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use pk2::ChainOffset;
use pk2::chain_index::ChainIndex;
use serde::{Deserialize, Deserializer};
use serde_json::json;

use crate::{Output, PathArg, Writable, text};

/// Changes to an open archive, shared by standalone commands and manifests.
#[derive(Debug, clap::Subcommand, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Modify {
    /// Create or replace a file with exact bytes from stdin (JSON: UTF-8 content).
    Write {
        path: PathArg,
        #[arg(skip)]
        #[serde(deserialize_with = "required_content")]
        content: Option<String>,
    },
    /// Replace an exact, unique text match. Use --dry-run to preview the diff.
    Edit {
        path: PathArg,
        #[arg(long, allow_hyphen_values = true)]
        old: String,
        #[arg(long, allow_hyphen_values = true)]
        new: String,
        /// Replace every match instead of requiring a unique one.
        #[arg(long)]
        #[serde(default)]
        all: bool,
        /// Text encoding (default: detect a BOM, otherwise UTF-8).
        #[arg(long)]
        encoding: Option<String>,
    },
    /// Delete one or more files or directory trees.
    Rm {
        #[arg(required = true, value_name = "PATH")]
        #[serde(alias = "path", deserialize_with = "crate::one_or_many")]
        paths: Vec<PathArg>,
    },
    /// Move a file or directory tree to a new, unoccupied path.
    Mv { source: PathArg, dest: PathArg },
    /// Copy a file or directory tree to a new, unoccupied path.
    Cp { source: PathArg, dest: PathArg },
    /// Import a host file or directory at DEST, merging directories and replacing files.
    Import {
        source: PathBuf,
        #[arg(value_name = "DEST")]
        path: PathArg,
    },
}

fn required_content<'de, D: Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

impl Modify {
    /// Whether this operation needs exclusive access to stdin.
    pub fn needs_stdin(&self) -> bool {
        matches!(self, Self::Write { path: _, content: None })
    }

    /// Apply a change, including to a disposable archive during previews.
    ///
    /// `Write` requires inline content when run directly.
    pub fn run(&self, archive: &mut Writable, out: &mut Output, dry_run: bool) -> Result<()> {
        self.run_with_input(archive, out, dry_run, None)
    }

    pub(crate) fn run_with_input(
        &self,
        archive: &mut Writable,
        out: &mut Output,
        dry_run: bool,
        input: Option<&mut dyn Read>,
    ) -> Result<()> {
        match self {
            Self::Write { path, content } => {
                let size = match content {
                    Some(content) => write_file(archive, path, content.as_bytes()),
                    None => write_file(archive, path, input.context("write requires content")?),
                }?;
                out.emit_change(
                    || json!({"op":"write", "path":path, "size":size}),
                    format_args!("write {path} ({size} bytes)"),
                )
            }
            Self::Edit { path, old, new, all, encoding } => {
                let (bytes, diff) = {
                    let bytes = archive.read(path).with_context(|| format!("reading {path}"))?;
                    text::replace(&bytes, encoding.as_deref(), old, new, *all, dry_run)
                        .with_context(|| format!("editing {path}"))?
                };
                let size = write_file(archive, path, &bytes[..])?;
                if let Some(diff) = diff {
                    return out.emit_change(
                        || json!({"op":"edit", "path":path, "size":size, "diff":diff}),
                        format_args!("edit {path}\n{}", diff.trim_end_matches('\n')),
                    );
                }
                out.emit_change(
                    || json!({"op":"edit", "path":path, "size":size}),
                    format_args!("edit {path} ({size} bytes)"),
                )
            }
            Self::Rm { paths } => {
                ensure!(!paths.is_empty(), "rm requires at least one path");
                for path in paths {
                    let entries = tree(archive, path)?;
                    remove(archive, &entries)?;
                    out.emit_change(|| json!({"op":"rm", "path":path}), format_args!("rm {path}"))?;
                }
                Ok(())
            }
            Self::Cp { source, dest } | Self::Mv { source, dest } => {
                let entries = tree(archive, source)?;
                copy(archive, &entries, source, dest)?;
                let op = if matches!(self, Self::Mv { source: _, dest: _ }) {
                    remove(archive, &entries)?;
                    "mv"
                } else {
                    "cp"
                };
                out.emit_change(
                    || json!({"op":op, "source":source, "dest":dest}),
                    format_args!("{op} {source} -> {dest}"),
                )
            }
            Self::Import { source, path } => import(archive, source, path, out),
        }
    }
}

fn write_file(archive: &mut Writable, path: &PathArg, mut input: impl Read) -> Result<u64> {
    let mut file = archive.create_file_truncate(path).with_context(|| format!("opening {path}"))?;
    let size = io::copy(&mut input, &mut file).with_context(|| format!("writing {path}"))?;
    file.flush().with_context(|| format!("flushing {path}"))?;
    Ok(size)
}

struct Entry {
    path: PathArg,
    children: Option<ChainOffset>,
}

fn tree(archive: &Writable, source: &PathArg) -> Result<Vec<Entry>> {
    let index = archive.chain_index();
    let root = ChainIndex::PK2_ROOT_CHAIN_OFFSET;
    ensure!(source.as_ref() != "/", "cannot remove, move or copy the archive root");
    let (_, _, entry) = index
        .resolve_path_to_entry_and_parent(root, &source.as_ref()[1..])
        .with_context(|| format!("opening {source}"))?;
    let mut entries = vec![Entry { path: source.clone(), children: entry.children() }];
    let mut visited = HashSet::new();
    let mut next = 0;
    while next < entries.len() {
        let parent = next;
        next += 1;
        let Some(chain) = entries[parent].children else { continue };
        ensure!(
            chain != root && visited.insert(chain),
            "repeated directory chain at {}",
            entries[parent].path
        );
        let chain = index.get(chain).context("missing directory chain")?;
        for child in chain.entries() {
            let Some(name) = child.name() else { continue };
            if child.backlink().is_some() {
                continue;
            }
            let path = entries[parent].path.join(name)?;
            entries.push(Entry { path, children: child.children() });
        }
    }
    Ok(entries)
}

fn remove(archive: &mut Writable, entries: &[Entry]) -> Result<()> {
    for Entry { path, children } in entries.iter().rev() {
        match children {
            Some(_) => archive.delete_dir(path),
            None => archive.delete_file(path),
        }
        .with_context(|| format!("removing {path}"))?;
    }
    Ok(())
}

fn copy(archive: &mut Writable, entries: &[Entry], source: &PathArg, dest: &PathArg) -> Result<()> {
    let prefix = source.as_ref().len();
    ensure!(
        !dest.as_ref().split_at_checked(prefix).is_some_and(|(base, rest)| {
            base.eq_ignore_ascii_case(source.as_ref()) && rest.starts_with('/')
        }),
        "destination {dest} is inside {source}"
    );
    ensure!(
        dest.as_ref() != "/" && archive.open_root_dir().open(&dest.as_ref()[1..]).is_err(),
        "destination already exists: {dest}"
    );
    let mut bytes = Vec::new();
    for Entry { path, children } in entries {
        let target = format!("{dest}{}", &path.as_ref()[prefix..]);
        if children.is_some() {
            archive.create_dir(&target).with_context(|| format!("creating {target}"))?;
            continue;
        }
        let mut file = archive.open_file(path)?;
        let created = file.create_time();
        let modified = file.modify_time();
        bytes.clear();
        file.read_to_end(&mut bytes).with_context(|| format!("reading {path}"))?;
        let mut file =
            archive.create_file(&target).with_context(|| format!("creating {target}"))?;
        if let Some(time) = created {
            file.set_create_time(time);
        }
        if let Some(time) = modified {
            file.set_modify_time(time);
        }
        file.write_all(&bytes).with_context(|| format!("writing {target}"))?;
        file.flush().with_context(|| format!("flushing {target}"))?;
    }
    Ok(())
}

/// Import a host tree at an exact archive path, including empty directories.
pub(crate) fn import(
    archive: &mut Writable,
    source: &Path,
    dest: &PathArg,
    out: &mut Output,
) -> Result<()> {
    let source = source.components().collect::<PathBuf>();
    let mut pending = vec![(source, dest.clone())];
    while let Some((host, path)) = pending.pop() {
        let metadata =
            fs::symlink_metadata(&host).with_context(|| format!("reading {}", host.display()))?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            ensure!(
                metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                "refusing reparse point: {}",
                host.display()
            );
        }
        if metadata.is_file() {
            if out.is_work_file(&host)? {
                ensure!(&path != dest, "cannot import the archive being written");
                continue;
            }
            ensure!(
                metadata.len() <= u64::from(u32::MAX),
                "file too large for PK2: {}",
                host.display()
            );
            let file =
                fs::File::open(&host).with_context(|| format!("opening {}", host.display()))?;
            let size = write_file(archive, &path, file)?;
            out.emit_change(
                || json!({"op":"import", "source":host.to_string_lossy(), "path":path, "type":"file", "size":size}),
                format_args!("import {} -> {path} ({size} bytes)", host.display()),
            )?;
            continue;
        }
        ensure!(metadata.is_dir(), "refusing link or special file: {}", host.display());
        let mut names = HashSet::new();
        for child in fs::read_dir(&host).with_context(|| format!("listing {}", host.display()))? {
            let child = child?;
            let name = child.file_name();
            let name = name.to_str().context("host filename is not valid UTF-8")?;
            ensure!(
                names.insert(name.to_ascii_lowercase()),
                "case-insensitive name collision: {}",
                child.path().display()
            );
            pending.push((child.path(), path.join(name)?));
        }
        if archive.open_directory(&path).is_err() {
            archive.create_dir(&path).with_context(|| format!("creating {path}"))?;
        }
        out.emit_change(
            || json!({"op":"import", "source":host.to_string_lossy(), "path":path, "type":"directory"}),
            format_args!("import {} -> {path}", host.display()),
        )?;
    }
    Ok(())
}
