use std::io::{Cursor, Seek, SeekFrom, Write};

use pk2_sync::sync::Pk2;

fn check(archive: &Pk2<Cursor<Vec<u8>>>, path: &str, expected: Option<&[u8]>) {
    match expected {
        Some(bytes) => assert_eq!(archive.read(path).unwrap(), bytes),
        None => assert!(archive.open_file(path).is_err()),
    }
}

/// Interprets four-byte commands and checks both live and reopened file contents.
pub fn exercise(input: &[u8]) {
    let mut archive = Pk2::create_new_in_memory("").unwrap();
    let mut files: [Option<Vec<u8>>; 4] = [None, None, None, None];
    let paths = ["/0", "/dir/a", "/dir/b", "/1"];
    for &[op, offset, length, value] in input.as_chunks::<4>().0.iter().take(128) {
        let slot = usize::from(op & 3);
        let path = paths[slot];
        let expected = &mut files[slot];
        match (op >> 2) & 3 {
            0 => {
                let bytes = vec![value; length.into()];
                let mut file = archive.create_file_truncate(path).unwrap();
                file.write_all(&bytes).unwrap();
                file.flush().unwrap();
                *expected = Some(bytes);
            }
            1 => {
                let Some(bytes) = expected else { continue };
                let at = usize::from(offset) % (bytes.len() + 1);
                let mut file = archive.open_file_mut(path).unwrap();
                file.seek(SeekFrom::Start(at as u64)).unwrap();
                let end = at + usize::from(length);
                bytes.resize(bytes.len().max(end), 0);
                bytes[at..end].fill(value);
                file.write_all(&bytes[at..end]).unwrap();
                file.flush().unwrap();
            }
            2 => assert_eq!(archive.delete_file(path).is_ok(), expected.take().is_some()),
            3 => archive = Pk2::open_in(Cursor::new(Vec::from(archive)), "").unwrap(),
            other => unreachable!("invalid command {other}"),
        }
        check(&archive, path, expected.as_deref());
    }
    let reopened = Pk2::open_in(Cursor::new(Vec::from(archive)), "").unwrap();
    for (path, expected) in paths.into_iter().zip(files) {
        check(&reopened, path, expected.as_deref());
    }
}

#[cfg(test)]
mod tests {
    use crate::exercise;

    #[test]
    fn edits_survive_reopening_and_slot_reuse() {
        for op in 0..=u8::MAX {
            exercise(&[
                1, 0, 7, 42, 2, 0, 255, 31, op, 6, 8, 3, 12, 0, 0, 0, 9, 0, 0, 0, 1, 0, 2, 4,
            ]);
        }
    }
}
