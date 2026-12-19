use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use serde_json::{Value, json};

use crate::OpenArchive;
use crate::inspect::Inspect;
use crate::modify::Modify;
use crate::output::{Format, Output, Response};
use crate::text::Text;

pub(crate) fn manifest(path: &Path) -> Result<Vec<Modify>> {
    let ops: Vec<Modify> = if path == Path::new("-") {
        serde_json::from_reader(io::stdin().lock())?
    } else {
        serde_json::from_reader(BufReader::new(
            File::open(path).with_context(|| path.display().to_string())?,
        ))?
    };
    ensure!(!ops.is_empty(), "empty manifest");
    ensure!(!ops.iter().any(Modify::needs_stdin), "write requires content in a manifest");
    Ok(ops)
}

fn request(opened: &OpenArchive, line: &str, limit: Option<usize>) -> Result<Response> {
    let mut request: Value = serde_json::from_str(line)?;
    let object = request.as_object_mut().context("expected a request object")?;
    let limit = match object.remove("limit") {
        Some(value) => {
            let requested = serde_json::from_value::<usize>(value)?;
            Some(limit.map_or(requested, |max| max.min(requested)))
        }
        None => limit,
    };
    let op = object.get("op").and_then(Value::as_str).context("expected string field op")?;
    let mut out = Output::new(Format::Json, limit);
    if Inspect::has_subcommand(op) {
        serde_json::from_value::<Inspect>(request)?.run(
            &opened.archive,
            &mut out,
            opened.encrypted,
            opened.size,
        )?;
    } else if Text::has_subcommand(op) {
        serde_json::from_value::<Text>(request)?.run(&opened.archive, &mut out)?;
    } else {
        bail!("unsupported batch operation {op:?}; use apply for mutations");
    }
    Ok(out.response())
}

pub(crate) fn run(opened: &OpenArchive, limit: Option<usize>) -> Result<()> {
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        match request(opened, &line?, limit) {
            Ok(response) => serde_json::to_writer(&mut stdout, &response)?,
            Err(error) => {
                serde_json::to_writer(&mut stdout, &json!({"error":format!("{error:#}")}))?
            }
        }
        writeln!(stdout)?;
        stdout.flush()?;
    }
    Ok(())
}
