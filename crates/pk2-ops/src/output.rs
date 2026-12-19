use std::fmt::Display;
use std::io;
use std::path::Path;

use anyhow::{Result, bail};
use same_file::Handle;
use serde::Serialize;
use serde_json::Value;

/// The selected output records and whether another record was omitted.
#[derive(Default, Serialize)]
pub struct Response {
    /// Records included in this response, in operation order.
    pub records: Vec<Value>,
    /// At least one record could not fit the requested page.
    pub truncated: bool,
}

enum Sink {
    Records,
    Text(Box<dyn io::Write>),
    JsonLines(Box<dyn io::Write>),
}

/// A record sink that can stream to a caller-supplied writer or collect a page.
pub struct Output {
    sink: Sink,
    skip: usize,
    remaining: usize,
    bytes: Option<usize>,
    response: Response,
    pub(crate) work_file: Option<Handle>,
}

impl Output {
    fn new(sink: Sink, limit: Option<usize>) -> Self {
        Self {
            sink,
            skip: 0,
            remaining: limit.unwrap_or(usize::MAX),
            bytes: None,
            response: Response::default(),
            work_file: None,
        }
    }

    /// Collect structured records with an optional count limit and no byte limit.
    pub fn records(limit: Option<usize>) -> Self {
        Self::new(Sink::Records, limit)
    }

    /// Stream one human-readable record per line to a writer.
    pub fn text(writer: impl io::Write + 'static, limit: Option<usize>) -> Self {
        Self::new(Sink::Text(Box::new(writer)), limit)
    }

    /// Stream one JSON record per line to a writer.
    pub fn json_lines(writer: impl io::Write + 'static, limit: Option<usize>) -> Self {
        Self::new(Sink::JsonLines(Box::new(writer)), limit)
    }

    /// Collect records after `skip`, bounded by count and compact JSON bytes.
    ///
    /// The budget includes the response envelope. A budget smaller than the
    /// empty envelope cannot fit any records.
    pub fn page(skip: usize, limit: usize, bytes: usize) -> Self {
        let mut out = Self::records(Some(limit));
        out.skip = skip;
        out.bytes = Some(bytes.saturating_sub(br#"{"records":[],"truncated":false}"#.len()));
        out
    }

    pub(crate) fn is_work_file(&self, path: &Path) -> Result<bool> {
        let Some(work) = &self.work_file else { return Ok(false) };
        #[cfg(windows)]
        let work = &Handle::from_file(work.as_file().try_clone()?)?;
        Ok(work == &Handle::from_path(path)?)
    }

    pub(crate) fn structured(&self) -> bool {
        !matches!(self.sink, Sink::Text(_))
    }

    pub(crate) fn raw(&mut self) -> Result<&mut dyn io::Write> {
        match &mut self.sink {
            Sink::Text(writer) => Ok(writer.as_mut()),
            Sink::Records | Sink::JsonLines(_) => bail!("raw output requires text mode"),
        }
    }

    pub(crate) fn truncated(&self) -> bool {
        self.response.truncated
    }

    /// Check whether to stop at a pending record because a limit has been reached.
    pub fn full(&mut self) -> bool {
        self.response.truncated |= self.skip == 0 && self.remaining == 0;
        self.response.truncated
    }

    /// Emit one query record, constructing its JSON value only if needed.
    pub fn emit(&mut self, value: impl FnOnce() -> Value, text: impl Display) -> Result<()> {
        self.emit_sized(0, value, text)
    }

    pub(crate) fn emit_sized(
        &mut self,
        minimum_bytes: usize,
        value: impl FnOnce() -> Value,
        text: impl Display,
    ) -> Result<()> {
        self.emit_record(value, text, minimum_bytes, true)
    }

    pub(crate) fn emit_change(
        &mut self,
        value: impl FnOnce() -> Value,
        text: impl Display,
    ) -> Result<()> {
        self.emit_record(value, text, 0, false)
    }

    fn emit_record(
        &mut self,
        value: impl FnOnce() -> Value,
        text: impl Display,
        minimum_bytes: usize,
        require_first: bool,
    ) -> Result<()> {
        if self.skip != 0 {
            self.skip -= 1;
            return Ok(());
        }
        if self.full() {
            return Ok(());
        }
        match &mut self.sink {
            Sink::Text(writer) => writeln!(writer.as_mut(), "{text}")?,
            Sink::JsonLines(writer) => writeln!(writer.as_mut(), "{}", value())?,
            Sink::Records => {
                let value = match &mut self.bytes {
                    None => value(),
                    Some(bytes) => {
                        let first = self.response.records.is_empty();
                        let comma = usize::from(!first);
                        let mut budget = Budget(bytes.saturating_sub(comma));
                        let Some(value) = (minimum_bytes <= budget.0)
                            .then(value)
                            .filter(|value| serde_json::to_writer(&mut budget, value).is_ok())
                        else {
                            if first && require_first {
                                bail!(
                                    "one record exceeds the response byte budget; narrow the query or select another offset"
                                );
                            }
                            self.response.truncated = true;
                            return Ok(());
                        };
                        *bytes = budget.0;
                        value
                    }
                };
                self.response.records.push(value);
            }
        }
        self.remaining -= 1;
        Ok(())
    }

    /// Flush a streaming writer; collected pages have nothing to flush.
    pub fn flush(&mut self) -> Result<()> {
        match &mut self.sink {
            Sink::Text(writer) | Sink::JsonLines(writer) => writer.flush()?,
            Sink::Records => {}
        }
        Ok(())
    }

    /// Consume the sink and return the collected records and truncation flag.
    pub fn response(self) -> Response {
        self.response
    }
}

struct Budget(usize);

impl io::Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let Some(remaining) = self.0.checked_sub(bytes.len()) else {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        };
        self.0 = remaining;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use pk2_sync::PageAligned;
    use serde_json::json;

    use crate::{Modify, Output, Response, Writable};

    #[test]
    fn pages_return_the_longest_prefix_within_both_limits() {
        let records = [json!("a"), json!("한"), json!("\n"), json!(42)];
        for skip in 0..=records.len() {
            let tail = &records[skip..];
            for limit in 1..=records.len() {
                for bytes in 32..=56 {
                    let mut page = Output::page(skip, limit, bytes);
                    let result =
                        records.iter().try_for_each(|record| page.emit(|| record.clone(), ""));
                    let count = (1..=limit.min(tail.len()))
                        .take_while(|&n| {
                            serde_json::to_vec(&json!({"records":&tail[..n],"truncated":false}))
                                .unwrap()
                                .len()
                                <= bytes
                        })
                        .count();
                    if count == 0 && !tail.is_empty() {
                        assert!(result.is_err());
                        continue;
                    }
                    result.unwrap();
                    let Response { records, truncated } = page.response();
                    assert_eq!(records, tail[..count]);
                    assert_eq!(truncated, count != tail.len());
                }
            }
        }
    }

    #[test]
    fn escaped_record_is_deferred_to_the_next_page() {
        let records = [json!("skipped"), json!("fits"), json!("\n\n\n\n")];
        let bytes = serde_json::to_vec(&Response {
            records: vec![records[1].clone(), records[2].clone()],
            truncated: false,
        })
        .unwrap()
        .len()
            - 1;

        let mut page = Output::page(1, 10, bytes);
        for record in &records {
            page.emit(|| record.clone(), "").unwrap();
        }
        let Response { records: first, truncated } = page.response();
        assert_eq!(first, records[1..2]);
        assert!(truncated);

        let mut page = Output::page(2, 10, bytes);
        for record in &records {
            page.emit(|| record.clone(), "").unwrap();
        }
        let Response { records: second, truncated } = page.response();
        assert_eq!(second, records[2..]);
        assert!(!truncated);
    }

    #[test]
    fn oversized_query_record_fails_without_losing_mutations() {
        let bytes = 48;
        let mut page = Output::page(0, 10, bytes);
        let error = page.emit(|| json!("oversized record payload"), "").unwrap_err();
        assert!(error.to_string().contains("one record exceeds the response byte budget"));

        let file = tempfile::tempfile().unwrap();
        let mut archive = Writable::create_new_in(PageAligned::new(file).unwrap(), "").unwrap();
        archive.create_file("/a").unwrap();
        archive.create_file("/b").unwrap();
        let op = Modify::Rm { paths: vec!["/a".parse().unwrap(), "/b".parse().unwrap()] };
        let mut out = Output::page(0, 10, bytes);
        op.run(&mut archive, &mut out, false).unwrap();
        assert!(archive.open_file("/a").is_err());
        assert!(archive.open_file("/b").is_err());
        let Response { records, truncated } = out.response();
        assert!(records.is_empty());
        assert!(truncated);
    }
}
