use std::collections::VecDeque;
use std::fmt::Write;
use std::io::{self, Read, Seek};

use anyhow::{Context, Result, anyhow, ensure};
use encoding_rs::{DecoderResult, Encoding, UTF_8, UTF_16BE, UTF_16LE};
use globset::GlobSet;
use pk2_sync::sync::readonly::{DirEntry, File};
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::json;
use similar::TextDiff;

use crate::{Archive, OperationError, Output, PathArg, inspect};

/// Commands for reading or searching file contents.
#[derive(Debug, clap::Subcommand, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Text {
    /// Show numbered lines. Detect UTF-8/UTF-16 BOMs, otherwise assume UTF-8.
    Read {
        path: PathArg,
        /// Inclusive one-based range, e.g. 1:5.
        #[arg(long, value_parser = parse_lines, value_name = "START:END", conflicts_with = "tail")]
        lines: Option<[usize; 2]>,
        /// Show only the last N lines.
        #[arg(long, value_name = "N")]
        tail: Option<usize>,
        /// Text encoding label, e.g. utf-16le or euc-kr.
        #[arg(long)]
        encoding: Option<String>,
    },
    /// Stream exact bytes to stdout (not available in batch or structured output).
    Cat {
        path: PathArg,
        /// Zero-based byte offset.
        #[arg(long, default_value_t = 0)]
        #[serde(default)]
        offset: u64,
        /// Maximum bytes to copy, default through EOF.
        #[arg(long)]
        length: Option<u64>,
    },
    /// Inspect bytes as hexadecimal and printable ASCII.
    Hex {
        path: PathArg,
        /// Zero-based byte offset.
        #[arg(long, default_value_t = 0)]
        #[serde(default)]
        offset: u64,
        /// Maximum bytes to display, default through EOF.
        #[arg(long)]
        length: Option<u64>,
    },
    /// Search lines recursively, skipping binary or undecodable content.
    Grep {
        /// Regular expression, or literal with -F.
        pattern: String,
        /// Files and directories to search, default /.
        #[serde(default, alias = "path", deserialize_with = "crate::one_or_many")]
        paths: Vec<PathArg>,
        /// Restrict archive paths to these globs, e.g. '**/*.txt'. Repeatable.
        #[arg(short, long)]
        #[serde(default, alias = "globs", deserialize_with = "crate::one_or_many")]
        glob: Vec<String>,
        /// Match a literal string instead of a regular expression.
        #[arg(short = 'F', long)]
        #[serde(default)]
        fixed_strings: bool,
        /// Include N lines before and after each match.
        #[arg(short = 'C', long, default_value_t = 0, value_name = "N")]
        #[serde(default)]
        context: usize,
        /// Print only paths with matches.
        #[arg(short = 'l', long, conflicts_with = "count")]
        #[serde(default)]
        files_with_matches: bool,
        /// Print the number of matching lines in each matching file.
        #[arg(short = 'c', long)]
        #[serde(default)]
        count: bool,
        /// Ignore case when matching the pattern.
        #[arg(short = 'i', long)]
        #[serde(default)]
        ignore_case: bool,
        /// Text encoding label for files without a BOM.
        #[arg(long)]
        encoding: Option<String>,
    },
}

fn parse_lines(value: &str) -> Result<[usize; 2]> {
    let (start, end) = value.split_once(':').context("expected START:END")?;
    Ok([start.parse()?, end.parse()?])
}

impl Text {
    /// Execute against an already opened archive.
    pub fn run(&self, archive: &Archive, out: &mut Output) -> Result<()> {
        match self {
            Self::Read { path, lines, tail, encoding } => {
                ensure!(lines.is_none() || tail.is_none(), "cannot combine lines and tail");
                let [start, end] = lines.unwrap_or([1, usize::MAX]);
                ensure!(start > 0 && start <= end, "expected 1 <= START <= END");
                let file = archive.open_file(path).with_context(|| format!("opening {path}"))?;
                let encoding = parse_encoding(encoding.as_deref())?;
                let mut pending = VecDeque::new();
                let mut emit = |number: usize, line: &str| -> Result<bool> {
                    if out.full() {
                        return Ok(false);
                    }
                    out.emit_sized(
                        path.as_ref().len().saturating_add(line.len()),
                        || json!({"path": path.as_ref(), "line": number, "text": line}),
                        format_args!("{number}\t{line}"),
                    )?;
                    Ok(!out.truncated())
                };
                scan(file, encoding, false, |number, line| {
                    if let Some(tail) = tail {
                        if *tail == 0 {
                            return Ok(false);
                        }
                        remember(&mut pending, *tail, number, line);
                        return Ok(true);
                    }
                    if number < start {
                        return Ok(true);
                    }
                    Ok(emit(number, line)? && number < end)
                })
                .with_context(|| format!("reading {path}"))?;
                for (number, line) in pending {
                    if !emit(number, &line)? {
                        break;
                    }
                }
                Ok(())
            }
            Self::Cat { path, offset, length } | Self::Hex { path, offset, length } => {
                let mut file =
                    archive.open_file(path).with_context(|| format!("opening {path}"))?;
                let remaining =
                    u64::from(file.size()).checked_sub(*offset).context("offset beyond EOF")?;
                let length = length.unwrap_or(remaining).min(remaining);
                file.seek(io::SeekFrom::Start(*offset))?;
                if matches!(self, Self::Cat { .. }) {
                    let copied = io::copy(&mut file.take(length), out.raw()?)?;
                    ensure!(copied == length, "unexpected EOF reading {path}");
                    return Ok(());
                }
                hex(file, path, *offset, length, out)
            }
            Self::Grep {
                pattern,
                paths,
                glob,
                fixed_strings,
                context,
                files_with_matches,
                count,
                ignore_case,
                encoding,
            } => {
                ensure!(
                    !(*files_with_matches && *count),
                    "cannot combine files_with_matches and count"
                );
                let escaped;
                let pattern = if *fixed_strings {
                    escaped = regex::escape(pattern);
                    &escaped
                } else {
                    pattern
                };
                let search = Search {
                    regex: RegexBuilder::new(pattern).case_insensitive(*ignore_case).build()?,
                    globs: inspect::globs(glob)?,
                    encoding: parse_encoding(encoding.as_deref())?,
                    context: *context,
                    mode: if *files_with_matches {
                        Mode::Files
                    } else if *count {
                        Mode::Count
                    } else {
                        Mode::Lines
                    },
                };
                if paths.is_empty() {
                    search.walk(
                        &PathArg::default(),
                        DirEntry::Directory(archive.open_root_dir()),
                        out,
                    )?;
                }
                for path in paths {
                    let entry = if path.as_ref() == "/" {
                        DirEntry::Directory(archive.open_root_dir())
                    } else {
                        archive.open_root_dir().open(&path.as_ref()[1..])?
                    };
                    if !search.walk(path, entry, out)? {
                        break;
                    }
                }
                Ok(())
            }
        }
    }
}

fn hex(file: File<'_>, path: &PathArg, offset: u64, length: u64, out: &mut Output) -> Result<()> {
    let mut file = io::BufReader::new(file.take(length));
    let end = offset + length;
    let mut buf = [0; 16];
    let mut hex = String::with_capacity(48);
    let mut ascii = String::with_capacity(16);
    for offset in (offset..end).step_by(16) {
        if out.full() {
            break;
        }
        let bytes = &mut buf[..(end - offset).min(16) as usize];
        file.read_exact(bytes)?;
        hex.clear();
        ascii.clear();
        for &byte in bytes.iter() {
            write!(hex, "{byte:02x} ")?;
            ascii.push(if (32..=126).contains(&byte) { char::from(byte) } else { '.' });
        }
        let hex = hex.trim_end();
        out.emit(
            || json!({"path": path.as_ref(), "offset": offset, "hex": hex, "ascii": ascii}),
            format_args!("{offset:08x}  {hex:47}  |{ascii}|"),
        )?;
    }
    Ok(())
}

enum Mode {
    Lines,
    Files,
    Count,
}

struct Search {
    regex: Regex,
    globs: GlobSet,
    encoding: Option<&'static Encoding>,
    context: usize,
    mode: Mode,
}

impl Search {
    fn walk(&self, path: &PathArg, entry: DirEntry<'_>, out: &mut Output) -> Result<bool> {
        match entry {
            DirEntry::Directory(dir) => {
                for child in dir.entries() {
                    let name = match child {
                        DirEntry::Directory(dir) if dir.is_backlink() => continue,
                        DirEntry::Directory(dir) => dir.name(),
                        DirEntry::File(file) => file.name(),
                    };
                    if !self.walk(&path.join(name)?, child, out)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            DirEntry::File(file) => {
                if !self.globs.is_empty() && !self.globs.is_match(path.as_ref()) {
                    return Ok(true);
                }
                self.search(path, file, out).with_context(|| format!("searching {path}"))
            }
        }
    }

    fn search(&self, path: &PathArg, file: File<'_>, out: &mut Output) -> Result<bool> {
        let mut pending = VecDeque::new();
        let mut through = 0;
        let mut count = 0usize;
        let mut more = true;
        scan(file, self.encoding, true, |number, line| {
            let matched = self.regex.is_match(line);
            if matched {
                count += 1;
            }
            match self.mode {
                Mode::Files => return Ok(!matched),
                Mode::Count => return Ok(true),
                Mode::Lines => {}
            }
            if !matched && number > through {
                remember(&mut pending, self.context, number, line);
                return Ok(true);
            }
            if matched {
                through = number.saturating_add(self.context);
            }
            let mut emit = |number: usize, line: &str, matched: bool| -> Result<bool> {
                if out.full() {
                    more = false;
                    return Ok(false);
                }
                let sep = if matched { ':' } else { '-' };
                out.emit_sized(
                    path.as_ref().len().saturating_add(line.len()),
                    || json!({"path": path.as_ref(), "line": number, "text": line, "matched": matched}),
                    format_args!("{path}{sep}{number}{sep}{line}"),
                )?;
                more = !out.truncated();
                Ok(more)
            };
            for (number, line) in pending.drain(..) {
                if !emit(number, &line, false)? {
                    return Ok(false);
                }
            }
            emit(number, line, matched)
        })?;
        if count == 0 || matches!(self.mode, Mode::Lines) {
            return Ok(more);
        }
        if out.full() {
            return Ok(false);
        }
        match self.mode {
            Mode::Files => out.emit(|| json!({"path": path.as_ref()}), path)?,
            Mode::Count => out.emit(
                || json!({"path": path.as_ref(), "count": count}),
                format_args!("{path}:{count}"),
            )?,
            Mode::Lines => unreachable!(),
        }
        Ok(!out.truncated())
    }
}

fn remember(pending: &mut VecDeque<(usize, String)>, limit: usize, number: usize, line: &str) {
    if limit == 0 {
        return;
    }
    let mut buffer =
        if pending.len() == limit { pending.pop_front().unwrap().1 } else { String::new() };
    buffer.clear();
    buffer.push_str(line);
    pending.push_back((number, buffer));
}

fn parse_encoding(label: Option<&str>) -> Result<Option<&'static Encoding>> {
    label
        .map(|label| {
            Encoding::for_label_no_replacement(label.as_bytes())
                .with_context(|| format!("unknown encoding: {label}"))
                .context(OperationError::Encoding)
        })
        .transpose()
}

fn detect(bytes: &[u8], encoding: Option<&'static Encoding>) -> Result<(&'static Encoding, usize)> {
    let Some((bom, len)) = Encoding::for_bom(bytes) else {
        return Ok((encoding.unwrap_or(UTF_8), 0));
    };
    if encoding.is_some_and(|encoding| encoding != bom) {
        return Err(
            anyhow!("encoding conflicts with {} BOM", bom.name()).context(OperationError::Encoding)
        );
    }
    Ok((bom, len))
}

fn scan(
    mut file: File<'_>,
    encoding: Option<&'static Encoding>,
    skip_binary: bool,
    mut visit: impl FnMut(usize, &str) -> Result<bool>,
) -> Result<()> {
    let mut remaining = file.size() as usize;
    let mut input = [0; 8192];
    let mut decoder = None;
    let mut text = String::new();
    let mut number = 1;
    while remaining > 0 {
        let chunk = &mut input[..remaining.min(8192)];
        file.read_exact(chunk)?;
        remaining -= chunk.len();
        let mut bytes = &chunk[..];
        if decoder.is_none() {
            let (encoding, skip) = match (skip_binary, Encoding::for_bom(bytes)) {
                (true, Some(bom)) => bom,
                (true, None) | (false, _) => detect(bytes, encoding)?,
            };
            decoder = Some(encoding.new_decoder_without_bom_handling());
            bytes = &bytes[skip..];
        }
        let decoder = decoder.as_mut().unwrap();
        let previous = text.len();
        text.reserve(decoder.max_utf8_buffer_length_without_replacement(bytes.len()).unwrap());
        let (result, _) =
            decoder.decode_to_string_without_replacement(bytes, &mut text, remaining == 0);
        match result {
            DecoderResult::InputEmpty => {}
            DecoderResult::Malformed(..) if skip_binary => return Ok(()),
            DecoderResult::Malformed(..) => {
                return Err(anyhow!(
                    "invalid {} data; specify --encoding",
                    decoder.encoding().name()
                )
                .context(OperationError::Encoding));
            }
            DecoderResult::OutputFull => unreachable!(),
        }
        if skip_binary && text[previous..].contains('\0') {
            return Ok(());
        }
        let mut consumed = 0;
        for (index, _) in text[previous..].match_indices('\n') {
            let line = &text[consumed..previous + index];
            if !visit(number, line.strip_suffix('\r').unwrap_or(line))? {
                return Ok(());
            }
            number += 1;
            consumed = previous + index + 1;
        }
        text.drain(..consumed);
    }
    if !text.is_empty() {
        visit(number, &text)?;
    }
    Ok(())
}

/// Replace an exact match, preserving byte order, BOM, encoding and line endings.
pub(crate) fn replace(
    bytes: &[u8],
    encoding: Option<&str>,
    old: &str,
    new: &str,
    all: bool,
    preview: bool,
) -> Result<(Vec<u8>, Option<String>)> {
    ensure!(!old.is_empty(), "old text cannot be empty");
    let (encoding, skip) = detect(bytes, parse_encoding(encoding)?)?;
    let (bom, bytes) = bytes.split_at(skip);
    let text = encoding
        .decode_without_bom_handling_and_without_replacement(bytes)
        .with_context(|| format!("invalid {} data", encoding.name()))
        .context(OperationError::Encoding)?;
    let first =
        text.find(old).context("old text not found").context(OperationError::AmbiguousEdit)?;
    if !all && text.rfind(old) != Some(first) {
        return Err(anyhow!("ambiguous match; use --all to replace every occurrence")
            .context(OperationError::AmbiguousEdit));
    }
    let normalized;
    let new = if new.contains('\n')
        && let Some((line, _)) = text.split_once('\n')
    {
        normalized = if line.ends_with('\r') {
            new.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            new.replace("\r\n", "\n")
        };
        normalized.as_str()
    } else {
        new
    };
    let changed = text.replace(old, new);
    let mut output = bom.to_vec();
    if encoding == UTF_16LE || encoding == UTF_16BE {
        output.reserve(bytes.len());
        for unit in changed.encode_utf16() {
            let pair = if encoding == UTF_16LE { unit.to_le_bytes() } else { unit.to_be_bytes() };
            output.extend_from_slice(&pair);
        }
    } else if encoding == UTF_8 {
        output.extend_from_slice(changed.as_bytes());
    } else {
        let (original, _, errors) = encoding.encode(&text);
        if errors || original.as_ref() != bytes {
            return Err(anyhow!("original bytes do not round-trip through {}", encoding.name())
                .context(OperationError::Encoding));
        }
        let (encoded, _, errors) = encoding.encode(&changed);
        if errors
            || encoding.decode_without_bom_handling_and_without_replacement(&encoded).as_deref()
                != Some(changed.as_str())
        {
            return Err(anyhow!(
                "replacement cannot be represented losslessly in {}",
                encoding.name()
            )
            .context(OperationError::Encoding));
        }
        output.extend_from_slice(&encoded);
    }
    let diff = preview.then(|| {
        TextDiff::from_lines(text.as_ref(), changed.as_str())
            .unified_diff()
            .header("before", "after")
            .to_string()
    });
    Ok((output, diff))
}

#[cfg(test)]
mod tests {
    use crate::{OperationError, text::replace};

    #[test]
    fn edit_preserves_utf16_bom_and_crlf() {
        let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<_>>();
        let input = utf16("\u{feff}one\r\ntwo\r\n");
        let (bytes, diff) = replace(&input, None, "two", "三\n四", false, true).unwrap();
        assert_eq!(bytes, utf16("\u{feff}one\r\n三\r\n四\r\n"));
        assert!(diff.unwrap().contains("-two\r\n+三\r\n+四\r\n"));
    }

    #[test]
    fn overlapping_matches_are_ambiguous() {
        let error = replace(b"aaa", None, "aa", "b", false, false).unwrap_err();
        assert_eq!(error.downcast_ref(), Some(&OperationError::AmbiguousEdit));
    }

    #[test]
    fn reject_lossy_encoding() {
        let error = replace(b"a", Some("windows-1252"), "a", "한", false, false).unwrap_err();
        assert_eq!(error.downcast_ref(), Some(&OperationError::Encoding));
        let error = replace(b"a\xff", None, "a", "b", false, false).unwrap_err();
        assert_eq!(error.downcast_ref(), Some(&OperationError::Encoding));
    }
}
