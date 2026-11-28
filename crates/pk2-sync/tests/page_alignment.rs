//! Tests that archives wrapped in [`PageAligned`] stay padded to the 4096 byte pages the Silkroad
//! client reads them in.

use std::io::{Cursor, Write};

use pk2_sync::sync::Pk2;
use pk2_sync::{PK2_PAGE_SIZE, PageAligned};

const PAGE_SIZE: usize = PK2_PAGE_SIZE as usize;

type Archive<'a> = Pk2<PageAligned<&'a mut Cursor<Vec<u8>>>>;

fn create(buf: &mut Cursor<Vec<u8>>) -> Archive<'_> {
    Pk2::create_new_in(PageAligned::new(buf).unwrap(), "test").unwrap()
}

fn open(buf: &mut Cursor<Vec<u8>>) -> Archive<'_> {
    Pk2::open_in(PageAligned::new(buf).unwrap(), "test").unwrap()
}

fn write_file(archive: &mut Archive<'_>, path: &str, data: &[u8]) {
    archive.create_file(path).unwrap().write_all(data).unwrap();
}

fn assert_aligned(buf: &Cursor<Vec<u8>>) {
    let len = buf.get_ref().len();
    assert_eq!(len % PAGE_SIZE, 0, "archive length {len} is not page aligned");
}

#[test]
fn new_archive_is_page_aligned() {
    let mut buf = Cursor::new(Vec::new());
    drop(create(&mut buf));
    assert_eq!(buf.get_ref().len(), PAGE_SIZE);
}

#[test]
fn appended_files_are_page_aligned() {
    let mut buf = Cursor::new(Vec::new());
    let mut archive = create(&mut buf);
    write_file(&mut archive, "/a.txt", b"hello");
    write_file(&mut archive, "/dir/sub/b.txt", &[0xAB; 5000]);
    write_file(&mut archive, "/dir/c.txt", &[0xCD; 3]);

    assert_eq!(archive.read("/a.txt").unwrap(), b"hello");
    assert_eq!(archive.read("/dir/sub/b.txt").unwrap(), [0xAB; 5000]);
    assert_eq!(archive.read("/dir/c.txt").unwrap(), [0xCD; 3]);
    drop(archive);
    assert_aligned(&buf);
}

#[test]
fn growing_a_file_keeps_page_alignment() {
    let mut buf = Cursor::new(Vec::new());
    let mut archive = create(&mut buf);
    write_file(&mut archive, "/a.txt", b"small");
    archive.create_file_truncate("/a.txt").unwrap().write_all(&[1; 10_000]).unwrap();

    assert_eq!(archive.read("/a.txt").unwrap(), [1; 10_000]);
    drop(archive);
    assert_aligned(&buf);
}

#[test]
fn padding_is_reused_by_later_appends() {
    let mut buf = Cursor::new(Vec::new());
    let mut archive = create(&mut buf);
    for i in 0..10 {
        write_file(&mut archive, &format!("/{i}.txt"), &[i; 100]);
    }
    for i in 0..10 {
        assert_eq!(archive.read(format!("/{i}.txt")).unwrap(), [i; 100]);
    }
    drop(archive);
    // header (256) + root block (2560) + 10 * 100 bytes of data fit into a single page, padding
    // after every append instead would take up 11 pages
    assert_eq!(buf.get_ref().len(), PAGE_SIZE);
}

#[test]
fn reopened_archive_stays_page_aligned() {
    let mut buf = Cursor::new(Vec::new());
    let mut archive = create(&mut buf);
    write_file(&mut archive, "/a.txt", b"first");
    drop(archive);
    assert_aligned(&buf);

    let mut archive = open(&mut buf);
    write_file(&mut archive, "/b.txt", b"second");
    assert_eq!(archive.read("/a.txt").unwrap(), b"first");
    assert_eq!(archive.read("/b.txt").unwrap(), b"second");
    drop(archive);
    assert_aligned(&buf);
}

#[test]
fn writing_to_unaligned_archive_pads_it() {
    // simulate an archive written without padding
    let mut archive = Pk2::create_new_in_memory("test").unwrap();
    archive.create_file("/a.txt").unwrap().write_all(b"first").unwrap();
    let mut buf = Cursor::new(Vec::from(archive));
    assert_ne!(buf.get_ref().len() % PAGE_SIZE, 0);

    let mut archive = open(&mut buf);
    write_file(&mut archive, "/b.txt", b"second");
    assert_eq!(archive.read("/a.txt").unwrap(), b"first");
    assert_eq!(archive.read("/b.txt").unwrap(), b"second");
    drop(archive);
    assert_aligned(&buf);
}
