//! An io wrapper that keeps the wrapped stream padded to whole pages.

use std::io::{self, Read, Seek, SeekFrom, Write};

/// The size of the pages the Silkroad client reads archives in.
pub const PK2_PAGE_SIZE: u64 = 4096;

/// An io wrapper that keeps the length of the wrapped stream a multiple of [`PK2_PAGE_SIZE`].
///
/// The Silkroad client's `GFXFileManager.dll` reads archives in 4096-byte pages and fails any read
/// that touches a trailing partial page, which can silently corrupt or crash on files stored near
/// the end of the archive. Wrap the stream of an archive in this type before opening or creating
/// it to keep it readable by the client. [`Pk2::create_new`](crate::Pk2::create_new) and
/// [`Pk2::open`](crate::Pk2::open) do this automatically, for other streams wrap them yourself:
///
/// ```
/// # fn main() -> std::io::Result<()> {
/// use std::io::Cursor;
///
/// use pk2_sync::PageAligned;
/// use pk2_sync::sync::Pk2;
///
/// let mut buf = Cursor::new(Vec::new());
/// let archive = Pk2::create_new_in(PageAligned::new(&mut buf)?, "169841")?;
/// drop(archive);
/// assert_eq!(buf.get_ref().len() % 4096, 0);
/// # Ok(())
/// # }
/// ```
///
/// Writes that extend the stream are followed by zeroes up to the next page boundary. The padding
/// is not visible through this wrapper: reads stop and [`SeekFrom::End`] seeks relative to the end
/// of the written data, so later appends are written into the padding instead of after it.
///
/// When wrapping an existing stream, its whole current length counts as written data, so any
/// padding left over from previous sessions is kept and only padding added through this wrapper
/// gets reused.
#[derive(Debug)]
pub struct PageAligned<S> {
    inner: S,
    /// The current position in the stream.
    pos: u64,
    /// The end of the written data, the length of the stream as seen through this wrapper.
    len: u64,
    /// The actual length of the wrapped stream, including padding.
    padded_len: u64,
}

impl<S: Seek> PageAligned<S> {
    /// Wraps the given stream, treating its current length as the end of its data.
    ///
    /// The stream is not padded until the first write that extends it.
    pub fn new(mut inner: S) -> io::Result<Self> {
        let len = inner.seek(SeekFrom::End(0))?;
        inner.seek(SeekFrom::Start(0))?;
        Ok(PageAligned { inner, pos: 0, len, padded_len: len })
    }
}

impl<S> PageAligned<S> {
    /// Returns a reference to the wrapped stream.
    pub fn get_ref(&self) -> &S {
        &self.inner
    }

    /// Unwraps this wrapper, returning the wrapped stream.
    pub fn into_inner(self) -> S {
        self.inner
    }
}

impl<S: Write + Seek> PageAligned<S> {
    /// Pads the wrapped stream with zeroes to the next page boundary past the end of the data.
    fn pad(&mut self) -> io::Result<()> {
        let target = self.len.next_multiple_of(PK2_PAGE_SIZE);
        if self.padded_len < target {
            self.inner.seek(SeekFrom::Start(self.padded_len))?;
            io::copy(&mut io::repeat(0).take(target - self.padded_len), &mut self.inner)?;
            self.padded_len = target;
            self.inner.seek(SeekFrom::Start(self.pos))?;
        }
        Ok(())
    }
}

impl<S: Read> Read for PageAligned<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.len.saturating_sub(self.pos);
        let max = buf.len().min(usize::try_from(remaining).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..max])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl<S: Write + Seek> Write for PageAligned<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.pos += n as u64;
        if self.pos > self.len {
            self.len = self.pos;
            self.padded_len = self.padded_len.max(self.len);
            self.pad()?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<S: Seek> Seek for PageAligned<S> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.len.checked_add_signed(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
        }
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid seek to a negative position")
        })?;
        self.pos = self.inner.seek(SeekFrom::Start(target))?;
        Ok(self.pos)
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn wrap(data: Vec<u8>) -> PageAligned<Cursor<Vec<u8>>> {
        PageAligned::new(Cursor::new(data)).unwrap()
    }

    #[test]
    fn extending_writes_pad_to_page_size() {
        let mut stream = wrap(Vec::new());
        stream.write_all(b"hello").unwrap();
        assert_eq!(stream.seek(SeekFrom::End(0)).unwrap(), 5);
        let data = stream.into_inner().into_inner();
        assert_eq!(data.len(), PK2_PAGE_SIZE as usize);
        assert_eq!(&data[..5], b"hello");
        assert!(data[5..].iter().all(|&b| b == 0));
    }

    #[test]
    fn appends_reuse_padding() {
        let mut stream = wrap(Vec::new());
        stream.write_all(&[1; 100]).unwrap();
        stream.seek(SeekFrom::End(0)).unwrap();
        stream.write_all(&[2; 100]).unwrap();
        let data = stream.into_inner().into_inner();
        assert_eq!(data.len(), PK2_PAGE_SIZE as usize);
        assert_eq!(&data[..100], &[1; 100]);
        assert_eq!(&data[100..200], &[2; 100]);
    }

    #[test]
    fn writes_crossing_pages_pad_to_next_page() {
        let mut stream = wrap(Vec::new());
        stream.write_all(&[1; 5000]).unwrap();
        assert_eq!(stream.into_inner().into_inner().len(), 2 * PK2_PAGE_SIZE as usize);
    }

    #[test]
    fn overwrites_inside_data_do_not_pad() {
        let mut stream = wrap(vec![1; 10]);
        stream.write_all(&[2; 5]).unwrap();
        assert_eq!(stream.into_inner().into_inner(), [2, 2, 2, 2, 2, 1, 1, 1, 1, 1]);
    }

    #[test]
    fn reads_stop_at_end_of_data() {
        let mut stream = wrap(Vec::new());
        stream.write_all(b"hello").unwrap();
        stream.seek(SeekFrom::Start(0)).unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).unwrap();
        assert_eq!(buf, b"hello");
    }

    #[test]
    fn existing_unaligned_stream_is_padded_on_write() {
        let mut stream = wrap(vec![1; 10]);
        stream.seek(SeekFrom::End(0)).unwrap();
        stream.write_all(&[2; 10]).unwrap();
        let data = stream.into_inner().into_inner();
        assert_eq!(data.len(), PK2_PAGE_SIZE as usize);
        assert_eq!(&data[..20], &[[1; 10], [2; 10]].concat()[..]);
    }
}
