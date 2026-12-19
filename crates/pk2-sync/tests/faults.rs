use std::cell::Cell;
use std::io;

use pk2::header::PackHeader;
use pk2_sync::sync::Pk2;

const CHUNK: usize = 7;
const PATH: &str = "/file.txt";
const PAYLOAD: &[u8] = b"payload longer than one stream chunk";

#[derive(Clone, Copy)]
enum Fault {
    Read(io::ErrorKind),
    Write(io::ErrorKind),
    Seek,
    Flush,
    StorageFullAfter(usize),
}

struct Stream<'a> {
    cursor: io::Cursor<Vec<u8>>,
    fault: &'a Cell<Option<Fault>>,
}

impl<'a> Stream<'a> {
    fn new(bytes: Vec<u8>, fault: &'a Cell<Option<Fault>>) -> Self {
        Self { cursor: io::Cursor::new(bytes), fault }
    }

    fn fail<T>(&self, kind: io::ErrorKind) -> io::Result<T> {
        if kind == io::ErrorKind::Interrupted {
            self.fault.set(None);
        }
        Err(kind.into())
    }
}

impl io::Read for Stream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(Fault::Read(kind)) = self.fault.get() {
            return self.fail(kind);
        }
        let len = buf.len().min(CHUNK);
        io::Read::read(&mut self.cursor, &mut buf[..len])
    }
}

impl io::Write for Stream<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = buf.len().min(CHUNK);
        if let Some(Fault::Write(kind)) = self.fault.get() {
            return self.fail(kind);
        }
        if let Some(Fault::StorageFullAfter(remaining)) = self.fault.get() {
            if remaining == 0 && len != 0 {
                return Err(io::ErrorKind::StorageFull.into());
            }
            let written = io::Write::write(&mut self.cursor, &buf[..len.min(remaining)])?;
            self.fault.set(Some(Fault::StorageFullAfter(remaining - written)));
            return Ok(written);
        }
        io::Write::write(&mut self.cursor, &buf[..len])
    }

    fn flush(&mut self) -> io::Result<()> {
        if matches!(self.fault.get(), Some(Fault::Flush)) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        io::Write::flush(&mut self.cursor)
    }
}

impl io::Seek for Stream<'_> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        if matches!(self.fault.get(), Some(Fault::Seek)) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        io::Seek::seek(&mut self.cursor, pos)
    }
}

fn assert_error<T>(result: io::Result<T>, expected: io::ErrorKind) {
    let Err(error) = result else { panic!("expected {expected:?}") };
    assert_eq!(error.kind(), expected, "{error}");
}

fn archive_bytes() -> Vec<u8> {
    let mut archive = Pk2::create_new_in_memory("").unwrap();
    let mut file = archive.create_file(PATH).unwrap();
    io::Write::write_all(&mut file, PAYLOAD).unwrap();
    io::Write::flush(&mut file).unwrap();
    drop(file);
    archive.into()
}

#[test]
fn short_and_interrupted_io_round_trips() {
    let fault = Cell::new(Some(Fault::Write(io::ErrorKind::Interrupted)));
    let mut stream = Stream::new(Vec::new(), &fault);
    let mut archive = Pk2::create_new_in(&mut stream, "").unwrap();
    let mut file = archive.create_file(PATH).unwrap();
    io::Write::write_all(&mut file, PAYLOAD).unwrap();
    fault.set(Some(Fault::Write(io::ErrorKind::Interrupted)));
    io::Write::flush(&mut file).unwrap();
    drop(file);
    drop(archive);

    fault.set(Some(Fault::Read(io::ErrorKind::Interrupted)));
    let archive = Pk2::open_in(&mut stream, "").unwrap();
    fault.set(Some(Fault::Read(io::ErrorKind::Interrupted)));
    assert_eq!(archive.read(PATH).unwrap(), PAYLOAD);
}

#[test]
fn opening_requires_complete_metadata() {
    let bytes = Vec::from(Pk2::create_new_in_memory("").unwrap());
    let fault = Cell::new(None);
    for len in [PackHeader::PACK_HEADER_LEN - 1, bytes.len() - 1] {
        let stream = Stream::new(bytes[..len].to_vec(), &fault);
        assert_error(Pk2::open_in(stream, ""), io::ErrorKind::UnexpectedEof);
    }
}

#[test]
fn reading_requires_the_full_payload() {
    let mut bytes = archive_bytes();
    bytes.truncate(bytes.len() - 1);
    let fault = Cell::new(None);
    let archive = Pk2::open_in(Stream::new(bytes, &fault), "").unwrap();
    assert_error(archive.read(PATH), io::ErrorKind::UnexpectedEof);
}

#[test]
fn seek_and_read_errors_reach_open_and_read() {
    for (failure, kind) in [
        (Fault::Seek, io::ErrorKind::Unsupported),
        (Fault::Read(io::ErrorKind::ConnectionReset), io::ErrorKind::ConnectionReset),
    ] {
        let fault = Cell::new(Some(failure));
        let mut stream = Stream::new(archive_bytes(), &fault);
        assert_error(Pk2::open_in(&mut stream, ""), kind);
        fault.set(None);
        let archive = Pk2::open_in(&mut stream, "").unwrap();
        fault.set(Some(failure));
        assert_error(archive.read(PATH), kind);
    }
}

#[test]
fn failed_reads_do_not_append_unread_bytes() {
    let fault = Cell::new(None);
    let archive = Pk2::open_in(Stream::new(archive_bytes(), &fault), "").unwrap();
    let mut dest = b"prefix".to_vec();
    let mut file = archive.open_file(PATH).unwrap();
    fault.set(Some(Fault::Read(io::ErrorKind::ConnectionReset)));
    assert_error(io::Read::read_to_end(&mut file, &mut dest), io::ErrorKind::ConnectionReset);
    assert_eq!(dest, b"prefix");
    fault.set(None);
    io::Read::read_to_end(&mut file, &mut dest).unwrap();
    assert_eq!(&dest[6..], PAYLOAD);
}

#[test]
fn retrying_a_write_after_a_failed_read_preserves_untouched_bytes() {
    let fault = Cell::new(None);
    let mut archive = Pk2::open_in(Stream::new(archive_bytes(), &fault), "").unwrap();
    let mut file = archive.open_file_mut(PATH).unwrap();
    io::Seek::seek(&mut file, io::SeekFrom::Start(2)).unwrap();
    fault.set(Some(Fault::Read(io::ErrorKind::ConnectionReset)));
    assert_error(io::Write::write(&mut file, b"!"), io::ErrorKind::ConnectionReset);
    fault.set(None);
    io::Write::write_all(&mut file, b"!").unwrap();
    io::Write::flush(&mut file).unwrap();
    drop(file);
    let mut expected = PAYLOAD.to_vec();
    expected[2] = b'!';
    assert_eq!(archive.read(PATH).unwrap(), expected);
}

#[test]
fn creation_propagates_write_failures() {
    for (failure, kind) in [
        (Fault::Write(io::ErrorKind::PermissionDenied), io::ErrorKind::PermissionDenied),
        (Fault::StorageFullAfter(PackHeader::PACK_HEADER_LEN + 3), io::ErrorKind::StorageFull),
    ] {
        let fault = Cell::new(Some(failure));
        assert_error(Pk2::create_new_in(Stream::new(Vec::new(), &fault), ""), kind);
    }
}

#[test]
fn file_flush_propagates_stream_failures() {
    for (failure, kind) in [
        (Fault::Seek, io::ErrorKind::Unsupported),
        (Fault::StorageFullAfter(3), io::ErrorKind::StorageFull),
        (Fault::StorageFullAfter(PAYLOAD.len() + 3), io::ErrorKind::StorageFull),
        (Fault::Flush, io::ErrorKind::BrokenPipe),
    ] {
        let fault = Cell::new(None);
        let mut archive = Pk2::create_new_in(Stream::new(Vec::new(), &fault), "").unwrap();
        let mut file = archive.create_file(PATH).unwrap();
        io::Write::write_all(&mut file, PAYLOAD).unwrap();
        fault.set(Some(failure));
        assert_error(io::Write::flush(&mut file), kind);
    }
}
