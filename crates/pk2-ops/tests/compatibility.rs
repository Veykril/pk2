//! Synthetic fixtures: the headers, entries, links, and payloads are hand-authored wire data,
//! not output from the PK2 writer or copied from game archives. The Korean names are literal
//! EUC-KR bytes. The encrypted fixture uses independently generated OpenSSL ciphertext.
//!
//! Set `PK2_CORPUS` to a local `.pk2` file or a directory of `.pk2` files to run the same
//! read-only verification against external archives. `PK2_KEY` defaults to `169841`.

use std::env::{self, VarError};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use pk2_ops::{Inspect, OpenArchive, Output, PathArg};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

const ROOT: usize = 256;
const ENTRY: usize = 128;
const BLOCK: usize = 20 * ENTRY;

fn blank_archive(len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    bytes[..21].copy_from_slice(b"JoyMax File Manager!\n");
    bytes[30..34].copy_from_slice(&[0x02, 0x00, 0x00, 0x01]);
    bytes[35..51].copy_from_slice(b"Joymax Pak File\0");
    directory(&mut bytes, ROOT, 0, b".", ROOT);
    bytes
}

fn entry(bytes: &mut [u8], block: usize, slot: usize) -> &mut [u8] {
    let start = block + slot * ENTRY;
    &mut bytes[start..start + ENTRY]
}

fn directory(bytes: &mut [u8], block: usize, slot: usize, name: &[u8], offset: usize) {
    let entry = entry(bytes, block, slot);
    entry[0] = 1;
    entry[1..1 + name.len()].copy_from_slice(name);
    entry[106..114].copy_from_slice(&(offset as u64).to_le_bytes());
}

fn file(bytes: &mut [u8], block: usize, slot: usize, name: &[u8], offset: usize, data: &[u8]) {
    let entry = entry(bytes, block, slot);
    entry[0] = 2;
    entry[1..1 + name.len()].copy_from_slice(name);
    entry[106..114].copy_from_slice(&(offset as u64).to_le_bytes());
    entry[114..118].copy_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    bytes[offset..offset + data.len()].copy_from_slice(data);
}

fn link(bytes: &mut [u8], block: usize, next: usize) {
    entry(bytes, block, 19)[118..126].copy_from_slice(&(next as u64).to_le_bytes());
}

fn open_fixture(bytes: &[u8], key: &str) -> Result<(TempDir, OpenArchive)> {
    let dir = tempdir()?;
    let path = dir.path().join("fixture.pk2");
    fs::write(&path, bytes)?;
    let archive = OpenArchive::open(&path, key)?;
    Ok((dir, archive))
}

fn inspect(archive: &OpenArchive, command: Inspect) -> Result<Vec<Value>> {
    let mut out = Output::records(None);
    command.run(&archive.archive, &mut out, archive.encrypted, archive.size)?;
    Ok(out.response().records)
}

fn assert_tree(archive: &OpenArchive, expected: &[&str]) -> Result<()> {
    let records = inspect(archive, Inspect::Tree { path: PathArg::default(), depth: None })?;
    let paths: Vec<_> = records.iter().map(|record| record["path"].as_str().unwrap()).collect();
    assert_eq!(paths, expected);
    Ok(())
}

fn assert_verified(archive: &OpenArchive, files: u64) -> Result<()> {
    assert_eq!(inspect(archive, Inspect::Verify {})?, [json!({"verified": true, "files": files})]);
    Ok(())
}

fn assert_payload(archive: &OpenArchive, path: &str, expected: &[u8]) -> Result<()> {
    let mut contents = Vec::new();
    io::Read::read_to_end(&mut archive.archive.open_file(path)?, &mut contents)?;
    assert_eq!(contents, expected, "{path}");
    Ok(())
}

#[test]
fn empty_root() -> Result<()> {
    let (_dir, archive) = open_fixture(&blank_archive(ROOT + BLOCK), "")?;
    assert_eq!(
        inspect(&archive, Inspect::Info {})?,
        [
            json!({"encrypted": false, "archive_size": 2816, "files": 0, "directories": 0, "size": 0})
        ]
    );
    assert_tree(&archive, &["/"])?;
    assert_verified(&archive, 0)
}

#[test]
fn fragmented_chain_with_backward_continuation() -> Result<()> {
    const MIDDLE: usize = 3457;
    const LAST: usize = 8195;
    let mut bytes = blank_archive(LAST + BLOCK + 4);
    file(&mut bytes, ROOT, 19, b"Zeta.dat", 2901, b"one");
    file(&mut bytes, LAST, 4, b"alpha.dat", 6203, b"\x00\xff");
    file(&mut bytes, MIDDLE, 17, b"middle.dat", LAST + BLOCK, b"tail");
    link(&mut bytes, ROOT, LAST);
    link(&mut bytes, LAST, MIDDLE);

    let (_dir, archive) = open_fixture(&bytes, "")?;
    assert_tree(&archive, &["/", "/alpha.dat", "/middle.dat", "/Zeta.dat"])?;
    assert_payload(&archive, "/zeta.dat", b"one")?;
    assert_payload(&archive, "/alpha.dat", b"\x00\xff")?;
    assert_payload(&archive, "/middle.dat", b"tail")?;
    assert_verified(&archive, 3)
}

#[test]
fn korean_names_decode_for_listing_and_lookup() -> Result<()> {
    const CHILD: usize = ROOT + BLOCK;
    const DATA: usize = CHILD + BLOCK;
    let mut bytes = blank_archive(DATA + 4);
    directory(&mut bytes, ROOT, 1, b"\xc7\xd1\xb1\xdb", CHILD);
    directory(&mut bytes, CHILD, 0, b".", CHILD);
    directory(&mut bytes, CHILD, 1, b"..", ROOT);
    file(&mut bytes, CHILD, 2, b"\xc6\xc4\xc0\xcf.txt", DATA, b"text");

    let (_dir, archive) = open_fixture(&bytes, "")?;
    assert_tree(&archive, &["/", "/한글", "/한글/파일.txt"])?;
    assert_payload(&archive, "/한글/파일.txt", b"text")?;
    assert_verified(&archive, 1)
}

#[test]
fn legacy_backlinks_and_unused_bytes_are_not_entries() -> Result<()> {
    const CHILD: usize = ROOT + BLOCK;
    const DATA: usize = CHILD + BLOCK;
    let mut bytes = blank_archive(DATA + 5);
    bytes[51..ROOT].fill(0xa5);
    directory(&mut bytes, ROOT, 8, b"legacy", CHILD);
    file(&mut bytes, CHILD, 0, b"real\0ignored", DATA, b"first");
    file(&mut bytes, CHILD, 18, b"empty", DATA + 5, b"");
    entry(&mut bytes, CHILD, 0)[126..128].copy_from_slice(&[0xde, 0xad]);
    entry(&mut bytes, CHILD, 1)[1..118].fill(0xff);
    directory(&mut bytes, CHILD, 5, b"..", ROOT);
    directory(&mut bytes, CHILD, 15, b".", CHILD);

    let (_dir, archive) = open_fixture(&bytes, "")?;
    assert_tree(&archive, &["/", "/legacy", "/legacy/empty", "/legacy/real"])?;
    assert_payload(&archive, "/legacy/real", b"first")?;
    assert_payload(&archive, "/legacy/empty", b"")?;
    assert_verified(&archive, 2)
}

fn assert_recovered_not_verified(archive: &OpenArchive) {
    let repeated = archive.archive.chain_index().repeated_block();
    assert_eq!(repeated.map(|offset| offset.0.get()), Some(ROOT as u64));
    let error = inspect(archive, Inspect::Verify {}).unwrap_err();
    let error = error.downcast_ref::<io::Error>().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn cyclic_continuation_preserves_readable_files() -> Result<()> {
    const SECOND: usize = ROOT + BLOCK;
    const DATA: usize = SECOND + BLOCK;
    let mut bytes = blank_archive(DATA + 2);
    file(&mut bytes, ROOT, 1, b"first", DATA, b"a");
    file(&mut bytes, SECOND, 1, b"second", DATA + 1, b"b");
    link(&mut bytes, ROOT, SECOND);
    link(&mut bytes, SECOND, ROOT);

    let (_dir, archive) = open_fixture(&bytes, "")?;
    assert_tree(&archive, &["/", "/first", "/second"])?;
    assert_payload(&archive, "/first", b"a")?;
    assert_payload(&archive, "/second", b"b")?;
    assert_recovered_not_verified(&archive);
    Ok(())
}

#[test]
fn named_ancestor_link_is_pruned_without_losing_siblings() -> Result<()> {
    const CHILD: usize = ROOT + BLOCK;
    const DATA: usize = CHILD + BLOCK;
    let mut bytes = blank_archive(DATA + 1);
    directory(&mut bytes, ROOT, 1, b"branch", CHILD);
    directory(&mut bytes, CHILD, 0, b".", CHILD);
    directory(&mut bytes, CHILD, 1, b"..", ROOT);
    directory(&mut bytes, CHILD, 2, b"ancestor", ROOT);
    file(&mut bytes, CHILD, 3, b"kept", DATA, b"x");

    let (_dir, archive) = open_fixture(&bytes, "")?;
    assert_tree(&archive, &["/", "/branch", "/branch/kept"])?;
    assert_payload(&archive, "/branch/kept", b"x")?;
    assert_recovered_not_verified(&archive);
    Ok(())
}

/// The plaintext index contains only `.` at slot 0 and `sealed.txt` at slot 1, pointing to
/// seven plaintext bytes at offset 2816. The checksum and index were encrypted separately with
/// OpenSSL's `BF_set_key` and `BF_ecb_encrypt` (raw key `65919c30fdeb5a499550792d32303236`, the
/// PK2-salted form of `fixture-key-2026`). Reverse bytes within each 32-bit word before and
/// after each OpenSSL block call for PK2 word order. Only nonzero plaintext blocks need distinct
/// literals below; the rest use the independently generated ciphertext for eight zero bytes.
#[test]
fn openssl_encrypted_index_interoperates() -> Result<()> {
    let mut bytes = blank_archive(ROOT + BLOCK + 7);
    bytes[34] = 1;
    bytes[35..51]
        .copy_from_slice(b"\xad\xe6\x67\x38\x01\x28\xd6\xe1\x50\x45\x29\x45\xf7\x8f\xf6\x1e");
    let blocks = bytes[ROOT..ROOT + BLOCK].as_chunks_mut::<8>().0;
    blocks.fill(*b"\xf7\x48\x8a\x17\xfe\x20\x6c\x25");
    for (index, ciphertext) in [
        (0, *b"\xde\x9e\x5e\xb6\xf8\x6c\x11\x4e"),
        (13, *b"\x71\xbc\x03\xe3\x6f\x6b\x43\x3d"),
        (16, *b"\xaa\x08\xb8\x02\x64\xa4\xdc\x96"),
        (17, *b"\x14\xa3\x44\xdd\x3d\xa7\x41\xa1"),
        (29, *b"\x6d\xfb\x82\xc2\x7e\x9a\x97\x21"),
        (30, *b"\xb2\xd4\xf9\xce\xca\x98\x00\x50"),
    ] {
        blocks[index] = ciphertext;
    }
    bytes[ROOT + BLOCK..].copy_from_slice(b"public\n");

    let (_dir, archive) = open_fixture(&bytes, "fixture-key-2026")?;
    assert!(archive.encrypted);
    assert_tree(&archive, &["/", "/sealed.txt"])?;
    assert_payload(&archive, "/sealed.txt", b"public\n")?;
    assert_verified(&archive, 1)
}

fn is_pk2(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pk2"))
}

#[test]
#[ignore = "requires PK2_CORPUS; run just corpus"]
fn verify_external_corpus_read_only() -> Result<()> {
    let corpus = PathBuf::from(env::var_os("PK2_CORPUS").context("missing PK2_CORPUS")?);
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(corpus);
    let key = match env::var("PK2_KEY") {
        Ok(key) => key,
        Err(VarError::NotPresent) => "169841".into(),
        Err(err @ VarError::NotUnicode(_)) => return Err(err).context("reading PK2_KEY"),
    };
    let metadata =
        fs::metadata(&corpus).with_context(|| format!("opening {}", corpus.display()))?;
    let mut files = Vec::new();
    if metadata.is_dir() {
        for entry in fs::read_dir(&corpus)? {
            let entry = entry?;
            let path = entry.path();
            if is_pk2(&path) && entry.file_type()?.is_file() {
                files.push(path);
            }
        }
        ensure!(!files.is_empty(), "no .pk2 files at {}", corpus.display());
        files.sort_unstable();
    } else {
        ensure!(metadata.is_file() && is_pk2(&corpus), "not a .pk2 file: {}", corpus.display());
        files.push(corpus);
    }
    for path in files {
        let archive = OpenArchive::open(&path, &key)
            .with_context(|| format!("opening {}", path.display()))?;
        let mut out = Output::text(io::sink(), None);
        Inspect::Verify {}
            .run(&archive.archive, &mut out, archive.encrypted, archive.size)
            .with_context(|| format!("verifying {}", path.display()))?;
    }
    Ok(())
}
