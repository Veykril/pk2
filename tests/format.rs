use std::num::NonZeroU64;
#[cfg(feature = "std")]
use std::time::{Duration, SystemTime};

use pk2::block_chain::{PackBlock, PackBlockChain};
use pk2::entry::PackEntry;
use pk2::header::PackHeader;
use pk2::{BlockOffset, ChainOffset, FILETIME, HeaderError, StreamOffset};
use pk2_test_support::{config, name};
use proptest::arbitrary::any;
use proptest::collection::vec;
use proptest::strategy::{Just, Strategy};
use proptest::{prop_assert, prop_assert_eq, prop_oneof, proptest};

const SIGNATURE: [u8; 30] = *b"JoyMax File Manager!\n\0\0\0\0\0\0\0\0\0";
const VERSION: u32 = 0x0100_0002;
const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;

fn filetime(ticks: u64) -> FILETIME {
    FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 }
}

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn offset() -> impl Strategy<Value = u64> {
    prop_oneof![Just(1), Just(1 << 32), Just(u64::MAX), 1u64..=u64::MAX]
}

fn entry_frame(
    tag: u8,
    name: &[u8],
    times: [u64; 2],
    position: u64,
    size: u32,
    link: u64,
) -> [u8; 128] {
    let [created, modified] = times;
    let mut wire = [0; 128];
    wire[0] = tag;
    wire[1..1 + name.len()].copy_from_slice(name);
    wire[90..98].copy_from_slice(&created.to_le_bytes());
    wire[98..106].copy_from_slice(&modified.to_le_bytes());
    wire[106..114].copy_from_slice(&position.to_le_bytes());
    wire[114..118].copy_from_slice(&size.to_le_bytes());
    wire[118..126].copy_from_slice(&link.to_le_bytes());
    wire
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn header_fields_roundtrip_with_canonical_flag(
        signature in prop_oneof![Just(SIGNATURE), any::<[u8; 30]>()],
        version in prop_oneof![Just(VERSION), any::<u32>()],
        flag in prop_oneof![Just(0u8), 1u8..=u8::MAX],
        verify in any::<[u8; 16]>(),
        reserved in vec(any::<u8>(), 205),
    ) {
        let mut wire = [0; 256];
        wire[..30].copy_from_slice(&signature);
        wire[30..34].copy_from_slice(&version.to_le_bytes());
        wire[34] = flag;
        wire[35..51].copy_from_slice(&verify);
        wire[51..].copy_from_slice(&reserved);

        let header = PackHeader::parse(&wire);
        prop_assert_eq!(header.signature, signature);
        prop_assert_eq!(header.version, version);
        prop_assert_eq!(header.encrypted, flag != 0);
        prop_assert_eq!(header.verify, verify);
        prop_assert_eq!(header.reserved.as_slice(), reserved.as_slice());
        let verdict = header.validate_sig();
        match (signature == SIGNATURE, version == VERSION) {
            (true, true) => prop_assert!(verdict.is_ok()),
            (true, false) => prop_assert!(matches!(
                verdict, Err(HeaderError::UnsupportedVersion(found)) if found == version
            )),
            (false, true | false) => prop_assert!(matches!(verdict, Err(HeaderError::CorruptedFile))),
        }

        let mut written = [0xa5; 256];
        header.write_into(&mut written);
        wire[34] = u8::from(flag != 0);
        prop_assert_eq!(written, wire);
    }

    #[test]
    fn entry_kinds_roundtrip_with_little_endian_fields(
        name in name(),
        created in any::<u64>(),
        modified in any::<u64>(),
        position in offset(),
        size in any::<u32>(),
        link in prop_oneof![Just(0), offset()],
    ) {
        let next = NonZeroU64::new(link).map(BlockOffset);
        let mut directory = PackEntry::new_directory(name.as_str(), ChainOffset(nonzero(position)), next);
        let mut file = PackEntry::new_file(name.as_str(), StreamOffset(nonzero(position)), size, next);
        for entry in [&mut directory, &mut file] {
            let entry = entry.as_non_empty_mut().unwrap();
            entry.create_time = filetime(created);
            entry.modify_time = filetime(modified);
        }

        let mut written = [0xa5; 128];
        for (tag, entry, size) in [(1, directory, 0), (2, file, size)] {
            let wire = entry_frame(tag, name.as_bytes(), [created, modified], position, size, link);
            entry.write_to(&mut written);
            prop_assert_eq!(written, wire);
            prop_assert_eq!(PackEntry::parse(&wire).unwrap(), entry);
        }

        let wire = entry_frame(0, name.as_bytes(), [created, modified], position, size, link);
        let entry = PackEntry::new_empty(next);
        prop_assert_eq!(&PackEntry::parse(&wire).unwrap(), &entry);
        entry.write_to(&mut written);
        prop_assert_eq!(written[0], 0);
        prop_assert_eq!(&written[106..118], &[0; 12]);
        prop_assert_eq!(&written[118..126], &link.to_le_bytes());
        prop_assert_eq!(&written[126..], &[0; 2]);
        prop_assert_eq!(PackEntry::parse(&written).unwrap(), entry);
    }

    #[test]
    fn block_slots_follow_wire_order_and_only_last_slot_links(
        name in name(),
        tags in vec(0u8..=2, 20),
        first in 1u64..=u64::MAX - 19,
        last_link in prop_oneof![Just(0), offset()],
    ) {
        let mut block = PackBlock::default();
        let mut wire = [0; 2560];
        let (records, _) = wire.as_chunks_mut::<128>();
        for (slot, (tag, record)) in tags.into_iter().zip(records).enumerate() {
            let position = nonzero(first + slot as u64);
            let link = match slot {
                0 => first,
                19 => last_link,
                1..=18 => 0,
                slot => unreachable!("invalid slot {slot}"),
            };
            let next = NonZeroU64::new(link).map(BlockOffset);
            let size = slot as u32;
            let (entry, expected) = match tag {
                0 => (PackEntry::new_empty(next), entry_frame(0, b"", [0; 2], 0, 0, link)),
                1 => (
                    PackEntry::new_directory(name.as_str(), ChainOffset(position), next),
                    entry_frame(1, name.as_bytes(), [UNIX_EPOCH_TICKS; 2], position.get(), 0, link),
                ),
                2 => (
                    PackEntry::new_file(name.as_str(), StreamOffset(position), size, next),
                    entry_frame(2, name.as_bytes(), [UNIX_EPOCH_TICKS; 2], position.get(), size, link),
                ),
                tag => unreachable!("invalid tag {tag}"),
            };
            block[slot] = entry;
            record.copy_from_slice(&expected);
        }

        let parsed = PackBlock::parse(&wire).unwrap();
        prop_assert!(parsed.entries().eq(block.entries()));
        prop_assert_eq!(parsed.next_block(), NonZeroU64::new(last_link).map(BlockOffset));
        prop_assert!(parsed.get(20).is_none());

        let mut written = [0xa5; 2560];
        block.write_to(&mut written);
        for (written, expected) in written.as_chunks::<128>().0.iter().zip(wire.as_chunks::<128>().0) {
            prop_assert_eq!(written[0], expected[0]);
            let start = if expected[0] == 0 { 106 } else { 1 };
            prop_assert_eq!(&written[start..], &expected[start..]);
        }
    }

    #[test]
    fn chain_entry_offsets_are_relative_to_the_owning_block(
        base in 1u64..=u64::MAX - 11_000,
        gap in 2560u64..=8192,
        reversed in any::<bool>(),
    ) {
        let (first, second) = if reversed { (base + gap, base) } else { (base, base + gap) };
        let mut chain = PackBlockChain::from_blocks(vec![(BlockOffset(nonzero(first)), PackBlock::default())]);
        chain.push_and_link(BlockOffset(nonzero(second)), PackBlock::default());
        prop_assert_eq!(chain.chain_index(), ChainOffset(nonzero(first)));
        prop_assert_eq!(chain.num_entries(), 40);
        prop_assert_eq!(chain[19].next_block(), Some(BlockOffset(nonzero(second))));
        prop_assert_eq!(chain[39].next_block(), None);
        for (block, start) in [first, second].into_iter().enumerate() {
            for slot in 0..20 {
                let expected = StreamOffset(nonzero(start + slot as u64 * 128));
                prop_assert_eq!(chain.stream_offset_for_entry(block * 20 + slot), Some(expected));
                prop_assert_eq!(StreamOffset(nonzero(start)) + (slot as u64 * 128), expected);
            }
        }
        prop_assert_eq!(chain.stream_offset_for_entry(40), None);
    }

    #[cfg(feature = "std")]
    #[test]
    fn filetime_quantizes_system_time_to_hundred_nanosecond_ticks(
        seconds in 0u64..=4_102_444_800,
        nanos in 0u32..1_000_000_000,
        before_epoch in 0u64..UNIX_EPOCH_TICKS,
    ) {
        let time = SystemTime::UNIX_EPOCH + Duration::new(seconds, nanos);
        let ticks = UNIX_EPOCH_TICKS + seconds * 10_000_000 + u64::from(nanos / 100);
        prop_assert_eq!(FILETIME::from(time), filetime(ticks));
        prop_assert_eq!(
            filetime(ticks).into_systime(),
            Some(SystemTime::UNIX_EPOCH + Duration::new(seconds, nanos - nanos % 100))
        );
        prop_assert_eq!(filetime(before_epoch).into_systime(), None);
    }
}

#[test]
fn invalid_entry_tags_and_zero_live_offsets_are_rejected() {
    for tag in 3..=u8::MAX {
        let wire = entry_frame(tag, b"file", [0; 2], 1, 0, 0);
        assert_eq!(PackEntry::parse(&wire).unwrap_err().0, tag);
    }
    for tag in [1, 2] {
        let wire = entry_frame(tag, b"file", [0; 2], 0, 0, 0);
        assert_eq!(PackEntry::parse(&wire).unwrap_err().0, tag);
    }
    for slot in 0..20 {
        let mut wire = [0; 2560];
        wire[slot * 128] = 3;
        assert_eq!(PackBlock::parse(&wire).unwrap_err().0, 3);
    }
}

#[test]
fn names_terminate_at_nul_and_writes_reserve_a_terminator() {
    let mut wire = entry_frame(2, &[b'x'; 89], [0; 2], 1, 0, 0);
    let entry = PackEntry::parse(&wire).unwrap();
    assert_eq!(entry.name().unwrap().as_bytes(), &[b'x'; 89]);

    entry.write_to(&mut wire);
    assert_eq!(&wire[1..89], &[b'x'; 88]);
    assert_eq!(wire[89], 0);
    wire[3] = 0;
    assert_eq!(PackEntry::parse(&wire).unwrap().name(), Some("xx"));
}

#[cfg(feature = "euc-kr")]
#[test]
fn renames_reject_unstorable_names_and_preserve_the_old_one() {
    let mut entry = PackEntry::new_file("original", StreamOffset(nonzero(1)), 0, None);
    let entry = entry.as_non_empty_mut().unwrap();
    for name in ["a".repeat(88), "한".repeat(44)] {
        entry.set_name(&name).unwrap();
        assert_eq!(entry.name(), name);
        for rejected in [&format!("{name}b"), "a\0b", "\u{1f600}"] {
            assert!(entry.set_name(rejected).is_err(), "{rejected:?}");
            assert_eq!(entry.name(), name);
        }
    }
}

#[cfg(feature = "euc-kr")]
#[test]
fn multibyte_names_use_encoded_bytes_for_the_wire_limit() {
    let name = "한".repeat(44);
    let encoded = [0xc7, 0xd1].repeat(44);
    let wire = entry_frame(2, &encoded, [UNIX_EPOCH_TICKS; 2], 1, 0, 0);
    let entry = PackEntry::new_file(name, StreamOffset(nonzero(1)), 0, None);
    let mut written = [0xa5; 128];
    entry.write_to(&mut written);
    assert_eq!(written, wire);
    assert_eq!(PackEntry::parse(&wire).unwrap(), entry);
}

#[cfg(feature = "euc-kr")]
#[test]
fn storable_names_are_exactly_those_that_read_back_unchanged() {
    let stored = |name: &str| {
        let mut wire = [0; 128];
        PackEntry::new_file(name, StreamOffset(nonzero(1)), 0, None).write_to(&mut wire);
        PackEntry::parse(&wire).unwrap().name() == Some(name)
    };
    for name in (0..=u32::from(char::MAX)).filter_map(char::from_u32).map(String::from) {
        assert_eq!(PackEntry::can_store_name(&name), stored(&name), "{name:?}");
    }
    for part in ["a", "한"] {
        for count in 1..=90 {
            let name = part.repeat(count);
            assert_eq!(PackEntry::can_store_name(&name), stored(&name), "{part} x {count}");
        }
    }
}
