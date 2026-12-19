use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

fn command(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pk2-cli"));
    cmd.current_dir(root).env("PK2_KEY", "test-key").arg("a.pk2");
    cmd
}

fn run(root: &Path, args: &[&str], data: &[u8], success: bool) -> Output {
    let mut child = command(root)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(data).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(if success { 0 } else { 1 }), "{args:?}: {output:?}");
    output
}

fn ok(root: &Path, args: &[&str]) -> Vec<u8> {
    run(root, args, &[], true).stdout
}

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("input/sub/empty")).unwrap();
    fs::write(root.join("input/sub/a.txt"), b"one\r\ntwo\r\nthree\r\n").unwrap();
    fs::write(root.join("input/bin"), [0, 0xff, 0x80, 3]).unwrap();
    fs::write(root.join("input/zero"), []).unwrap();
    ok(root, &["create", "input"]);
    dir
}

#[test]
fn failing_apply_and_preview_never_publish() {
    let dir = fixture();
    let root = dir.path();
    let before = fs::read(root.join("a.pk2")).unwrap();
    let edits = br#"[{"op":"write","path":"/new","content":"data"},{"op":"edit","path":"/new","old":"absent","new":"ok"}]"#;
    run(root, &["apply", "-"], edits, false);
    let preview =
        ok(root, &["edit", "/sub/a.txt", "--old", "two", "--new", "changed", "--dry-run"]);
    assert!(String::from_utf8(preview).unwrap().contains("+changed"));
    assert_eq!(fs::read(root.join("a.pk2")).unwrap(), before);
    let edits = br#"[{"op":"write","path":"/new","content":"data"},{"op":"edit","path":"/new","old":"data","new":"ok"},{"op":"rm","path":"/bin"}]"#;
    run(root, &["apply", "-", "--backup"], edits, true);
    assert_eq!(fs::read(root.join("a.pk2.bak")).unwrap(), before);
    assert_eq!(ok(root, &["cat", "/new"]), b"ok");
    run(root, &["stat", "/bin"], &[], false);
    run(root, &["rm", "/new", "--backup"], &[], false);
    assert_eq!(ok(root, &["cat", "/new"]), b"ok");
}

#[test]
fn batch_flushes_each_response_and_recovers_from_errors() {
    let dir = fixture();
    let mut child = command(dir.path())
        .arg("batch")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut send = |request: Value| {
        writeln!(stdin, "{request}").unwrap();
        serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap()
    };
    assert!(send(json!({"op":"rm","path":"/bin"}))["error"].is_string());
    assert_eq!(send(json!({"op":"stat","path":"/bin"}))["records"][0]["size"], 4);
    assert_eq!(send(json!({"op":"glob","pattern":"/**","limit":1}))["truncated"], true);
    let response = send(json!({"op":"read","path":"/sub/a.txt","lines":[2,2]}));
    assert!(response["records"][0].to_string().contains("two"), "{response}");
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn binary_ranges_and_recursive_operations_survive_reopening() {
    let dir = fixture();
    let root = dir.path();
    assert_eq!(ok(root, &["cat", "/bin", "--offset", "1", "--length", "2"]), [255, 128]);
    ok(root, &["cp", "/sub", "/copy"]);
    ok(root, &["mv", "/copy", "/renamed", "--in-place"]);
    run(root, &["stat", "/copy"], &[], false);
    ok(root, &["repack", "--output", "b.pk2"]);
    assert!(ok(root, &["diff", "b.pk2"]).is_empty());
    ok(root, &["repack"]);
    ok(root, &["verify"]);
    ok(root, &["extract", "/", "--to", "extracted"]);
    assert!(root.join("extracted/renamed/empty").is_dir());
    assert_eq!(fs::read(root.join("extracted/bin")).unwrap(), [0, 255, 128, 3]);
    assert_eq!(fs::metadata(root.join("extracted/zero")).unwrap().len(), 0);
    run(root, &["write", "/bin"], &[], true);
    assert!(ok(root, &["cat", "/bin"]).is_empty());
    run(root, &["import", "input/bin", "/new", "--output", "b.pk2"], &[], false);
    run(root, &["stat", "/new"], &[], false);
}

#[test]
fn verify_rejects_repeated_blocks_and_out_of_bounds_files() {
    let dir = fixture();
    let root = dir.path();
    let path = root.join("a.pk2");
    ok(root, &["repack", "--output-key", ""]);
    let mut bytes = fs::read(&path).unwrap();
    let last = 256 + 19 * 128 + 118;
    bytes[last..last + 8].copy_from_slice(&256_u64.to_le_bytes());
    fs::write(&path, &bytes).unwrap();
    assert_eq!(ok(root, &["cat", "/bin"]), [0, 255, 128, 3]);
    ok(root, &["extract", "/", "--to", "recovered"]);
    assert_eq!(fs::read(root.join("recovered/sub/a.txt")).unwrap(), b"one\r\ntwo\r\nthree\r\n");
    run(root, &["rm", "/bin", "--in-place"], &[], false);
    run(root, &["repack"], &[], false);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let error = run(root, &["verify"], &[], false);
    assert!(String::from_utf8_lossy(&error.stderr).contains("Repeated archive block"));
    bytes[last..last + 8].fill(0);
    let (entries, _) = bytes[256..256 + 2560].as_chunks_mut::<128>();
    let entry = entries.iter_mut().find(|e| e[0] == 2).unwrap();
    entry[114..118].copy_from_slice(&u32::MAX.to_le_bytes());
    fs::write(path, bytes).unwrap();
    run(root, &["verify"], &[], false);
}

#[test]
fn removal_keeps_block_continuations() {
    let dir = fixture();
    let root = dir.path();
    let ops: Vec<_> =
        (0..45).map(|i| json!({"op":"write","path":format!("/n/{i}"),"content":"ok"})).collect();
    run(root, &["apply", "-"], &serde_json::to_vec(&ops).unwrap(), true);
    ok(root, &["rm", "/n/17", "/n/37"]);
    assert_eq!(ok(root, &["cat", "/n/44"]), b"ok");
}

#[path = "../../test-data/queries.rs"]
mod query_fixture;

#[test]
fn batch_queries_and_diff_match_shared_records() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    query_fixture::create(&root.join("a.pk2"));
    let cases = query_fixture::batch_cases();
    let mut requests = Vec::new();
    for (request, _) in &cases {
        writeln!(requests, "{request}").unwrap();
    }
    let output = run(root, &["--key", query_fixture::KEY, "batch"], &requests, true);
    let mut responses = output.stdout.as_slice().lines();
    for (request, expected) in cases {
        let line = responses.next().unwrap_or_else(|| panic!("missing response to {request}"));
        let actual = serde_json::from_str(&line.unwrap()).unwrap();
        assert_eq!(query_fixture::normalize_file_mtimes(actual), expected, "{request}");
    }
    assert!(responses.next().is_none(), "unexpected extra batch response");

    let edits = serde_json::to_vec(&query_fixture::edits()).unwrap();
    run(
        root,
        &["--key", query_fixture::KEY, "--output", "changed.pk2", "apply", "-"],
        &edits,
        true,
    );
    let output = ok(root, &["--key", query_fixture::KEY, "--json", "diff", "changed.pk2"]);
    let actual: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(actual, query_fixture::diff());
}
