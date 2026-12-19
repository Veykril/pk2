mod batch;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use pk2_ops::{Change, Inspect, Modify, OpenArchive, Output, Policy, Text, Transfer};
use pk2_sync::sync::readonly::Pk2 as Archive;
use serde_json::json;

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

fn finish(mut out: Output, json: bool, jsonl: bool) -> Result<()> {
    out.flush()?;
    let response = out.response();
    if json {
        let mut stdout = io::stdout().lock();
        serde_json::to_writer(&mut stdout, &response)?;
        writeln!(stdout)?;
        stdout.flush()?;
    } else if response.truncated {
        if jsonl {
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{}", json!({"truncated": true}))?;
            stdout.flush()?;
        } else {
            eprintln!("output truncated");
        }
    }
    Ok(())
}

fn run(cli: Cli) -> Result<()> {
    let Cli { archive, key, json, jsonl, limit, policy, command } = cli;
    let mut out = if json {
        Output::records(limit)
    } else if jsonl {
        Output::json_lines(io::stdout().lock(), limit)
    } else {
        Output::text(io::stdout().lock(), limit)
    };
    let change = match command {
        Command::Create { directory } => Change::Create(directory),
        Command::Repack { output_key } => Change::Repack(output_key),
        Command::Modify(op) => Change::Modify(vec![op]),
        Command::Apply { manifest } => Change::Modify(batch::manifest(&manifest)?),
        Command::Batch => {
            drop(out);
            policy.read_only()?;
            ensure!(!json, "batch always uses JSON Lines");
            return batch::run(&OpenArchive::open(&archive, &key)?, limit);
        }
        Command::Inspect(op) => {
            policy.read_only()?;
            let opened = OpenArchive::open(&archive, &key)?;
            op.run(&opened.archive, &mut out, opened.encrypted, opened.size)?;
            return finish(out, json, jsonl);
        }
        Command::Text(op) => {
            policy.read_only()?;
            op.run(&Archive::open_readonly(archive, key)?, &mut out)?;
            return finish(out, json, jsonl);
        }
        Command::Transfer(op) => {
            policy.read_only()?;
            op.run(&Archive::open_readonly(archive, &key)?, &mut out, &key)?;
            return finish(out, json, jsonl);
        }
    };
    policy.execute(&archive, &key, change, &mut out, &mut io::stdin().lock())?;
    finish(out, json, jsonl)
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
