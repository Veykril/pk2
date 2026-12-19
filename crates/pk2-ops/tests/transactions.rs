use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{
    File, OpenOptions, TryLockError, copy, create_dir, metadata, read, read_dir, rename, write,
};
use std::io::{Read, Write};
use std::mem;
use std::path::Path;

use anyhow::Result;
use clap::Parser;
use pk2_ops::{
    Change, Modify, OpenArchive, Output, PathArg, Policy, Response, Session, StaleArchive,
    is_not_found,
};
use pk2_sync::sync::Pk2;
use pk2_test_support::config;
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, prop_assert, prop_assert_eq, prop_oneof, proptest};
use serde_json::{Value, json};
use tempfile::tempdir;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    policy: Policy,
}

fn execute(path: &Path, flags: &[&OsStr], change: Change, mut input: &[u8]) -> Result<Response> {
    let args = [OsStr::new("transactions")].into_iter().chain(flags.iter().copied());
    let Cli { policy } = Cli::try_parse_from(args)?;
    let mut out = Output::records(None);
    policy.execute(path, "", change, &mut out, &mut input)?;
    Ok(out.response())
}

fn apply(path: &Path, flags: &[&OsStr], ops: Vec<Modify>) -> Result<Response> {
    execute(path, flags, Change::Modify(ops), &[])
}

fn create_archive(path: &Path, files: &[(&str, &[u8])]) {
    let mut archive = Pk2::create_new(path, "").unwrap();
    for &(path, bytes) in files {
        let mut file = archive.create_file(path).unwrap();
        file.write_all(bytes).unwrap();
        file.flush().unwrap();
    }
}

fn disk_file(path: &Path, entry: &str) -> Vec<u8> {
    OpenArchive::open(path, "").unwrap().archive.read(entry).unwrap()
}

fn path_arg(path: &str) -> PathArg {
    path.parse().unwrap()
}

fn put(path: &str, content: &str) -> Modify {
    Modify::Write { path: path_arg(path), content: Some(content.into()) }
}

fn remove(paths: &[&str]) -> Modify {
    Modify::Rm { paths: paths.iter().map(|path| path_arg(path)).collect() }
}

fn stage(session: &mut Session, op: Modify) -> Result<()> {
    session.modify(op, &mut Output::records(Some(0)))
}

fn diff(session: &Session) -> Result<Vec<Value>> {
    let mut out = Output::records(None);
    session.diff(&mut out)?;
    let Response { records, truncated } = out.response();
    assert!(!truncated);
    Ok(records)
}

fn siblings(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort_unstable();
    names
}

#[test]
fn a_failed_batch_rolls_back_unless_running_in_place() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    create_archive(&path, &[("/note", b"original"), ("/other", b"keep")]);
    let before = read(&path).unwrap();
    let ops = || vec![put("/note", "edited"), remove(&["/other", "/missing"])];

    let Err(error) = apply(&path, &["--backup".as_ref()], ops()) else {
        panic!("a partial batch was accepted");
    };
    assert!(is_not_found(&error), "{error:#}");
    assert_eq!(read(&path).unwrap(), before);
    assert_eq!(siblings(dir.path()), ["data.pk2"]);

    let Err(error) = apply(&path, &["--in-place".as_ref()], ops()) else {
        panic!("the in-place batch did not report the failed removal");
    };
    assert!(is_not_found(&error), "{error:#}");
    let archive = OpenArchive::open(&path, "").unwrap();
    assert_eq!(archive.archive.read("/note").unwrap(), b"edited");
    assert!(is_not_found(&archive.archive.read("/other").unwrap_err().into()));
    assert_eq!(siblings(dir.path()), ["data.pk2"]);
}

#[test]
fn dry_run_edits_the_staged_input_without_publishing_any_archive() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    let output = dir.path().join("export.pk2");
    create_archive(&path, &[("/note", b"original\n")]);
    let before = read(&path).unwrap();
    let dry_run = OsStr::new("--dry-run");
    let backup = [dry_run, OsStr::new("--backup")];
    let export = [dry_run, OsStr::new("--output"), output.as_os_str()];

    for flags in [&backup[..], &export[..]] {
        let ops = vec![
            Modify::Write { path: path_arg("/note"), content: None },
            Modify::Edit {
                path: path_arg("/note"),
                old: "draft".into(),
                new: "final".into(),
                all: false,
                encoding: None,
            },
        ];
        let Response { records, truncated } =
            execute(&path, flags, Change::Modify(ops), b"draft\n").unwrap();
        assert!(!truncated);
        assert_eq!(records[0], json!({"dry_run": true}));
        let preview = records[2]["diff"].as_str().unwrap();
        assert!(preview.lines().any(|line| line == "-draft"), "{preview}");
        assert!(preview.lines().any(|line| line == "+final"), "{preview}");
        assert_eq!(read(&path).unwrap(), before);
        assert_eq!(siblings(dir.path()), ["data.pk2"]);
    }
}

#[test]
fn backup_contains_the_original_and_a_collision_cancels_replacement() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    let backup = dir.path().join("data.pk2.bak");
    create_archive(&path, &[("/note", b"original")]);
    let before = read(&path).unwrap();
    let flags = [OsStr::new("--backup")];

    apply(&path, &flags, vec![put("/note", "published")]).unwrap();
    let published = read(&path).unwrap();
    assert_eq!(disk_file(&path, "/note"), b"published");
    assert_eq!(read(&backup).unwrap(), before);

    assert!(apply(&path, &flags, vec![put("/note", "not published")]).is_err());
    assert_eq!(read(&path).unwrap(), published);
    assert_eq!(read(&backup).unwrap(), before);
    assert_eq!(siblings(dir.path()), ["data.pk2", "data.pk2.bak"]);
}

#[test]
fn output_publishes_to_a_new_path_without_replacing_either_existing_archive() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    let output = dir.path().join("export.pk2");
    create_archive(&path, &[("/note", b"original"), ("/other", b"keep")]);
    let before = read(&path).unwrap();
    let flags = [OsStr::new("--output"), output.as_os_str()];
    let input = [0, 0xff, 0x80, b'\n'];

    let ops = vec![Modify::Write { path: path_arg("/note"), content: None }];
    execute(&path, &flags, Change::Modify(ops), &input).unwrap();
    assert_eq!(disk_file(&output, "/note"), input);
    assert_eq!(disk_file(&output, "/other"), b"keep");
    let exported = read(&output).unwrap();

    assert!(apply(&path, &flags, vec![put("/note", "not exported")]).is_err());
    assert_eq!(read(&path).unwrap(), before);
    assert_eq!(read(&output).unwrap(), exported);
    assert_eq!(siblings(dir.path()), ["data.pk2", "export.pk2"]);
}

#[test]
fn create_previews_and_refuses_to_replace_an_existing_destination() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("input");
    let path = dir.path().join("data.pk2");
    create_dir(&source).unwrap();
    write(source.join("note"), b"host content").unwrap();
    let create = || Change::Create(source.clone());

    execute(&path, &["--dry-run".as_ref()], create(), &[]).unwrap();
    assert_eq!(siblings(dir.path()), ["input"]);

    execute(&path, &[], create(), &[]).unwrap();
    assert_eq!(disk_file(&path, "/note"), b"host content");
    let before = read(&path).unwrap();
    write(source.join("note"), b"new host content").unwrap();
    assert!(execute(&path, &[], create(), &[]).is_err());
    assert_eq!(read(&path).unwrap(), before);
    assert_eq!(siblings(dir.path()), ["data.pk2", "input"]);
}

#[test]
fn a_lock_conflict_preserves_both_disk_and_the_retriable_session_draft() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    create_archive(&path, &[("/note", b"original")]);
    let before = read(&path).unwrap();
    let mut session = Session::open(&path, String::new()).unwrap();
    stage(&mut session, put("/note", "staged")).unwrap();

    let lock = OpenOptions::new().read(true).write(true).open(&path).unwrap();
    lock.try_lock().unwrap();
    for flags in [&[][..], &[OsStr::new("--in-place")][..]] {
        let Err(error) = apply(&path, flags, vec![put("/note", "blocked")]) else {
            panic!("the transaction published despite the lock");
        };
        assert!(matches!(error.downcast_ref(), Some(TryLockError::WouldBlock)), "{error:#}");
    }
    let error = session.save().unwrap_err();
    assert!(matches!(error.downcast_ref(), Some(TryLockError::WouldBlock)), "{error:#}");
    drop(lock);

    assert_eq!(read(&path).unwrap(), before);
    assert!(session.dirty());
    assert_eq!(session.view().unwrap().archive.read("/note").unwrap(), b"staged");
    session.save().unwrap();
    assert!(!session.dirty());
    assert_eq!(disk_file(&path, "/note"), b"staged");
    assert_eq!(siblings(dir.path()), ["data.pk2"]);
}

#[test]
fn a_partial_session_mutation_poisons_the_draft_until_discard() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    create_archive(&path, &[("/note", b"original")]);
    let before = read(&path).unwrap();
    let mut session = Session::open(&path, String::new()).unwrap();
    stage(&mut session, put("/draft", "pending")).unwrap();

    let error = stage(&mut session, remove(&["/note", "/missing"])).unwrap_err();
    assert!(is_not_found(&error), "{error:#}");
    assert!(session.dirty());
    assert!(session.view().is_err());
    assert!(diff(&session).is_err());
    assert!(session.save().is_err());
    assert!(stage(&mut session, put("/note", "blocked")).is_err());
    assert_eq!(read(&path).unwrap(), before);
    assert_eq!(siblings(dir.path()), ["data.pk2"]);

    session.discard().unwrap();
    assert!(!session.dirty());
    let view = session.view().unwrap();
    assert_eq!(view.archive.read("/note").unwrap(), b"original");
    assert!(is_not_found(&view.archive.read("/draft").unwrap_err().into()));
    stage(&mut session, put("/note", "recovered")).unwrap();
    session.save().unwrap();
    assert_eq!(disk_file(&path, "/note"), b"recovered");
    assert_eq!(siblings(dir.path()), ["data.pk2"]);
}

#[test]
fn even_a_byte_identical_replacement_invalidates_the_session_baseline() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    let replacement = dir.path().join("replacement.pk2");
    let original = dir.path().join("original.pk2");
    create_archive(&path, &[("/note", b"original")]);
    let before = read(&path).unwrap();
    let modified = metadata(&path).unwrap().modified().unwrap();
    let mut clean = Session::open(&path, String::new()).unwrap();
    let mut staged = Session::open(&path, String::new()).unwrap();
    stage(&mut staged, put("/note", "stale draft")).unwrap();

    copy(&path, &replacement).unwrap();
    let file = File::options().write(true).open(&replacement).unwrap();
    file.set_modified(modified).unwrap();
    drop(file);
    rename(&path, &original).unwrap();
    rename(&replacement, &path).unwrap();
    assert_eq!(metadata(&path).unwrap().modified().unwrap(), modified);

    let Err(error) = clean.view() else { panic!("clean session read the old file") };
    assert!(error.is::<StaleArchive>(), "{error:#}");
    assert!(clean.save().unwrap_err().is::<StaleArchive>());
    assert!(diff(&staged).unwrap_err().is::<StaleArchive>());
    assert!(staged.save().unwrap_err().is::<StaleArchive>());
    assert!(staged.dirty());
    assert_eq!(staged.view().unwrap().archive.read("/note").unwrap(), b"stale draft");
    assert_eq!(read(&path).unwrap(), before);

    staged.discard().unwrap();
    assert!(!staged.dirty());
    assert_eq!(staged.view().unwrap().archive.read("/note").unwrap(), b"original");
    stage(&mut staged, put("/note", "current draft")).unwrap();
    staged.save().unwrap();
    assert_eq!(disk_file(&path, "/note"), b"current draft");
    assert_eq!(read(&original).unwrap(), before);
    assert_eq!(siblings(dir.path()), ["data.pk2", "original.pk2"]);
}

#[test]
fn independent_sessions_publish_and_drop_only_their_own_drafts() {
    let dir = tempdir().unwrap();
    let left = dir.path().join("left.pk2");
    let right = dir.path().join("right.pk2");
    create_archive(&left, &[("/note", b"left original")]);
    create_archive(&right, &[("/note", b"right original")]);
    let before = read(&right).unwrap();
    let mut a = Session::open(&left, String::new()).unwrap();
    let mut b = Session::open(&right, String::new()).unwrap();
    assert_eq!(siblings(dir.path()), ["left.pk2", "right.pk2"]);

    stage(&mut a, put("/note", "left draft")).unwrap();
    stage(&mut b, put("/note", "right draft")).unwrap();
    a.save().unwrap();
    assert_eq!(disk_file(&left, "/note"), b"left draft");
    assert_eq!(b.view().unwrap().archive.read("/note").unwrap(), b"right draft");
    assert!(b.dirty());
    assert_eq!(read(&right).unwrap(), before);

    drop(b);
    assert_eq!(read(&right).unwrap(), before);
    assert_eq!(siblings(dir.path()), ["left.pk2", "right.pk2"]);
}

const PATHS: [&str; 3] = ["/a", "/b", "/c"];
type Files = BTreeMap<String, Vec<u8>>;

#[derive(Clone, Debug)]
enum Mutation {
    Write(usize, String),
    Remove(usize),
    Move(usize, usize),
}

impl Mutation {
    fn command(&self) -> Modify {
        match self {
            Self::Write(slot, value) => put(PATHS[*slot], value),
            Self::Remove(slot) => remove(&[PATHS[*slot]]),
            Self::Move(from, to) => {
                Modify::Mv { source: path_arg(PATHS[*from]), dest: path_arg(PATHS[*to]) }
            }
        }
    }

    fn apply(&self, files: &mut Files) -> bool {
        match self {
            Self::Write(slot, value) => {
                files.insert(PATHS[*slot].into(), value.as_bytes().to_vec());
                true
            }
            Self::Remove(slot) => files.remove(PATHS[*slot]).is_some(),
            Self::Move(from, to) => {
                if files.contains_key(PATHS[*to]) {
                    return false;
                }
                let Some(bytes) = files.remove(PATHS[*from]) else { return false };
                files.insert(PATHS[*to].into(), bytes);
                true
            }
        }
    }
}

#[derive(Clone, Debug)]
enum Step {
    Stage(Mutation),
    Save,
    Discard,
}

fn history() -> impl Strategy<Value = Vec<Step>> {
    let slot = 0..PATHS.len();
    let stages = prop_oneof![
        4 => (slot.clone(), "[ab]{0,12}").prop_map(|(slot, value)| Mutation::Write(slot, value)),
        2 => slot.clone().prop_map(Mutation::Remove),
        1 => (slot.clone(), slot).prop_map(|(from, to)| Mutation::Move(from, to)),
    ];
    vec(
        prop_oneof![
            4 => stages.prop_map(Step::Stage),
            1 => Just(Step::Save),
            1 => Just(Step::Discard),
        ],
        3..=12,
    )
}

#[derive(Default)]
enum Draft {
    #[default]
    Clean,
    Staged(Files),
    Poisoned,
}

struct Model {
    disk: Files,
    draft: Draft,
}

impl Model {
    fn visible(&self) -> Option<&Files> {
        match &self.draft {
            Draft::Clean => Some(&self.disk),
            Draft::Staged(files) => Some(files),
            Draft::Poisoned => None,
        }
    }

    fn step(&mut self, step: &Step) -> bool {
        match step {
            Step::Stage(edit) => {
                let mut files = match mem::replace(&mut self.draft, Draft::Poisoned) {
                    Draft::Clean => self.disk.clone(),
                    Draft::Staged(files) => files,
                    Draft::Poisoned => return false,
                };
                if !edit.apply(&mut files) {
                    return false;
                }
                self.draft = Draft::Staged(files);
                true
            }
            Step::Save => {
                if matches!(self.draft, Draft::Poisoned) {
                    return false;
                }
                if let Draft::Staged(files) = mem::take(&mut self.draft) {
                    self.disk = files;
                }
                true
            }
            Step::Discard => {
                self.draft = Draft::Clean;
                true
            }
        }
    }

    fn diff(&self, visible: &Files) -> Vec<Value> {
        PATHS
            .into_iter()
            .filter_map(|path| {
                let before = self.disk.get(path);
                let after = visible.get(path);
                let change = match (before, after) {
                    (None, None) => return None,
                    (Some(before), Some(after)) if before == after => return None,
                    (Some(_), Some(_)) => "modified",
                    (None, Some(_)) => "added",
                    (Some(_), None) => "removed",
                };
                Some(json!({
                    "path": path, "change": change,
                    "before": before.map(|_| "file"), "after": after.map(|_| "file"),
                }))
            })
            .collect()
    }
}

fn contents(view: &OpenArchive) -> Files {
    let mut files = Files::new();
    view.archive
        .for_each_file("/", |path, mut file| {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            let previous = files.insert(format!("/{}", path.display()), bytes);
            assert!(previous.is_none(), "duplicate file: {path:?}");
            Ok(())
        })
        .unwrap();
    files
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn session_refines_a_private_draft_and_a_separate_published_archive(steps in history()) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("data.pk2");
        create_archive(&path, &[("/a", b"a")]);
        let mut session = Session::open(&path, String::new()).unwrap();
        let mut model = Model {
            disk: Files::from([(String::from("/a"), b"a".to_vec())]),
            draft: Draft::Clean,
        };
        let mut published = read(&path).unwrap();

        for step in steps {
            let publishes = matches!((&step, &model.draft), (Step::Save, Draft::Staged(_)));
            let expected = model.step(&step);
            let result = match &step {
                Step::Stage(edit) => stage(&mut session, edit.command()),
                Step::Save => session.save(),
                Step::Discard => session.discard(),
            };
            prop_assert_eq!(result.is_ok(), expected, "{:?}: {:?}", step, result);
            prop_assert_eq!(session.dirty(), !matches!(model.draft, Draft::Clean), "{:?}", step);

            let bytes = read(&path).unwrap();
            if publishes {
                published = bytes;
            } else {
                prop_assert_eq!(&bytes, &published, "disk bytes changed at {:?}", step);
            }
            let disk = OpenArchive::open(&path, "").unwrap();
            prop_assert_eq!(&contents(&disk), &model.disk, "{:?}", step);

            match model.visible() {
                Some(expected) => {
                    prop_assert_eq!(&contents(session.view().unwrap()), expected, "{:?}", step);
                    let mut changes = diff(&session).unwrap();
                    changes.sort_unstable_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
                    prop_assert_eq!(changes, model.diff(expected), "{:?}", step);
                }
                None => {
                    prop_assert!(session.view().is_err(), "{:?}", step);
                    prop_assert!(diff(&session).is_err(), "{:?}", step);
                }
            }
        }

        drop(session);
        prop_assert_eq!(read(&path).unwrap(), published);
        prop_assert_eq!(siblings(dir.path()), ["data.pk2"]);
    }
}
