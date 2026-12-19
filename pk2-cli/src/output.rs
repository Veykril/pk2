use std::fmt::Display;
use std::io::{self, Write};
use std::path::Path;

use anyhow::{Result, ensure};
use same_file::Handle;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Format {
    Text,
    Json,
    JsonLines,
}

#[derive(Default, Serialize)]
pub(crate) struct Response {
    records: Vec<Value>,
    truncated: bool,
}

pub(crate) struct Output {
    stdout: io::StdoutLock<'static>,
    format: Format,
    remaining: usize,
    response: Response,
    pub(crate) work_file: Option<Handle>,
}

impl Output {
    pub(crate) fn new(format: Format, limit: Option<usize>) -> Self {
        Self {
            stdout: io::stdout().lock(),
            format,
            remaining: limit.unwrap_or(usize::MAX),
            response: Response::default(),
            work_file: None,
        }
    }

    pub(crate) fn is_work_file(&self, path: &Path) -> Result<bool> {
        let Some(work) = &self.work_file else { return Ok(false) };
        Ok(work == &Handle::from_path(path)?)
    }

    pub(crate) fn structured(&self) -> bool {
        self.format != Format::Text
    }

    pub(crate) fn raw(&mut self) -> Result<&mut dyn Write> {
        ensure!(!self.structured(), "raw output requires text mode");
        Ok(&mut self.stdout)
    }

    pub(crate) fn full(&mut self) -> bool {
        self.response.truncated |= self.remaining == 0;
        self.response.truncated
    }

    pub(crate) fn emit(&mut self, value: Value, text: impl Display) -> Result<()> {
        if self.full() {
            return Ok(());
        }
        self.remaining -= 1;
        match self.format {
            Format::Text => writeln!(self.stdout, "{text}")?,
            Format::Json => self.response.records.push(value),
            Format::JsonLines => writeln!(self.stdout, "{value}")?,
        }
        Ok(())
    }

    pub(crate) fn response(self) -> Response {
        self.response
    }

    pub(crate) fn finish(mut self) -> Result<()> {
        match self.format {
            Format::Json => {
                serde_json::to_writer(&mut self.stdout, &self.response)?;
                writeln!(self.stdout)?;
            }
            Format::JsonLines if self.response.truncated => {
                writeln!(self.stdout, "{}", json!({"truncated": true}))?;
            }
            Format::Text if self.response.truncated => eprintln!("output truncated"),
            Format::Text | Format::JsonLines => {}
        }
        self.stdout.flush()?;
        Ok(())
    }
}
