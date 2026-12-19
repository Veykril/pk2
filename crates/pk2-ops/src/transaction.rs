use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Seek};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Args;
use pk2_sync::PageAligned;
use same_file::Handle;
use serde_json::json;
use tempfile::NamedTempFile;

use crate::modify::{self, Modify};
use crate::{OpenArchive, Output, PathArg, Writable, inspect, transfer};

/// Publication options for a one-shot archive change.
#[derive(Args)]
pub struct Policy {
    /// Preview changes on a temporary copy without publishing it.
    #[arg(long, global = true, conflicts_with = "in_place")]
    dry_run: bool,
    /// Publish to a new archive instead of replacing the original.
    #[arg(long, global = true, conflicts_with_all = ["in_place", "backup"])]
    output: Option<PathBuf>,
    /// Modify directly without rollback (not for create or repack).
    #[arg(long, global = true)]
    in_place: bool,
    /// Save the original as ARCHIVE.bak; never overwrite a backup.
    #[arg(long, global = true)]
    backup: bool,
}

/// An archive transaction requested by a standalone command.
pub enum Change {
    /// Create an archive from a host directory.
    Create(PathBuf),
    /// Repack the archive, optionally with a different key.
    Repack(Option<String>),
    /// Apply changes in order.
    Modify(Vec<Modify>),
}

pub(crate) fn sibling(dest: &Path) -> Result<NamedTempFile> {
    let parent = dest.parent().context("missing archive filename")?;
    Ok(NamedTempFile::new_in(parent)?)
}

fn backup(path: &Path, source: &mut File) -> Result<()> {
    let mut name = OsString::from(path);
    name.push(".bak");
    let dest = Path::new(&name);
    let mut copy = sibling(dest)?;
    source.rewind()?;
    io::copy(source, &mut copy)?;
    copy.as_file().sync_all()?;
    copy.persist_noclobber(dest).with_context(|| format!("cannot create {}", dest.display()))?;
    Ok(())
}

pub(crate) fn modify(
    file: &File,
    key: &str,
    ops: &[Modify],
    out: &mut Output,
    dry: bool,
) -> Result<()> {
    modify_with_input(file, key, ops, out, dry, None)
}

fn modify_with_input(
    file: &File,
    key: &str,
    ops: &[Modify],
    out: &mut Output,
    dry: bool,
    mut input: Option<&mut dyn io::Read>,
) -> Result<()> {
    let mut archive = Writable::open_in(PageAligned::new(file.try_clone()?)?, key)?;
    for (index, op) in ops.iter().enumerate() {
        match &mut input {
            Some(input) => op.run_with_input(&mut archive, out, dry, Some(&mut **input)),
            None => op.run(&mut archive, out, dry),
        }
        .with_context(|| format!("operation {}", index + 1))?;
    }
    Ok(())
}

pub(crate) fn verify(file: &File, reader: File, key: &str) -> Result<OpenArchive> {
    file.sync_all()?;
    let opened = OpenArchive::from_file(reader, key)?;
    inspect::verify(&opened.archive, opened.size).context("checking modified archive")?;
    Ok(opened)
}

impl Policy {
    /// Reject write options on commands that do not modify the archive.
    pub fn read_only(&self) -> Result<()> {
        ensure!(
            !self.dry_run && self.output.is_none() && !self.in_place && !self.backup,
            "archive write options require a mutation"
        );
        Ok(())
    }

    /// Apply the requested change with this publication policy.
    ///
    /// `input` supplies bytes for `Write` operations without inline content.
    pub fn execute(
        &self,
        path: &Path,
        key: &str,
        change: Change,
        out: &mut Output,
        input: &mut dyn io::Read,
    ) -> Result<()> {
        let dest = self.output.as_deref().unwrap_or(path);
        let create = matches!(change, Change::Create(_));
        let new = create || self.output.is_some();
        ensure!(
            !create || (self.output.is_none() && !self.backup),
            "create takes the destination as ARCHIVE and cannot back up an existing file"
        );
        ensure!(!new || !dest.try_exists()?, "{} already exists", dest.display());
        if self.dry_run {
            out.emit_change(|| json!({"dry_run":true}), "Dry run: changes will not be saved")?;
        }
        if self.in_place {
            let Change::Modify(ops) = change else {
                anyhow::bail!("--in-place requires a file mutation")
            };
            let mut file = OpenOptions::new().read(true).write(true).open(path)?;
            file.try_lock().context("cannot lock archive for writing")?;
            if self.backup {
                backup(path, &mut file)?;
            }
            out.work_file = Some(Handle::from_file(file.try_clone()?)?);
            modify_with_input(&file, key, &ops, out, false, Some(input))?;
            verify(&file, file.try_clone()?, key)?;
            return Ok(());
        }
        let mut source = if create {
            None
        } else {
            let file = File::open(path)?;
            if !new && !self.dry_run {
                ensure!(!path.is_symlink(), "refusing to replace an archive symlink");
                ensure!(!file.metadata()?.permissions().readonly(), "archive is read-only");
                file.try_lock().context("cannot lock archive for replacement")?;
            }
            Some(file)
        };
        let mut work = sibling(dest)?;
        out.work_file = Some(Handle::from_file(work.as_file().try_clone()?)?);
        let mut output_key = key;
        match &change {
            Change::Create(dir) => {
                ensure!(dir.is_dir(), "{} is not a directory", dir.display());
                let mut target = Writable::create_new_in(PageAligned::new(work.reopen()?)?, key)?;
                modify::import(&mut target, dir, &PathArg::default(), out)?;
                out.emit_change(
                    || json!({"create":dest}),
                    format_args!("create {}", dest.display()),
                )?;
            }
            Change::Repack(new_key) => {
                let file = source.as_ref().context("missing repack source")?;
                let opened = OpenArchive::from_file(file.try_clone()?, key)?;
                opened.archive.chain_index().check_block_links()?;
                output_key = new_key.as_deref().unwrap_or(if opened.encrypted { key } else { "" });
                let mut target =
                    Writable::create_new_in(PageAligned::new(work.reopen()?)?, output_key)?;
                transfer::repack(&opened.archive, &mut target)?;
                out.emit_change(
                    || json!({"repack":dest}),
                    format_args!("repack {}", dest.display()),
                )?;
            }
            Change::Modify(ops) => {
                io::copy(source.as_mut().context("missing source archive")?, &mut work)?;
                modify_with_input(work.as_file(), key, ops, out, self.dry_run, Some(input))?;
            }
        }
        out.work_file = None;
        verify(work.as_file(), work.reopen()?, output_key)?;
        if self.dry_run {
            return Ok(());
        }
        if new {
            work.persist_noclobber(dest)?;
        } else {
            let mut source = source.context("missing original archive")?;
            ensure!(
                Handle::from_file(source.try_clone()?)? == Handle::from_path(path)?,
                "archive changed during operation"
            );
            work.as_file().set_permissions(source.metadata()?.permissions())?;
            if self.backup {
                backup(path, &mut source)?;
            }
            #[cfg(windows)]
            drop(source);
            work.persist(dest)?;
        }
        Ok(())
    }
}
