use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use pk2_sync::sync::readonly::{DirEntry, Directory, File};
use serde::Deserialize;
use serde_json::json;
use tempfile::NamedTempFile;

use crate::{Archive, Output, PathArg, Writable};

/// Operations that copy or compare archive contents.
#[derive(Debug, Subcommand, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Transfer {
    /// Extract one file by name, one directory's contents, or multiple entries by full path.
    Extract {
        #[arg(required = true)]
        #[serde(alias = "path", deserialize_with = "crate::one_or_many")]
        paths: Vec<PathArg>,
        /// Destination directory. Existing files are never replaced.
        #[arg(long, value_name = "DIR")]
        to: PathBuf,
        /// Maximum subdirectory depth per selection (0 copies immediate files only).
        #[arg(long)]
        depth: Option<usize>,
        /// Restore file modification times when available.
        #[arg(long)]
        #[serde(default)]
        write_time: bool,
    },
    /// Show entries added, removed or modified in another archive, ignoring timestamps.
    Diff {
        other: PathBuf,
        /// Key for the other archive (defaults to the current archive's key).
        #[arg(long)]
        other_key: Option<String>,
    },
}

impl Transfer {
    /// Execute against the current read-only archive.
    pub fn run(&self, archive: &Archive, out: &mut Output, key: &str) -> Result<()> {
        match self {
            Self::Extract { paths, to, depth, write_time } => {
                ensure!(!paths.is_empty(), "extract requires at least one path");
                ensure!(!to.as_os_str().is_empty(), "empty extraction destination");
                for path in paths {
                    let entry = match archive.open_directory(path) {
                        Ok(dir) => DirEntry::Directory(dir),
                        Err(_) => DirEntry::File(
                            archive.open_file(path).with_context(|| format!("opening {path}"))?,
                        ),
                    };
                    let mut dest = to.clone();
                    if paths.len() > 1 {
                        for name in path.as_ref().split('/').skip(1).filter(|s| !s.is_empty()) {
                            push_name(&mut dest, name)?;
                        }
                    } else if let DirEntry::File(file) = entry {
                        push_name(&mut dest, file.name())?;
                    }
                    match entry {
                        DirEntry::File(file) => {
                            prepare_dir(dest.parent().context("missing extraction directory")?)?;
                            extract_file(file, path, &dest, *write_time, out)?;
                        }
                        DirEntry::Directory(dir) => {
                            prepare_dir(&dest)?;
                            for item in descendants(path.clone(), dir, *depth) {
                                let (child, entry) = item?;
                                let mut target = dest.clone();
                                let relative = &child.as_ref()[path.as_ref().len()..];
                                for name in relative.trim_start_matches('/').split('/') {
                                    push_name(&mut target, name)?;
                                }
                                match entry {
                                    DirEntry::Directory(_) => ensure_dir(&target)?,
                                    DirEntry::File(file) => {
                                        extract_file(file, &child, &target, *write_time, out)?;
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(())
            }
            Self::Diff { other, other_key } => {
                ensure!(!other.as_os_str().is_empty(), "empty comparison archive path");
                let other = Archive::open_readonly(other, other_key.as_deref().unwrap_or(key))
                    .with_context(|| format!("opening {}", other.display()))?;
                diff(archive, &other, out)
            }
        }
    }
}

fn descendants<'a>(
    root: PathArg,
    dir: Directory<'a>,
    depth: Option<usize>,
) -> impl Iterator<Item = Result<(PathArg, DirEntry<'a>)>> {
    let mut stack = vec![(root, dir.entries())];
    let mut visited = HashSet::new();
    std::iter::from_fn(move || {
        loop {
            let (parent, entries) = stack.last_mut()?;
            let Some(entry) = entries.next() else {
                stack.pop();
                continue;
            };
            let name = match entry {
                DirEntry::File(file) => file.name(),
                DirEntry::Directory(dir) if dir.is_backlink() => continue,
                DirEntry::Directory(dir) => dir.name(),
            };
            let path = match parent.join(name) {
                Ok(path) => path,
                Err(error) => return Some(Err(error)),
            };
            if let DirEntry::Directory(dir) = entry {
                if depth.is_some_and(|max| stack.len() > max) {
                    continue;
                }
                if !visited.insert(name.as_ptr()) {
                    return Some(Err(anyhow::anyhow!("directory cycle at {path}")));
                }
                stack.push((path.clone(), dir.entries()));
            }
            return Some(Ok((path, entry)));
        }
    })
}

fn push_name(dest: &mut PathBuf, name: &str) -> Result<()> {
    ensure!(
        !matches!(name, "" | "." | "..")
            && !name.contains(['/', '\\', ':', '\0'])
            && !name.ends_with(['.', ' ']),
        "unsafe extraction name {name:?}"
    );
    #[cfg(windows)]
    {
        let stem = name.split('.').next().unwrap().trim_end().to_ascii_uppercase();
        ensure!(
            !name.contains(['<', '>', '"', '|', '?', '*'])
                && !name.contains(char::is_control)
                && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
                && !stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).is_some_and(
                    |n| matches!(
                        n,
                        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                ),
            "invalid Windows extraction name {name:?}"
        );
    }
    dest.push(name);
    Ok(())
}

fn prepare_dir(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        if matches!(component, Component::Normal(_) | Component::ParentDir) {
            ensure_dir(&current)?;
        }
    }
    Ok(())
}

fn ensure_dir(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).with_context(|| format!("creating {}", path.display())),
    }
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("checking {}", path.display()))?;
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };
    #[cfg(not(windows))]
    let linked = metadata.is_symlink();
    ensure!(metadata.is_dir() && !linked, "not a safe directory: {}", path.display());
    Ok(())
}

fn copy(file: &mut File<'_>, target: &mut impl Write) -> Result<()> {
    let size = u64::from(file.size());
    ensure!(io::copy(file, target)? == size, "incomplete archive file");
    target.flush()?;
    Ok(())
}

fn extract_file(
    mut file: File<'_>,
    path: &PathArg,
    dest: &Path,
    write_time: bool,
    out: &mut Output,
) -> Result<()> {
    let mut temp = NamedTempFile::new_in(dest.parent().context("missing destination directory")?)?;
    copy(&mut file, &mut temp).with_context(|| format!("extracting {path}"))?;
    if write_time && let Some(time) = file.modify_time() {
        temp.as_file().set_modified(time)?;
    }
    temp.persist_noclobber(dest).with_context(|| format!("creating {}", dest.display()))?;
    out.emit_change(
        || json!({"path":path,"to":dest.to_string_lossy(),"size":file.size()}),
        format_args!("{path}\t{}", dest.display()),
    )
}

/// Copy the complete archive tree to an empty target, preserving entry times.
pub(crate) fn repack(source: &Archive, target: &mut Writable) -> Result<()> {
    for item in descendants(PathArg::default(), source.open_root_dir(), None) {
        let (path, entry) = item?;
        match entry {
            DirEntry::Directory(dir) => {
                target.create_dir(&path)?;
                target.copy_directory_times(&path, &dir)?;
            }
            DirEntry::File(mut file) => {
                let mut dest = target.create_file(&path)?;
                dest.copy_file_times(&file);
                copy(&mut file, &mut dest).with_context(|| format!("repacking {path}"))?;
            }
        }
    }
    Ok(())
}

fn same_content(mut left: File<'_>, mut right: File<'_>) -> io::Result<bool> {
    if left.size() != right.size() {
        return Ok(false);
    }
    let mut remaining = left.size() as usize;
    let mut a = [0; 16384];
    let mut b = [0; 16384];
    while remaining > 0 {
        let len = remaining.min(a.len());
        left.read_exact(&mut a[..len])?;
        right.read_exact(&mut b[..len])?;
        if a[..len] != b[..len] {
            return Ok(false);
        }
        remaining -= len;
    }
    Ok(true)
}

fn entry_type(entry: DirEntry<'_>) -> &'static str {
    match entry {
        DirEntry::File(_) => "file",
        DirEntry::Directory(_) => "directory",
    }
}

pub(crate) fn diff(archive: &Archive, other: &Archive, out: &mut Output) -> Result<()> {
    let mut before = BTreeMap::new();
    for item in descendants(PathArg::default(), archive.open_root_dir(), None) {
        let (path, entry) = item?;
        ensure!(before.insert(path, entry).is_none(), "duplicate archive path");
    }
    for item in descendants(PathArg::default(), other.open_root_dir(), None) {
        let (path, entry) = item?;
        let prior = before.remove(&path);
        let change = match (prior, entry) {
            (None, _) => "added",
            (Some(DirEntry::Directory(_)), DirEntry::Directory(_)) => continue,
            (Some(DirEntry::File(a)), DirEntry::File(b)) => {
                if same_content(a, b).with_context(|| format!("comparing {path}"))? {
                    continue;
                }
                "modified"
            }
            (Some(DirEntry::Directory(_)), DirEntry::File(_))
            | (Some(DirEntry::File(_)), DirEntry::Directory(_)) => "type-changed",
        };
        if out.full() {
            return Ok(());
        }
        out.emit(
            || json!({"path":path,"change":change,"before":prior.map(entry_type),"after":entry_type(entry)}),
            format_args!("{change}\t{path}"),
        )?;
        if out.truncated() {
            return Ok(());
        }
    }
    for (path, entry) in before {
        if out.full() {
            break;
        }
        out.emit(
            || json!({"path":path,"change":"removed","before":entry_type(entry),"after":null}),
            format_args!("removed\t{path}"),
        )?;
    }
    Ok(())
}
