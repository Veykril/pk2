use std::io;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Parser;

#[derive(Parser)]
#[command(version, about = "Serve PK2 archive tools over MCP stdio.")]
pub(crate) struct Config {
    /// Allow opening archives beneath this directory (repeatable, defaults to cwd).
    #[arg(long, default_value = ".", value_parser = root)]
    archive_root: Vec<PathBuf>,
    /// Allow imports and extractions beneath this directory (repeatable, disabled by default).
    #[arg(long, value_parser = root)]
    transfer_root: Vec<PathBuf>,
    /// Disable all archive and host writes.
    #[arg(long)]
    read_only: bool,
    #[arg(skip = std::env::var("PK2_KEY").unwrap_or_else(|_| "169841".into()))]
    pub(crate) key: String,
}

fn root(value: &str) -> Result<PathBuf> {
    let path = Path::new(value).canonicalize()?;
    ensure!(path.is_dir(), "not a directory: {value}");
    Ok(path)
}

fn authorize(path: PathBuf, roots: &[PathBuf]) -> Result<PathBuf> {
    if !roots.iter().any(|root| path.starts_with(root)) {
        return Err(
            io::Error::new(io::ErrorKind::PermissionDenied, "outside configured roots").into()
        );
    }
    Ok(path)
}

impl Config {
    pub(crate) fn writable(&self) -> Result<()> {
        if self.read_only {
            return Err(
                io::Error::new(io::ErrorKind::PermissionDenied, "server is read-only").into()
            );
        }
        Ok(())
    }

    pub(crate) fn archive(&self, path: &Path) -> Result<PathBuf> {
        let path = authorize(path.canonicalize()?, &self.archive_root)?;
        ensure!(path.is_file(), "expected an archive file");
        Ok(path)
    }

    pub(crate) fn import(&self, path: &Path) -> Result<PathBuf> {
        authorize(path.canonicalize()?, &self.transfer_root)
    }

    pub(crate) fn destination(&self, path: &Path) -> Result<PathBuf> {
        ensure!(!path.as_os_str().is_empty(), "empty destination");
        ensure!(
            !path.components().any(|part| part == Component::ParentDir),
            "destination cannot contain .."
        );
        let path = std::env::current_dir()?.join(path);
        for parent in path.ancestors() {
            match parent.canonicalize() {
                Ok(existing) => {
                    let mut dest = authorize(existing, &self.transfer_root)?;
                    for part in path.strip_prefix(parent)?.components() {
                        let Component::Normal(name) = part else {
                            anyhow::bail!("invalid destination component");
                        };
                        #[cfg(windows)]
                        ensure!(
                            !name.to_string_lossy().contains(':'),
                            "invalid destination component"
                        );
                        dest.push(name);
                    }
                    return Ok(dest);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).context("resolving extraction destination"),
            }
        }
        anyhow::bail!("no existing parent for destination")
    }
}
