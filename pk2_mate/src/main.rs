mod batch;
mod inspect;
mod modify;
mod output;
mod path;
mod text;
mod transaction;
mod transfer;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use pk2::header::PackHeader;
use pk2_sync::ReadOnly;
use pk2_sync::sync::{Pk2 as Writable, readonly::Pk2 as Archive};
use serde::{Deserialize, Deserializer};

use crate::inspect::Inspect;
use crate::modify::Modify;
use crate::output::{Format, Output};
use crate::path::PathArg;
use crate::text::Text;
use crate::transaction::{Change, Policy};
use crate::transfer::Transfer;

#[derive(Parser)]
#[command(version, about = "Inspect and modify a PK2 archive. Archive paths start with /.")]
struct Cli {
    /// Archive on the host filesystem.
    archive: PathBuf,
    /// Archive key. Use an empty key to create an unencrypted archive.
    #[arg(
        short,
        long,
        global = true,
        env = "PK2_KEY",
        hide_env_values = true,
        default_value = "169841"
    )]
    key: String,
    /// Write one JSON object with records and a truncation flag.
    #[arg(long, global = true, conflicts_with = "jsonl")]
    json: bool,
    /// Stream one JSON object per line.
    #[arg(long, global = true)]
    jsonl: bool,
    /// Maximum number of output records (does not limit changes).
    #[arg(long, global = true)]
    limit: Option<usize>,
    #[command(flatten)]
    policy: Policy,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Inspect(Inspect),
    #[command(flatten)]
    Text(Text),
    #[command(flatten)]
    Transfer(Transfer),
    #[command(flatten)]
    Modify(Modify),
    /// Create a new archive from a local directory.
    Create { directory: PathBuf },
    /// Compact the archive, optionally changing its key.
    Repack {
        #[arg(long)]
        output_key: Option<String>,
    },
    /// Apply a JSON array of mutations together. Use - for stdin.
    Apply { manifest: PathBuf },
    /// Run read-only JSON Lines requests from stdin, sharing one index.
    Batch,
}

struct OpenArchive {
    archive: Archive,
    encrypted: bool,
    size: u64,
}

impl OpenArchive {
    fn open(path: &Path, key: &str) -> Result<Self> {
        Self::from_file(File::open(path)?, key)
    }

    fn from_file(mut file: File, key: &str) -> Result<Self> {
        let size = file.metadata()?.len();
        let mut header = [0; PackHeader::PACK_HEADER_LEN];
        file.read_exact(&mut header)?;
        let encrypted = PackHeader::parse(&header).encrypted;
        let archive = Archive::open_in(ReadOnly(file), key)?;
        Ok(Self { archive, encrypted, size })
    }
}

fn one_or_many<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Items<T> {
        One(T),
        Many(Vec<T>),
    }
    match Items::deserialize(deserializer)? {
        Items::One(item) => Ok(vec![item]),
        Items::Many(items) => Ok(items),
    }
}

fn run(cli: Cli) -> Result<()> {
    let Cli { archive, key, json, jsonl, limit, policy, command } = cli;
    let format = if json {
        Format::Json
    } else if jsonl {
        Format::JsonLines
    } else {
        Format::Text
    };
    let mut out = Output::new(format, limit);
    let change = match command {
        Command::Create { directory } => Change::Create(directory),
        Command::Repack { output_key } => Change::Repack(output_key),
        Command::Modify(op) => Change::Modify(vec![op]),
        Command::Apply { manifest } => Change::Modify(batch::manifest(&manifest)?),
        Command::Batch => {
            policy.read_only()?;
            ensure!(!json, "batch always uses JSON Lines");
            return batch::run(&OpenArchive::open(&archive, &key)?, limit);
        }
        Command::Inspect(op) => {
            policy.read_only()?;
            let opened = OpenArchive::open(&archive, &key)?;
            op.run(&opened.archive, &mut out, opened.encrypted, opened.size)?;
            return out.finish();
        }
        Command::Text(op) => {
            policy.read_only()?;
            op.run(&Archive::open_readonly(archive, key)?, &mut out)?;
            return out.finish();
        }
        Command::Transfer(op) => {
            policy.read_only()?;
            op.run(&Archive::open_readonly(archive, &key)?, &mut out, &key)?;
            return out.finish();
        }
    };
    policy.execute(&archive, &key, change, &mut out)?;
    out.finish()
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let path = cli.archive.display().to_string();
    match run(cli).with_context(|| path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
