use alloc::boxed::Box;
use core::num::NonZeroU64;
use core::{fmt, mem};

use crate::filetime::FILETIME;
use crate::format::{BlockOffset, ChainOffset, StreamOffset};
use crate::parse::{read_le_u8, read_le_u16, read_le_u32, read_le_u64};

/// The structure of a single entry in a pack file.
#[repr(C, packed)]
#[derive(Copy, Clone)]
struct RawPackFileEntry {
    ty: u8, //0 = Empty, 1 = Directory, 2  = File
    name: [u8; Self::NAME_BYTES],
    create: FILETIME,
    modify: FILETIME,
    position: u64, // Position of data for files, position of children for directories
    size: u32,
    next_block: u64,
    _padding: [u8; 2],
}

impl RawPackFileEntry {
    const TY_EMPTY: u8 = 0;
    const TY_DIRECTORY: u8 = 1;
    const TY_FILE: u8 = 2;

    const NAME_BYTES: usize = 89;
}

/// An entry of a [`PackBlock`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PackEntry {
    entry: Option<NonEmptyEntry>,
    next_block: Option<BlockOffset>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NonEmptyEntry {
    kind: DirectoryOrFile,
    name: Box<str>,
    pub create_time: FILETIME,
    pub modify_time: FILETIME,
}

/// A directory backlink and its recorded target, before checking the directory graph.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backlink {
    /// `.` points to the current directory.
    Current(ChainOffset),
    /// `..` points to the parent directory.
    Parent(ChainOffset),
}

impl NonEmptyEntry {
    /// Classify directory backlinks by name, independently of their entry position.
    pub fn backlink(&self) -> Option<Backlink> {
        let target = self.directory_children_offset()?;
        if self.name() == "." {
            Some(Backlink::Current(target))
        } else if self.name() == ".." {
            Some(Backlink::Parent(target))
        } else {
            None
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Renames the entry. Fails if [`PackEntry::can_store_name`] rejects `name`.
    #[allow(clippy::result_unit_err)]
    pub fn set_name(&mut self, name: &str) -> Result<(), ()> {
        if !PackEntry::can_store_name(name) {
            return Err(());
        }
        self.name = Box::from(name);
        Ok(())
    }

    pub fn is_directory(&self) -> bool {
        matches!(self.kind, DirectoryOrFile::Directory { .. })
    }

    pub fn is_file(&self) -> bool {
        matches!(self.kind, DirectoryOrFile::File { .. })
    }

    pub fn directory_children_offset(&self) -> Option<ChainOffset> {
        match self.kind {
            DirectoryOrFile::Directory { pos_children } => Some(pos_children),
            _ => None,
        }
    }

    pub fn file_data(&self) -> Option<(StreamOffset, u32)> {
        match self.kind {
            DirectoryOrFile::File { pos_data, size } => Some((pos_data, size)),
            _ => None,
        }
    }

    #[allow(clippy::result_unit_err)]
    pub fn set_file_data(&mut self, pos_data: StreamOffset, size: u32) -> Result<(), ()> {
        match &mut self.kind {
            DirectoryOrFile::File { pos_data: pos_data_tgt, size: size_tgt } => {
                *pos_data_tgt = pos_data;
                *size_tgt = size;
                Ok(())
            }
            _ => Err(()),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DirectoryOrFile {
    Directory { pos_children: ChainOffset },
    File { pos_data: StreamOffset, size: u32 },
}

impl PackEntry {
    pub fn new_directory(
        name: impl Into<Box<str>>,
        pos_children: ChainOffset,
        next_block: Option<BlockOffset>,
    ) -> Self {
        PackEntry {
            entry: Some(NonEmptyEntry {
                kind: DirectoryOrFile::Directory { pos_children },
                name: name.into(),
                create_time: FILETIME::default(),
                modify_time: FILETIME::default(),
            }),
            next_block,
        }
    }

    pub fn new_file(
        name: impl Into<Box<str>>,
        pos_data: StreamOffset,
        size: u32,
        next_block: Option<BlockOffset>,
    ) -> Self {
        PackEntry {
            entry: Some(NonEmptyEntry {
                kind: DirectoryOrFile::File { pos_data, size },
                name: name.into(),
                create_time: FILETIME::default(),
                modify_time: FILETIME::default(),
            }),
            next_block,
        }
    }

    pub fn new_empty(next_block: Option<BlockOffset>) -> Self {
        PackEntry { entry: None, next_block }
    }

    pub fn as_non_empty(&self) -> Option<&NonEmptyEntry> {
        self.entry.as_ref()
    }

    pub fn as_non_empty_mut(&mut self) -> Option<&mut NonEmptyEntry> {
        self.entry.as_mut()
    }

    pub fn is_directory(&self) -> bool {
        matches!(self.entry, Some(NonEmptyEntry { kind: DirectoryOrFile::Directory { .. }, .. }))
    }

    pub fn is_file(&self) -> bool {
        matches!(self.entry, Some(NonEmptyEntry { kind: DirectoryOrFile::File { .. }, .. }))
    }

    pub fn clear(&mut self) -> PackEntry {
        mem::replace(self, PackEntry::new_empty(self.next_block))
    }

    /// Return the backlink kind and target, if this is a `.` or `..` directory.
    pub fn backlink(&self) -> Option<Backlink> {
        self.as_non_empty()?.backlink()
    }

    pub fn children(&self) -> Option<ChainOffset> {
        match self.entry {
            Some(NonEmptyEntry { kind: DirectoryOrFile::Directory { pos_children }, .. }) => {
                Some(pos_children)
            }
            _ => None,
        }
    }

    pub fn next_block(&self) -> Option<BlockOffset> {
        self.next_block
    }

    pub fn set_next_block(&mut self, nb: BlockOffset) {
        self.next_block = Some(nb);
    }

    pub fn name(&self) -> Option<&str> {
        Some(self.entry.as_ref()?.name())
    }

    pub fn name_eq_ignore_ascii_case(&self, other: &str) -> bool {
        self.name().map(|this| this.eq_ignore_ascii_case(other)).unwrap_or(false)
    }

    pub fn is_empty(&self) -> bool {
        self.entry.is_none()
    }

    /// Whether `name` reads back unchanged once written to an archive.
    ///
    /// [`write_to`](Self::write_to) shortens names longer than 88 encoded bytes, reading stops at
    /// the first NUL, and characters missing from the archive's encoding get replaced.
    pub fn can_store_name(name: &str) -> bool {
        #[cfg(feature = "euc-kr")]
        let encoded = {
            let (encoded, _, unmappable) = encoding_rs::EUC_KR.encode(name);
            if unmappable {
                return false;
            }
            encoded
        };
        #[cfg(not(feature = "euc-kr"))]
        let encoded = name.as_bytes();
        encoded.len() < RawPackFileEntry::NAME_BYTES && !encoded.contains(&0)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct InvalidPackEntryType(pub u8);

impl fmt::Display for InvalidPackEntryType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Invalid pack entry type: {:#x}", self.0)
    }
}

impl PackEntry {
    pub const PK2_FILE_ENTRY_SIZE: usize = size_of::<RawPackFileEntry>();

    pub fn parse(buffer: &[u8; Self::PK2_FILE_ENTRY_SIZE]) -> Result<Self, InvalidPackEntryType> {
        let buffer = &mut &buffer[..];
        match read_le_u8(buffer).unwrap() {
            RawPackFileEntry::TY_EMPTY => {
                *buffer = &buffer[Self::PK2_FILE_ENTRY_SIZE
                    - size_of::<u64>()
                    - size_of::<u16>()
                    - size_of::<u8>()..];
                let next_block = NonZeroU64::new(read_le_u64(buffer).unwrap());

                *buffer = &buffer[size_of::<u16>()..];
                Ok(PackEntry::new_empty(next_block.map(BlockOffset)))
            }
            ty @ (RawPackFileEntry::TY_DIRECTORY | RawPackFileEntry::TY_FILE) => {
                let name = {
                    let s;
                    (s, *buffer) = buffer.split_at(RawPackFileEntry::NAME_BYTES);
                    let end = s.iter().position(|b| *b == 0).unwrap_or(s.len());
                    let s = &s[..end];
                    #[cfg(feature = "euc-kr")]
                    let name = encoding_rs::EUC_KR.decode_without_bom_handling(s).0;
                    #[cfg(not(feature = "euc-kr"))]
                    let name = alloc::string::String::from_utf8_lossy(s);
                    name.into_owned().into_boxed_str()
                };
                let create_time = FILETIME {
                    dwLowDateTime: read_le_u32(buffer).unwrap(),
                    dwHighDateTime: read_le_u32(buffer).unwrap(),
                };
                let modify_time = FILETIME {
                    dwLowDateTime: read_le_u32(buffer).unwrap(),
                    dwHighDateTime: read_le_u32(buffer).unwrap(),
                };
                let position = read_le_u64(buffer).unwrap();
                let size = read_le_u32(buffer).unwrap();
                let next_block = NonZeroU64::new(read_le_u64(buffer).unwrap());
                read_le_u16(buffer).unwrap(); //padding

                Ok(PackEntry {
                    entry: Some(NonEmptyEntry {
                        name,
                        create_time,
                        modify_time,
                        kind: if ty == RawPackFileEntry::TY_DIRECTORY {
                            DirectoryOrFile::Directory {
                                pos_children: ChainOffset(
                                    // FIXME: Error type
                                    NonZeroU64::new(position).ok_or(InvalidPackEntryType(ty))?,
                                ),
                            }
                        } else {
                            DirectoryOrFile::File {
                                pos_data: StreamOffset(
                                    // FIXME: Error type
                                    NonZeroU64::new(position).ok_or(InvalidPackEntryType(ty))?,
                                ),
                                size,
                            }
                        },
                    }),
                    next_block: next_block.map(BlockOffset),
                })
            }
            ty => Err(InvalidPackEntryType(ty)),
        }
    }

    pub fn write_to(&self, buffer: &mut [u8; Self::PK2_FILE_ENTRY_SIZE]) {
        let buffer = &mut buffer[..];
        match &self.entry {
            Some(entry) => {
                buffer[0] = match entry.kind {
                    DirectoryOrFile::Directory { .. } => RawPackFileEntry::TY_DIRECTORY,
                    DirectoryOrFile::File { .. } => RawPackFileEntry::TY_FILE,
                };
                #[cfg(feature = "euc-kr")]
                let name = &encoding_rs::EUC_KR.encode(&entry.name).0;
                #[cfg(not(feature = "euc-kr"))]
                let name = entry.name.as_bytes();
                let name_len = name.len().min(RawPackFileEntry::NAME_BYTES - 1);
                buffer[1..][..name_len].copy_from_slice(&name[..name_len]);
                buffer[1..][name_len..=RawPackFileEntry::NAME_BYTES].fill(0);
                buffer[90..94].copy_from_slice(&entry.create_time.dwLowDateTime.to_le_bytes());
                buffer[94..98].copy_from_slice(&entry.create_time.dwHighDateTime.to_le_bytes());
                buffer[98..102].copy_from_slice(&entry.modify_time.dwLowDateTime.to_le_bytes());
                buffer[102..106].copy_from_slice(&entry.modify_time.dwHighDateTime.to_le_bytes());
                match entry.kind {
                    DirectoryOrFile::Directory { pos_children } => {
                        buffer[106..114].copy_from_slice(&pos_children.0.get().to_le_bytes());
                        buffer[114..118].copy_from_slice(&0u32.to_le_bytes());
                    }
                    DirectoryOrFile::File { pos_data, size } => {
                        buffer[106..114].copy_from_slice(&pos_data.0.get().to_le_bytes());
                        buffer[114..118].copy_from_slice(&size.to_le_bytes());
                    }
                }
            }
            None => {
                buffer[0] = RawPackFileEntry::TY_EMPTY;
                buffer[106..114].copy_from_slice(&0u64.to_le_bytes());
                buffer[114..118].copy_from_slice(&0u32.to_le_bytes());
            }
        }
        buffer[118..126].copy_from_slice(&self.next_block.map_or(0, |b| b.0.get()).to_le_bytes());
        buffer[126..128].copy_from_slice(&0u16.to_le_bytes());
    }
}

#[cfg(test)]
mod test {
    use core::num::NonZeroU64;

    use crate::BlockOffset;
    use crate::filetime::FILETIME;
    use crate::format::entry::{
        Backlink, DirectoryOrFile, NonEmptyEntry, PackEntry, RawPackFileEntry,
    };
    use crate::format::{ChainOffset, StreamOffset};

    unsafe impl bytemuck::Pod for RawPackFileEntry {}
    unsafe impl bytemuck::Zeroable for RawPackFileEntry {}

    #[test]
    fn only_dot_directories_are_backlinks() {
        let offset = NonZeroU64::new(256).unwrap();
        let chain = ChainOffset(offset);
        let dir = |name| PackEntry::new_directory(name, chain, None);
        assert_eq!(dir(".").backlink(), Some(Backlink::Current(chain)));
        assert_eq!(dir("..").backlink(), Some(Backlink::Parent(chain)));
        assert_eq!(dir("alias").backlink(), None);
        assert_eq!(PackEntry::new_file(".", StreamOffset(offset), 0, None).backlink(), None);
        assert_eq!(PackEntry::default().backlink(), None);
    }

    #[test]
    fn pack_entry_long_name_layout() {
        let name = "n".repeat(88);
        let mut buffer = [0u8; 128];
        buffer[0] = 2;
        buffer[1..89].copy_from_slice(name.as_bytes());
        buffer[90..98].copy_from_slice(&123456789u64.to_le_bytes());
        buffer[98..106].copy_from_slice(&987654321u64.to_le_bytes());
        buffer[106..114].copy_from_slice(&10000u64.to_le_bytes());
        buffer[114..118].copy_from_slice(&5000u32.to_le_bytes());
        buffer[118..126].copy_from_slice(&20000u64.to_le_bytes());

        let entry = PackEntry::parse(&buffer).unwrap();
        assert_eq!(entry.name(), Some(name.as_str()));
        let mut expected = PackEntry::new_file(
            name,
            StreamOffset(NonZeroU64::new(10000).unwrap()),
            5000,
            NonZeroU64::new(20000).map(BlockOffset),
        );
        let non_empty = expected.as_non_empty_mut().unwrap();
        non_empty.create_time = FILETIME { dwLowDateTime: 123456789, dwHighDateTime: 0 };
        non_empty.modify_time = FILETIME { dwLowDateTime: 987654321, dwHighDateTime: 0 };
        assert_eq!(entry, expected);

        let mut written = [0xff; 128];
        expected.write_to(&mut written);
        assert_eq!(written, buffer);
    }

    #[test]
    fn pack_entry_read_empty() {
        let mut buf = [0u8; PackEntry::PK2_FILE_ENTRY_SIZE];
        assert_eq!(PackEntry::parse(&buf).unwrap(), PackEntry::new_empty(None));
        buf[PackEntry::PK2_FILE_ENTRY_SIZE - 10..][..8].copy_from_slice(&u64::to_le_bytes(1337));

        assert_eq!(
            PackEntry::parse(&buf).unwrap(),
            PackEntry::new_empty(NonZeroU64::new(1337).map(BlockOffset))
        );
    }

    #[test]
    fn pack_entry_read_directory() {
        let mut entry = RawPackFileEntry {
            ty: RawPackFileEntry::TY_DIRECTORY,
            name: [0; 89],
            create: FILETIME::default(),
            modify: FILETIME::default(),
            position: 12345,
            size: 0,
            next_block: 63459,
            _padding: [0, 0],
        };
        entry.name[..6].copy_from_slice(b"foobar");
        assert_eq!(
            PackEntry::parse(bytemuck::cast_ref::<_, [u8; PackEntry::PK2_FILE_ENTRY_SIZE]>(&entry))
                .unwrap(),
            PackEntry {
                entry: Some(NonEmptyEntry {
                    kind: DirectoryOrFile::Directory {
                        pos_children: NonZeroU64::new(12345).map(ChainOffset).unwrap()
                    },
                    name: "foobar".into(),
                    create_time: FILETIME::default(),
                    modify_time: FILETIME::default(),
                }),
                next_block: NonZeroU64::new(63459).map(BlockOffset)
            }
        );
    }

    #[test]
    fn pack_entry_read_file() {
        let mut entry = RawPackFileEntry {
            ty: RawPackFileEntry::TY_FILE,
            name: [0; 89],
            create: FILETIME::default(),
            modify: FILETIME::default(),
            position: 12345,
            size: 10000,
            next_block: 63459,
            _padding: [0, 0],
        };
        entry.name[..6].copy_from_slice(b"foobar");
        assert_eq!(
            PackEntry::parse(bytemuck::cast_ref::<_, [u8; PackEntry::PK2_FILE_ENTRY_SIZE]>(&entry))
                .unwrap(),
            PackEntry {
                entry: Some(NonEmptyEntry {
                    kind: DirectoryOrFile::File {
                        pos_data: StreamOffset(NonZeroU64::new(12345).unwrap()),
                        size: 10000
                    },
                    name: "foobar".into(),
                    create_time: FILETIME::default(),
                    modify_time: FILETIME::default(),
                }),
                next_block: NonZeroU64::new(63459).map(BlockOffset)
            }
        );
    }

    #[test]
    fn pack_entry_write_read_roundtrip_empty() {
        let original = PackEntry::new_empty(None);
        let mut buffer = [0u8; PackEntry::PK2_FILE_ENTRY_SIZE];
        original.write_to(&mut buffer);
        let parsed = PackEntry::parse(&buffer).unwrap();
        assert_eq!(parsed, original);
    }

    #[test]
    fn pack_entry_write_read_roundtrip_empty_with_next_block() {
        let original = PackEntry::new_empty(NonZeroU64::new(9999).map(BlockOffset));
        let mut buffer = [0u8; PackEntry::PK2_FILE_ENTRY_SIZE];
        original.write_to(&mut buffer);
        let parsed = PackEntry::parse(&buffer).unwrap();
        assert_eq!(parsed, original);
    }

    #[test]
    fn pack_entry_write_read_roundtrip_directory() {
        let original = PackEntry::new_directory(
            "testdir",
            ChainOffset(NonZeroU64::new(5000).unwrap()),
            NonZeroU64::new(8000).map(BlockOffset),
        );
        let mut buffer = [0u8; PackEntry::PK2_FILE_ENTRY_SIZE];
        original.write_to(&mut buffer);
        let parsed = PackEntry::parse(&buffer).unwrap();
        assert_eq!(parsed, original);
    }

    #[test]
    fn pack_entry_write_read_roundtrip_file() {
        let original = PackEntry::new_file(
            "testfile.txt",
            StreamOffset(NonZeroU64::new(10000).unwrap()),
            5000,
            NonZeroU64::new(20000).map(BlockOffset),
        );
        let mut buffer = [0u8; PackEntry::PK2_FILE_ENTRY_SIZE];
        original.write_to(&mut buffer);
        let parsed = PackEntry::parse(&buffer).unwrap();
        assert_eq!(parsed, original);
    }

    #[test]
    fn pack_entry_write_read_roundtrip_file_no_next_block() {
        let original = PackEntry::new_file(
            "noblock.dat",
            StreamOffset(NonZeroU64::new(256).unwrap()),
            1024,
            None,
        );
        let mut buffer = [0u8; PackEntry::PK2_FILE_ENTRY_SIZE];
        original.write_to(&mut buffer);
        let parsed = PackEntry::parse(&buffer).unwrap();
        assert_eq!(parsed, original);
    }

    #[test]
    fn pack_entry_children_returns_chain_offset_for_directory() {
        let chain = ChainOffset(NonZeroU64::new(12345).unwrap());
        let entry = PackEntry::new_directory("dir", chain, None);
        assert_eq!(entry.children(), Some(chain));
    }

    #[test]
    fn pack_entry_children_returns_none_for_file() {
        let entry =
            PackEntry::new_file("file", StreamOffset(NonZeroU64::new(100).unwrap()), 50, None);
        assert!(entry.children().is_none());
    }

    #[test]
    fn pack_entry_children_returns_none_for_empty() {
        let entry = PackEntry::new_empty(None);
        assert!(entry.children().is_none());
    }

    #[test]
    fn pack_entry_next_block() {
        let entry_with = PackEntry::new_empty(NonZeroU64::new(1000).map(BlockOffset));
        let entry_without = PackEntry::new_empty(None);

        assert_eq!(entry_with.next_block(), NonZeroU64::new(1000).map(BlockOffset));
        assert!(entry_without.next_block().is_none());
    }

    #[test]
    fn pack_entry_set_next_block() {
        let mut entry = PackEntry::new_empty(None);
        assert!(entry.next_block().is_none());

        entry.set_next_block(BlockOffset(NonZeroU64::new(5000).unwrap()));
        assert_eq!(entry.next_block(), Some(BlockOffset(NonZeroU64::new(5000).unwrap())));
    }

    #[test]
    fn pack_entry_clear() {
        let mut entry = PackEntry::new_file(
            "myfile.txt",
            StreamOffset(NonZeroU64::new(100).unwrap()),
            50,
            NonZeroU64::new(200).map(BlockOffset),
        );

        let old = entry.clear();

        // Old entry should be the original
        assert!(old.is_file());
        assert_eq!(old.name(), Some("myfile.txt"));

        // Current entry should be empty but preserve next_block
        assert!(entry.is_empty());
        assert_eq!(entry.next_block(), NonZeroU64::new(200).map(BlockOffset));
    }

    // NonEmptyEntry tests

    #[test]
    fn non_empty_entry_set_name_success() {
        let mut entry =
            PackEntry::new_file("old.txt", StreamOffset(NonZeroU64::new(100).unwrap()), 50, None);
        let inner = entry.as_non_empty_mut().unwrap();
        assert!(inner.set_name("new.txt").is_ok());
        assert_eq!(inner.name(), "new.txt");
    }

    #[test]
    fn non_empty_entry_set_name_too_long() {
        let mut entry =
            PackEntry::new_file("old.txt", StreamOffset(NonZeroU64::new(100).unwrap()), 50, None);
        let inner = entry.as_non_empty_mut().unwrap();

        let max_name = "a".repeat(RawPackFileEntry::NAME_BYTES - 1);
        assert!(inner.set_name(&max_name).is_ok());
        assert_eq!(inner.name(), max_name);

        let too_long = "a".repeat(RawPackFileEntry::NAME_BYTES);
        assert!(inner.set_name(&too_long).is_err());
        // Name should be unchanged from the last successful set
        assert_eq!(inner.name(), max_name);
    }

    #[test]
    fn non_empty_entry_set_file_data() {
        let mut entry =
            PackEntry::new_file("file.txt", StreamOffset(NonZeroU64::new(100).unwrap()), 50, None);
        let inner = entry.as_non_empty_mut().unwrap();

        let new_pos = StreamOffset(NonZeroU64::new(9999).unwrap());
        assert!(inner.set_file_data(new_pos, 1234).is_ok());
        assert_eq!(inner.file_data(), Some((new_pos, 1234)));
    }

    #[test]
    fn non_empty_entry_set_file_data_on_directory_fails() {
        let mut entry =
            PackEntry::new_directory("dir", ChainOffset(NonZeroU64::new(100).unwrap()), None);
        let inner = entry.as_non_empty_mut().unwrap();

        let new_pos = StreamOffset(NonZeroU64::new(9999).unwrap());
        assert!(inner.set_file_data(new_pos, 1234).is_err());
    }

    #[test]
    fn non_empty_entry_directory_children_offset() {
        let chain = ChainOffset(NonZeroU64::new(5000).unwrap());
        let entry = PackEntry::new_directory("dir", chain, None);
        let inner = entry.as_non_empty().unwrap();
        assert_eq!(inner.directory_children_offset(), Some(chain));
    }

    #[test]
    fn non_empty_entry_directory_children_offset_returns_none_for_file() {
        let entry =
            PackEntry::new_file("file", StreamOffset(NonZeroU64::new(100).unwrap()), 50, None);
        let inner = entry.as_non_empty().unwrap();
        assert!(inner.directory_children_offset().is_none());
    }

    #[test]
    fn non_empty_entry_file_data() {
        let pos = StreamOffset(NonZeroU64::new(12345).unwrap());
        let entry = PackEntry::new_file("file", pos, 9999, None);
        let inner = entry.as_non_empty().unwrap();
        assert_eq!(inner.file_data(), Some((pos, 9999)));
    }

    #[test]
    fn non_empty_entry_file_data_returns_none_for_directory() {
        let entry =
            PackEntry::new_directory("dir", ChainOffset(NonZeroU64::new(100).unwrap()), None);
        let inner = entry.as_non_empty().unwrap();
        assert!(inner.file_data().is_none());
    }

    #[test]
    fn pack_entry_parse_invalid_type() {
        let mut buffer = [0u8; PackEntry::PK2_FILE_ENTRY_SIZE];
        buffer[0] = 0xFF; // Invalid type
        let result = PackEntry::parse(&buffer);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert_eq!(err.0, 0xFF);
        assert!(format!("{}", err).contains("0xff"));
    }
}
