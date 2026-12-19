use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Display;
use std::io::{self, Cursor, ErrorKind, Read, Seek, SeekFrom, Write};

use pk2::block_chain::PackBlock;
use pk2_sync::sync::{DirEntry, FileMut, Pk2};
use pk2_test_support::{config, payload};
use proptest::arbitrary::any;
use proptest::collection::vec;
use proptest::sample::{Index, select};
use proptest::strategy::{Just, Strategy};
use proptest::test_runner::{TestCaseError, TestCaseResult};
use proptest::{prop_assert_eq, prop_oneof, proptest};

type Archive = Pk2<Cursor<Vec<u8>>>;
type WritableFile<'a> = FileMut<'a, Cursor<Vec<u8>>>;

#[derive(Clone, Copy, Debug)]
enum Format {
    Plain,
    Encrypted,
}

impl Format {
    fn key(self) -> &'static str {
        match self {
            Self::Plain => "",
            Self::Encrypted => "testkey",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Directory,
    File,
}

#[derive(Debug)]
enum Node {
    Directory,
    File(Vec<u8>),
}

impl Node {
    fn kind(&self) -> Kind {
        match self {
            Self::Directory => Kind::Directory,
            Self::File(_) => Kind::File,
        }
    }
}

struct Model {
    nodes: BTreeMap<String, Node>,
}

impl Model {
    fn new() -> Self {
        Self { nodes: BTreeMap::from([(String::from("/"), Node::Directory)]) }
    }

    fn insert(&mut self, path: &str, node: Node) -> Result<(), ErrorKind> {
        if !path.starts_with('/') {
            return Err(ErrorKind::InvalidInput);
        }
        if self.nodes.contains_key(path) {
            return Err(ErrorKind::AlreadyExists);
        }
        for (end, _) in path.match_indices('/').skip(1) {
            let parent = &path[..end];
            match self.nodes.get(parent) {
                Some(Node::File(_)) => return Err(ErrorKind::AlreadyExists),
                Some(Node::Directory) => (),
                None => {
                    self.nodes.insert(parent.to_owned(), Node::Directory);
                }
            }
        }
        self.nodes.insert(path.to_owned(), node);
        Ok(())
    }

    fn remove(&mut self, path: &str, kind: Kind) -> Result<(), ErrorKind> {
        if !path.starts_with('/') || (path == "/" && kind == Kind::Directory) {
            return Err(ErrorKind::InvalidInput);
        }
        let node = self.nodes.get(path).ok_or(ErrorKind::InvalidData)?;
        match (kind, node) {
            (Kind::Directory, Node::File(_)) => return Err(ErrorKind::NotADirectory),
            (Kind::File, Node::Directory) => return Err(ErrorKind::InvalidData),
            (Kind::Directory, Node::Directory) => {
                if self.nodes.keys().any(|child| {
                    child.strip_prefix(path).is_some_and(|suffix| suffix.starts_with('/'))
                }) {
                    return Err(ErrorKind::DirectoryNotEmpty);
                }
            }
            (Kind::File, Node::File(_)) => (),
        }
        self.nodes.remove(path);
        Ok(())
    }

    fn open(&mut self, path: &str, mode: Open) -> Result<&mut Vec<u8>, ErrorKind> {
        if !path.starts_with('/') || (path == "/" && mode != Open::Overwrite) {
            return Err(ErrorKind::InvalidInput);
        }
        if mode == Open::Create || (mode == Open::Truncate && !self.nodes.contains_key(path)) {
            self.insert(path, Node::File(Vec::new()))?;
        }
        let Some(Node::File(data)) = self.nodes.get_mut(path) else {
            return Err(ErrorKind::InvalidData);
        };
        if mode == Open::Truncate {
            data.clear();
        }
        Ok(data)
    }

    fn select(&self, index: Index, kind: Kind) -> Option<&str> {
        let keys = || {
            self.nodes
                .iter()
                .filter(move |(_, node)| node.kind() == kind)
                .map(|(path, _)| path.as_str())
        };
        let len = keys().count();
        if len == 0 {
            return None;
        }
        keys().nth(index.index(len))
    }

    fn resolve(&self, target: &Target) -> Cow<'static, str> {
        match target {
            Target::Literal(path) => Cow::Borrowed(path),
            Target::Existing(index, kind) => match self.select(*index, *kind) {
                Some(path) => Cow::Owned(path.to_owned()),
                None => Cow::Borrowed("/a"),
            },
            Target::ChildOfFile(index) => {
                let parent = self.select(*index, Kind::File).unwrap_or("/a");
                Cow::Owned(format!("{parent}/child"))
            }
        }
    }

    fn check(&self, archive: &Archive) -> TestCaseResult {
        for (path, node) in &self.nodes {
            match node {
                Node::Directory => {
                    let dir = checked(archive.open_directory(path), path)?;
                    let mut actual = dir
                        .entries()
                        .filter_map(|entry| match entry {
                            DirEntry::Directory(dir) if dir.is_backlink() => None,
                            DirEntry::Directory(dir) => Some((dir.name(), Kind::Directory)),
                            DirEntry::File(file) => Some((file.name(), Kind::File)),
                        })
                        .collect::<Vec<_>>();
                    actual.sort_unstable_by_key(|&(name, _)| name);
                    let expected = self
                        .nodes
                        .iter()
                        .filter_map(|(child, node)| {
                            let (parent, name) = child.rsplit_once('/')?;
                            let parent = if parent.is_empty() { "/" } else { parent };
                            (parent == path.as_str() && !name.is_empty())
                                .then_some((name, node.kind()))
                        })
                        .collect::<Vec<_>>();
                    prop_assert_eq!(actual, expected, "directory {}", path);
                }
                Node::File(data) => {
                    let actual = checked(archive.read(path), path)?;
                    prop_assert_eq!(actual.len(), data.len(), "file length at {}", path);
                    let difference = actual.iter().zip(data).position(|(a, b)| a != b);
                    prop_assert_eq!(difference, None, "first differing byte at {}", path);
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
enum Target {
    Literal(&'static str),
    Existing(Index, Kind),
    ChildOfFile(Index),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Open {
    Create,
    Truncate,
    Overwrite,
}

#[derive(Clone, Debug)]
enum Edit {
    Write(Vec<u8>),
    Seek(SeekFrom),
    Read(u8),
    Flush,
}

#[derive(Clone, Debug)]
enum Action {
    MakeDir,
    Remove(Kind),
    Edit(Open, Vec<Edit>),
}

#[derive(Clone, Debug)]
enum Op {
    Act(Target, Action),
    Reopen,
}

fn operations() -> impl Strategy<Value = Op> {
    const PATHS: &[&str] = &["/a", "/b", "/c", "/a/a", "/a/b", "/a/a/a", "/b/a", "/b/a/b", "/c/a"];
    const SPECIAL_PATHS: &[&str] = &["/", "relative"];
    const MODES: &[Open] = &[Open::Create, Open::Truncate, Open::Overwrite];
    let target = prop_oneof![
        7 => select(PATHS).prop_map(Target::Literal),
        3 => any::<Index>().prop_map(|index| Target::Existing(index, Kind::File)),
        2 => any::<Index>().prop_map(|index| Target::Existing(index, Kind::Directory)),
        1 => any::<Index>().prop_map(Target::ChildOfFile),
        1 => select(SPECIAL_PATHS).prop_map(Target::Literal),
    ];
    let edit = prop_oneof![
        5 => payload().prop_map(Edit::Write),
        2 => (0..24u64).prop_map(|pos| Edit::Seek(SeekFrom::Start(pos))),
        2 => (-24..=24i64).prop_map(|pos| Edit::Seek(SeekFrom::End(pos))),
        2 => (-24..=24i64).prop_map(|pos| Edit::Seek(SeekFrom::Current(pos))),
        2 => (0..32u8).prop_map(Edit::Read),
        1 => Just(Edit::Flush),
    ];
    let action = prop_oneof![
        2 => Just(Action::MakeDir),
        2 => Just(Action::Remove(Kind::File)),
        2 => Just(Action::Remove(Kind::Directory)),
        9 => (select(MODES), vec(edit, 0..7))
            .prop_map(|(mode, edits)| Action::Edit(mode, edits)),
    ];
    prop_oneof![
        12 => (target, action).prop_map(|(target, action)| Op::Act(target, action)),
        1 => Just(Op::Reopen),
    ]
}

fn checked<T>(result: Result<T, impl Display>, context: &str) -> Result<T, TestCaseError> {
    result.map_err(|error| TestCaseError::fail(format!("{context}: {error}")))
}

fn edit_file(data: &mut Vec<u8>, mut file: WritableFile<'_>, edits: &[Edit]) -> TestCaseResult {
    let mut position = 0;
    prop_assert_eq!(file.size() as usize, data.len());
    for (index, edit) in edits.iter().enumerate() {
        match edit {
            Edit::Write(bytes) => {
                let written = checked(file.write(bytes), "write")?;
                prop_assert_eq!(written, bytes.len(), "edit {}", index);
                if !bytes.is_empty() {
                    let end = position + bytes.len();
                    if end > data.len() {
                        data.resize(end, 0);
                    }
                    data[position..end].copy_from_slice(bytes);
                    position = end;
                }
            }
            Edit::Seek(seek) => {
                let dest = match *seek {
                    SeekFrom::Start(pos) => i128::from(pos),
                    SeekFrom::End(offset) => data.len() as i128 + i128::from(offset),
                    SeekFrom::Current(offset) => position as i128 + i128::from(offset),
                };
                let expected = u64::try_from(dest).map_err(|_| ErrorKind::InvalidInput);
                prop_assert_eq!(
                    file.seek(*seek).map_err(|err| err.kind()),
                    expected,
                    "edit {}",
                    index
                );
                if let Ok(dest) = expected {
                    position = dest as usize;
                }
            }
            Edit::Read(len) => {
                let mut buf = [0; 32];
                let n = checked(file.read(&mut buf[..usize::from(*len)]), "read")?;
                let expected = usize::from(*len).min(data.len().saturating_sub(position));
                prop_assert_eq!(n, expected, "edit {}", index);
                let start = position.min(data.len());
                prop_assert_eq!(&buf[..n], &data[start..start + expected], "edit {}", index);
                position += n;
            }
            Edit::Flush => checked(file.flush(), "flush")?,
        }
        prop_assert_eq!(file.size() as usize, data.len(), "edit {}", index);
        prop_assert_eq!(
            checked(file.stream_position(), "position")?,
            position as u64,
            "edit {}",
            index
        );
    }
    Ok(())
}

fn apply(model: &mut Model, archive: &mut Archive, path: &str, action: &Action) -> TestCaseResult {
    match action {
        Action::MakeDir => {
            let expected = model.insert(path, Node::Directory);
            let actual = archive.create_dir(path).map_err(|err| err.kind());
            prop_assert_eq!(actual, expected, "mkdir {}", path);
        }
        Action::Remove(kind) => {
            let expected = model.remove(path, *kind);
            let actual = match kind {
                Kind::Directory => archive.delete_dir(path),
                Kind::File => archive.delete_file(path),
            };
            prop_assert_eq!(
                actual.map_err(|err| err.kind()),
                expected,
                "remove {:?} {}",
                kind,
                path
            );
        }
        Action::Edit(mode, edits) => {
            let expected = model.open(path, *mode);
            let actual = match mode {
                Open::Create => archive.create_file(path),
                Open::Truncate => archive.create_file_truncate(path),
                Open::Overwrite => archive.open_file_mut(path),
            };
            match expected {
                Ok(data) => edit_file(data, checked(actual, path)?, edits)
                    .map_err(|error| TestCaseError::fail(format!("{mode:?} {path}: {error}")))?,
                Err(kind) => {
                    prop_assert_eq!(
                        actual.err().map(|err| err.kind()),
                        Some(kind),
                        "{:?} {}",
                        mode,
                        path
                    );
                }
            }
        }
    }
    Ok(())
}

fn open(bytes: Vec<u8>, format: Format) -> io::Result<Archive> {
    Archive::open_in(Cursor::new(bytes), format.key())
}

fn exercise(ops: &[Op], format: Format, observation: Observation) -> TestCaseResult {
    let mut model = Model::new();
    let mut archive = checked(Archive::create_new_in_memory(format.key()), "create archive")?;
    for (step, op) in ops.iter().enumerate() {
        let result = match op {
            Op::Act(target, action) => {
                let path = model.resolve(target);
                apply(&mut model, &mut archive, &path, action).and_then(|()| match observation {
                    Observation::EveryStep => model.check(&archive),
                    Observation::AfterReopen => Ok(()),
                })
            }
            Op::Reopen => {
                archive = checked(open(Vec::from(archive), format), "reopen during trace")?;
                model.check(&archive)
            }
        };
        result.map_err(|error| {
            TestCaseError::fail(format!("{format:?} {observation:?}, step {step}: {error}"))
        })?;
    }
    let archive = checked(open(Vec::from(archive), format), "reopen after trace")?;
    model.check(&archive)
}

#[derive(Clone, Copy, Debug)]
enum Observation {
    EveryStep,
    AfterReopen,
}

const FORMATS: &[Format] = &[Format::Plain, Format::Encrypted];

proptest! {
    #![proptest_config(config())]

    #[test]
    fn archive_refines_filesystem(
        ops in vec(operations(), 1..36),
        format in select(FORMATS),
    ) {
        exercise(&ops, format, Observation::EveryStep)?;
        exercise(&ops, format, Observation::AfterReopen)?;
    }
}

#[test]
fn continuation_survives_growth_and_reuse_of_its_link_slot() -> TestCaseResult {
    let block = PackBlock::PK2_FILE_BLOCK_ENTRY_COUNT;
    for &format in FORMATS {
        for (parent, backlinks) in [("", 1), ("/nested", 2)] {
            let first = block - backlinks;
            let mut model = Model::new();
            let mut archive =
                checked(Archive::create_new_in_memory(format.key()), "create archive")?;
            for i in 0..first + block {
                let path = format!("{parent}/file-{i:02}");
                let bytes = if i == first { vec![0x5a; 4095] } else { vec![i as u8] };
                apply(
                    &mut model,
                    &mut archive,
                    &path,
                    &Action::Edit(Open::Create, vec![Edit::Write(bytes)]),
                )?;
                model.check(&archive)?;
            }
            let bytes = Vec::from(archive);
            let full_len = bytes.len();
            let mut archive = checked(open(bytes, format), "reopen full continuation")?;
            model.check(&archive)?;

            let link_slot = format!("{parent}/file-{:02}", first - 1);
            apply(&mut model, &mut archive, &link_slot, &Action::Remove(Kind::File))?;
            model.check(&archive)?;
            let mut archive =
                checked(open(Vec::from(archive), format), "reopen with empty link slot")?;
            model.check(&archive)?;

            let replacement = format!("{parent}/replacement");
            apply(&mut model, &mut archive, &replacement, &Action::Edit(Open::Create, Vec::new()))?;
            model.check(&archive)?;
            let bytes = Vec::from(archive);
            prop_assert_eq!(
                bytes.len(),
                full_len,
                "reusing link slot in {:?} ({:?})",
                parent,
                format
            );
            let mut archive = checked(open(bytes, format), "reopen with reused link slot")?;
            model.check(&archive)?;

            let path = format!("{parent}/file-{first:02}");
            apply(
                &mut model,
                &mut archive,
                &path,
                &Action::Edit(
                    Open::Overwrite,
                    vec![
                        Edit::Seek(SeekFrom::End(-4096)),
                        Edit::Seek(SeekFrom::End(-1)),
                        Edit::Write(vec![0xa5, 0x7f, 0x40]),
                        Edit::Flush,
                        Edit::Seek(SeekFrom::End(-4)),
                        Edit::Read(8),
                    ],
                ),
            )?;
            model.check(&archive)?;
            let archive = checked(open(Vec::from(archive), format), "reopen after file growth")?;
            model.check(&archive)?;
        }
    }
    Ok(())
}
