use std::error::Error;
use std::fmt::{Display, Formatter, Result as FmtResult};
use std::fs::{File, symlink_metadata};
use std::io;
use std::mem;
use std::path::{Path, PathBuf, absolute};
use std::slice::from_ref;
use std::time::SystemTime;

use anyhow::{Context, Result, anyhow, ensure};
use same_file::Handle;
use tempfile::{NamedTempFile, PersistError};

use crate::{Modify, OpenArchive, Output, transaction, transfer};

/// The session's baseline archive has been changed or replaced externally.
#[derive(Debug)]
pub struct StaleArchive;

impl Display for StaleArchive {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.write_str("archive changed outside this session; discard to reload it")
    }
}

impl Error for StaleArchive {}

struct Snapshot {
    identity: Handle,
    size: u64,
    modified: SystemTime,
}

impl Snapshot {
    fn capture(file: &File) -> Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            identity: Handle::from_file(file.try_clone()?)?,
            size: metadata.len(),
            modified: metadata.modified()?,
        })
    }

    fn open_current(&self, path: &Path) -> Result<File> {
        let file = open_file(path)?;
        let metadata = file.metadata()?;
        ensure!(
            self.size == metadata.len()
                && self.modified == metadata.modified()?
                && self.identity == Handle::from_file(file.try_clone()?)?,
            StaleArchive
        );
        Ok(file)
    }
}

struct Original {
    snapshot: Snapshot,
    view: OpenArchive,
}

impl Original {
    fn open(path: &Path, key: &str) -> Result<Self> {
        let file = open_file(path)?;
        let snapshot = Snapshot::capture(&file)?;
        let view = OpenArchive::from_file(file, key);
        snapshot.open_current(path)?;
        Ok(Self { snapshot, view: view? })
    }
}

struct Working {
    view: OpenArchive,
    file: NamedTempFile,
}

enum Pending {
    Clean,
    Ready(Working),
    Poisoned,
}

/// A cached archive and its private, lazily created working copy.
pub struct Session {
    path: PathBuf,
    key: String,
    original: Option<Original>,
    pending: Pending,
}

impl Session {
    /// Open an archive without creating a working copy.
    pub fn open(path: &Path, key: String) -> Result<Self> {
        let path = absolute(path)?;
        let original = Original::open(&path, &key)?;
        Ok(Self { path, key, original: Some(original), pending: Pending::Clean })
    }

    /// Retrieve the cached index for the current archive, including staged changes.
    pub fn view(&self) -> Result<&OpenArchive> {
        match &self.pending {
            Pending::Clean => {
                let original = self.original()?;
                original.snapshot.open_current(&self.path)?;
                Ok(&original.view)
            }
            Pending::Ready(Working { view, file: _ }) => Ok(view),
            Pending::Poisoned => Err(poisoned()),
        }
    }

    /// Stage a mutation. A failed operation invalidates the working copy until discard.
    pub fn modify(&mut self, op: Modify, out: &mut Output) -> Result<()> {
        if matches!(self.pending, Pending::Poisoned) {
            return Err(poisoned());
        }
        let mut source = self.original()?.snapshot.open_current(&self.path)?;
        ensure!(!source.metadata()?.permissions().readonly(), "archive is read-only");
        let file = match mem::replace(&mut self.pending, Pending::Poisoned) {
            Pending::Clean => {
                self.pending = Pending::Clean;
                let file = transaction::sibling(&self.path)?;
                let copied = io::copy(&mut source, &mut file.as_file())?;
                let snapshot = &self.original()?.snapshot;
                ensure!(copied == snapshot.size, StaleArchive);
                snapshot.open_current(&self.path)?;
                self.pending = Pending::Poisoned;
                file
            }
            Pending::Ready(Working { view: _, file }) => file,
            Pending::Poisoned => return Err(poisoned()),
        };
        drop(source);
        let identity = Handle::from_file(file.as_file().try_clone()?)?;
        let previous = out.work_file.replace(identity);
        let result = transaction::modify(file.as_file(), &self.key, from_ref(&op), out, false);
        out.work_file = previous;
        result.context("mutation failed; discard to reload the original archive")?;
        let view = work_reader(&file)
            .and_then(|reader| OpenArchive::from_file(reader, &self.key))
            .context("cannot reload working copy; discard to reload the original archive")?;
        self.pending = Pending::Ready(Working { view, file });
        Ok(())
    }

    /// Compare staged changes with the original archive, ignoring timestamps.
    pub fn diff(&self, out: &mut Output) -> Result<()> {
        let working = match &self.pending {
            Pending::Clean => {
                self.original()?.snapshot.open_current(&self.path)?;
                return Ok(());
            }
            Pending::Ready(Working { view, file: _ }) => view,
            Pending::Poisoned => return Err(poisoned()),
        };
        let original = self.original()?;
        original.snapshot.open_current(&self.path)?;
        let result = transfer::diff(&original.view.archive, &working.archive, out);
        original.snapshot.open_current(&self.path)?;
        result
    }

    /// Verify and atomically replace the original archive with the staged copy.
    pub fn save(&mut self) -> Result<()> {
        let Working { view, file } = match mem::replace(&mut self.pending, Pending::Clean) {
            Pending::Clean => {
                self.original()?.snapshot.open_current(&self.path)?;
                return Ok(());
            }
            Pending::Ready(working) => working,
            Pending::Poisoned => {
                self.pending = Pending::Poisoned;
                return Err(poisoned());
            }
        };
        let (source, snapshot, verified) = match self.prepare_save(&file) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.pending = Pending::Ready(Working { view, file });
                return Err(error);
            }
        };
        #[cfg(windows)]
        {
            self.original = None;
            drop(source);
        }
        match file.persist(&self.path) {
            Ok(file) => drop(file),
            Err(PersistError { error, file }) => {
                self.pending = Pending::Ready(Working { view, file });
                return Err(error).with_context(|| format!("replacing {}", self.path.display()));
            }
        }
        #[cfg(not(windows))]
        drop(source);
        self.original = None;
        let modified = snapshot
            .identity
            .as_file()
            .metadata()
            .and_then(|metadata| metadata.modified())
            .context("archive saved but its new timestamp could not be read")?;
        let snapshot = Snapshot { modified, ..snapshot };
        self.original = Some(Original { snapshot, view: verified });
        Ok(())
    }

    /// Drop any pending changes and reload the archive from its original path.
    pub fn discard(&mut self) -> Result<()> {
        self.pending = Pending::Clean;
        self.original = None;
        self.original = Some(Original::open(&self.path, &self.key)?);
        Ok(())
    }

    /// Whether this session requires an explicit save or discard before closing.
    pub fn dirty(&self) -> bool {
        !matches!(self.pending, Pending::Clean)
    }

    fn original(&self) -> Result<&Original> {
        self.original.as_ref().ok_or_else(|| StaleArchive.into())
    }

    fn prepare_save(&self, work: &NamedTempFile) -> Result<(File, Snapshot, OpenArchive)> {
        let snapshot = &self.original()?.snapshot;
        let source = snapshot.open_current(&self.path)?;
        source.try_lock().context("cannot lock archive for replacement")?;
        let permissions = source.metadata()?.permissions();
        ensure!(!permissions.readonly(), "archive is read-only");
        work.as_file().set_permissions(permissions)?;
        let reader = work_reader(work)?;
        let published = Snapshot::capture(&reader)?;
        let verified = transaction::verify(work.as_file(), reader, &self.key)?;
        work_reader(work)?;
        snapshot.open_current(&self.path)?;
        Ok((source, published, verified))
    }
}

fn open_file(path: &Path) -> Result<File> {
    let metadata = symlink_metadata(path).map_err(stale_if_missing)?;
    ensure!(metadata.is_file(), StaleArchive);
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        ensure!(metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0, StaleArchive);
    }
    File::open(path).map_err(stale_if_missing)
}

fn work_reader(work: &NamedTempFile) -> Result<File> {
    let reader = open_file(work.path()).context("opening archive working copy")?;
    ensure!(
        Handle::from_file(reader.try_clone()?)? == Handle::from_file(work.as_file().try_clone()?)?,
        "archive working copy was replaced"
    );
    Ok(reader)
}

fn stale_if_missing(error: io::Error) -> anyhow::Error {
    if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) {
        return anyhow::Error::new(error).context(StaleArchive);
    }
    error.into()
}

fn poisoned() -> anyhow::Error {
    anyhow!(
        "working copy is invalid after a failed mutation; discard to reload the original archive"
    )
}
