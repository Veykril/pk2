use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pk2_sync::sync::Pk2;
use serde_json::{Value, json};
use tempfile::tempdir;

const VERSION: &str = "2025-06-18";
const KEY: &str = "169841";
const WAIT: Duration = Duration::from_secs(10);

enum Access {
    ReadWrite,
    ReadOnly,
}

struct Mcp {
    child: Child,
    lines: Receiver<std::io::Result<String>>,
    reader: Option<JoinHandle<()>>,
    id: u64,
}

impl Mcp {
    fn start(archive_roots: &[&Path], transfer_roots: &[&Path], access: Access) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pk2-mcp"));
        command
            .env_remove("PK2_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for root in archive_roots {
            command.arg("--archive-root").arg(root);
        }
        for root in transfer_roots {
            command.arg("--transfer-root").arg(root);
        }
        if matches!(access, Access::ReadOnly) {
            command.arg("--read-only");
        }
        let mut child = command.spawn().expect("spawn pk2-mcp");
        let output = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut client = Self { child, lines, reader: Some(reader), id: 0 };
        let initialized = client.request(
            "initialize",
            json!({
                "protocolVersion": VERSION,
                "capabilities": {},
                "clientInfo": {"name": "pk2-integration", "version": "1"}
            }),
        );
        assert_eq!(initialized["protocolVersion"], VERSION);
        assert!(initialized["capabilities"]["tools"].is_object(), "{initialized}");
        client.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        client
    }

    fn send(&mut self, message: &Value) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{message}").unwrap();
        input.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let (actual, result) = receive_rpc(&self.lines);
        assert_eq!(actual, id, "{method}");
        result
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    fn ok(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments);
        let page = tool_page(&result);
        assert!(page["records"].is_array() && page["truncated"].is_boolean(), "{name}: {page}");
        page
    }

    fn denied(&mut self, name: &str, arguments: Value) {
        let result = self.call(name, arguments);
        assert_eq!(result["isError"], true, "{name}: {result}");
    }

    fn open(&mut self, name: &str, path: &Path) {
        self.ok("pk2_open", json!({"name": name, "path": path}));
    }

    fn write(&mut self, name: &str, path: &str, content: &str) {
        self.ok("pk2_write", json!({"archive": name, "path": path, "content": content}));
    }

    fn read(&mut self, name: &str, path: &str) -> Value {
        self.ok("pk2_read", json!({"archive": name, "path": path}))
    }

    fn assert_dirty(&mut self, name: &str, dirty: bool) {
        let page = self.ok("pk2_archives", json!({}));
        let archive = records(&page)
            .iter()
            .find(|record| record["name"] == name)
            .unwrap_or_else(|| panic!("no archive {name:?} in {page}"));
        assert_eq!(archive["dirty"], dirty, "{archive}");
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        if !matches!(self.lines.recv_timeout(WAIT), Err(mpsc::RecvTimeoutError::Disconnected)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn create_archive(path: &Path, entries: &[(&str, &str)]) {
    let mut archive = Pk2::create_new(path, KEY).unwrap();
    for &(path, text) in entries {
        let mut file = archive.create_file(format!("/{path}")).unwrap();
        file.write_all(text.as_bytes()).unwrap();
        file.flush().unwrap();
    }
}

fn disk_text(path: &Path, entry: &str) -> String {
    let archive = Pk2::open_readonly(path, KEY).unwrap();
    let mut text = String::new();
    archive.open_file(format!("/{entry}")).unwrap().read_to_string(&mut text).unwrap();
    text
}

fn records(page: &Value) -> &[Value] {
    page["records"].as_array().unwrap()
}

fn assert_text(page: &Value, expected: &[&str]) {
    let lines: Vec<_> =
        records(page).iter().map(|record| record["text"].as_str().unwrap()).collect();
    assert_eq!(lines, expected, "{page}");
}

#[test]
fn advertises_tools_and_canonical_array_arguments() {
    let dir = tempdir().unwrap();
    let mut mcp = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    let result = mcp.request("tools/list", json!({}));
    let tools = result["tools"].as_array().expect("tool list");
    for (name, field) in [
        ("pk2_stat", "paths"),
        ("pk2_glob", "patterns"),
        ("pk2_grep", "paths"),
        ("pk2_grep", "glob"),
        ("pk2_rm", "paths"),
        ("pk2_extract", "paths"),
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("missing {name} in tools/list"));
        assert_eq!(tool["inputSchema"]["properties"][field]["type"], "array", "{tool}");
    }
}

#[test]
fn stages_changes_until_save_and_reopens_the_saved_archive() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    create_archive(&path, &[("note.txt", "baseline\n")]);
    let mut mcp = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    mcp.open("data", &path);
    mcp.assert_dirty("data", false);
    assert_text(&mcp.read("data", "/note.txt"), &["baseline"]);

    mcp.write("data", "/note.txt", "staged\n");
    mcp.ok(
        "pk2_edit",
        json!({"archive": "data", "path": "/note.txt", "old": "staged", "new": "edited"}),
    );
    mcp.ok("pk2_cp", json!({"archive": "data", "source": "/note.txt", "dest": "/copy.txt"}));
    mcp.ok("pk2_mv", json!({"archive": "data", "source": "/copy.txt", "dest": "/moved.txt"}));
    assert_text(&mcp.read("data", "/note.txt"), &["edited"]);
    assert_text(&mcp.read("data", "/moved.txt"), &["edited"]);
    mcp.denied("pk2_read", json!({"archive": "data", "path": "/copy.txt"}));
    assert_eq!(disk_text(&path, "note.txt"), "baseline\n");
    mcp.assert_dirty("data", true);

    let diff = mcp.ok("pk2_diff", json!({"archive": "data", "limit": 1}));
    assert_eq!(diff["truncated"], true, "{diff}");
    assert_eq!(diff["next_skip"], 1, "{diff}");
    let next = mcp.ok("pk2_diff", json!({"archive": "data", "skip": 1, "limit": 1}));
    assert_eq!(next["truncated"], false, "{next}");
    assert_eq!(records(&diff).len(), 1, "{diff}");
    assert_eq!(records(&next).len(), 1, "{next}");
    let mut paths =
        [&records(&diff)[0]["path"], &records(&next)[0]["path"]].map(|path| path.as_str().unwrap());
    paths.sort_unstable();
    assert_eq!(paths, ["/moved.txt", "/note.txt"]);
    mcp.denied("pk2_close", json!({"archive": "data"}));

    mcp.ok("pk2_save", json!({"archive": "data"}));
    mcp.assert_dirty("data", false);
    let diff = mcp.ok("pk2_diff", json!({"archive": "data"}));
    assert!(records(&diff).is_empty(), "{diff}");
    assert_eq!(disk_text(&path, "note.txt"), "edited\n");
    assert_eq!(disk_text(&path, "moved.txt"), "edited\n");
    mcp.ok("pk2_close", json!({"archive": "data"}));
    mcp.open("data", &path);
    assert_text(&mcp.read("data", "/moved.txt"), &["edited"]);
}

#[test]
fn failed_partial_mutation_cannot_be_saved_and_discard_reloads_disk() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    create_archive(&path, &[("keep.txt", "original\n")]);
    let mut mcp = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    mcp.open("data", &path);
    mcp.write("data", "/draft.txt", "draft\n");

    mcp.denied("pk2_rm", json!({"archive": "data", "paths": ["/keep.txt", "/missing.txt"]}));
    mcp.denied("pk2_read", json!({"archive": "data", "path": "/draft.txt"}));
    mcp.denied("pk2_diff", json!({"archive": "data"}));
    mcp.denied("pk2_save", json!({"archive": "data"}));
    assert_eq!(disk_text(&path, "keep.txt"), "original\n");

    mcp.ok("pk2_discard", json!({"archive": "data"}));
    mcp.assert_dirty("data", false);
    assert_text(&mcp.read("data", "/keep.txt"), &["original"]);
    mcp.denied("pk2_read", json!({"archive": "data", "path": "/draft.txt"}));
    mcp.ok("pk2_rm", json!({"archive": "data", "paths": ["/keep.txt"]}));
    mcp.denied("pk2_read", json!({"archive": "data", "path": "/keep.txt"}));
    mcp.ok("pk2_discard", json!({"archive": "data"}));
    assert_text(&mcp.read("data", "/keep.txt"), &["original"]);
}

#[test]
fn rejects_saving_over_an_external_update() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    create_archive(&path, &[("note.txt", "original\n")]);
    let mut stale = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    stale.open("stale", &path);
    stale.write("stale", "/note.txt", "stale draft\n");

    let newer = "newer version\n".repeat(400);
    {
        let mut archive = Pk2::open(&path, KEY).unwrap();
        let mut file = archive.create_file_truncate("/note.txt").unwrap();
        file.write_all(newer.as_bytes()).unwrap();
        file.flush().unwrap();
    }

    stale.denied("pk2_save", json!({"archive": "stale"}));
    stale.assert_dirty("stale", true);
    assert_eq!(disk_text(&path, "note.txt"), newer);
    stale.ok("pk2_discard", json!({"archive": "stale"}));
    stale.assert_dirty("stale", false);
    let current =
        stale.ok("pk2_read", json!({"archive": "stale", "path": "/note.txt", "lines": [400, 400]}));
    assert_text(&current, &["newer version"]);
}

#[test]
fn paginates_matching_records_without_duplicates_or_a_spurious_final_cursor() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    create_archive(&path, &[("note.txt", "zero\none\ntwo\nthree\nfour\nfive\n")]);
    let mut mcp = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    mcp.open("data", &path);

    let first = mcp.ok(
        "pk2_read",
        json!({"archive": "data", "path": "/note.txt", "lines": [2, 5], "limit": 2}),
    );
    assert_text(&first, &["one", "two"]);
    assert_eq!(first["truncated"], true, "{first}");
    assert_eq!(first["next_skip"], 2, "{first}");
    let next = mcp.ok("pk2_read", json!({"archive": "data", "path": "/note.txt", "lines": [2, 5], "limit": 2, "skip": first["next_skip"]}));
    assert_text(&next, &["three", "four"]);
    assert_eq!(next["truncated"], false, "{next}");
    assert!(next.get("next_skip").is_none(), "{next}");

    let past = mcp.ok(
        "pk2_read",
        json!({"archive": "data", "path": "/note.txt", "lines": [2, 5], "limit": 2, "skip": 5}),
    );
    assert!(records(&past).is_empty(), "{past}");
    assert_eq!(past["truncated"], false, "{past}");
}

#[test]
fn paginates_by_encoded_size_and_reports_oversized_records() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    let line = "\"".repeat(20_000);
    create_archive(
        &path,
        &[("small.txt", &format!("{line}\n{line}\n")), ("huge.txt", &line.repeat(2))],
    );
    let mut mcp = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    mcp.open("data", &path);
    let first = mcp.read("data", "/small.txt");
    assert_text(&first, &[&line]);
    assert_eq!(first["next_skip"], 1);
    let last = mcp.ok("pk2_read", json!({"archive":"data","path":"/small.txt","skip":1}));
    assert_eq!(records(&last)[0]["line"], 2);
    assert_eq!(last["truncated"], false);
    mcp.denied("pk2_read", json!({"archive":"data","path":"/huge.txt"}));
}

#[test]
fn distinguishes_lookup_encoding_and_edit_errors() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    create_archive(&path, &[("note.txt", "a a\n")]);
    let mut mcp = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    mcp.open("data", &path);
    for (tool, args, expected) in [
        ("pk2_read", json!({"archive":"data","path":"/absent"}), "not_found"),
        (
            "pk2_read",
            json!({"archive":"data","path":"/note.txt","encoding":"no-such-encoding"}),
            "encoding",
        ),
        (
            "pk2_edit",
            json!({"archive":"data","path":"/note.txt","old":"a","new":"b"}),
            "ambiguous_edit",
        ),
    ] {
        let result = mcp.call(tool, args);
        assert_eq!(result["isError"], true, "{result}");
        let error: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(error["code"], expected, "{error}");
    }
}

#[test]
fn denies_paths_outside_configured_roots_and_transfer_is_opt_in() {
    let dir = tempdir().unwrap();
    let archives = dir.path().join("archives");
    let outside = dir.path().join("archives-other");
    fs::create_dir(&archives).unwrap();
    fs::create_dir(&outside).unwrap();
    let inside_pk2 = archives.join("data.pk2");
    let outside_pk2 = outside.join("data.pk2");
    create_archive(&inside_pk2, &[("note.txt", "archive\n")]);
    create_archive(&outside_pk2, &[("note.txt", "outside\n")]);
    let source = archives.join("source.txt");
    fs::write(&source, "host\n").unwrap();
    let dest = archives.join("output");
    let mut mcp = Mcp::start(&[&archives], &[], Access::ReadWrite);

    mcp.denied("pk2_open", json!({"name": "data", "path": outside_pk2}));
    mcp.denied("pk2_open", json!({"name": "data", "path": archives.join("..").join("archives-other").join("data.pk2")}));
    mcp.open("data", &inside_pk2);
    mcp.denied("pk2_import", json!({"archive": "data", "source": source, "path": "/source.txt"}));
    mcp.denied("pk2_extract", json!({"archive": "data", "paths": ["/note.txt"], "to": dest}));
    assert!(!dest.exists());
    mcp.assert_dirty("data", false);
    assert_text(&mcp.read("data", "/note.txt"), &["archive"]);
}

#[test]
fn transfers_staged_data_within_roots_without_overwriting_host_files() {
    let dir = tempdir().unwrap();
    let archive_root = dir.path().join("archives");
    let import_root = dir.path().join("in");
    let extract_root = dir.path().join("out");
    let outside = dir.path().join("out-other");
    for path in [&archive_root, &import_root, &extract_root, &outside] {
        fs::create_dir(path).unwrap();
    }
    let path = archive_root.join("data.pk2");
    create_archive(&path, &[("note.txt", "archive\n")]);
    let source = import_root.join("source.txt");
    let outside_source = outside.join("source.txt");
    fs::write(&source, "inside source\n").unwrap();
    fs::write(&outside_source, "outside source\n").unwrap();
    let mut mcp = Mcp::start(&[&archive_root], &[&import_root, &extract_root], Access::ReadWrite);
    mcp.open("data", &path);

    mcp.denied(
        "pk2_import",
        json!({"archive": "data", "source": outside_source, "path": "/imported.txt"}),
    );
    mcp.denied("pk2_read", json!({"archive": "data", "path": "/imported.txt"}));
    mcp.ok("pk2_import", json!({"archive": "data", "source": source, "path": "/imported.txt"}));
    assert_text(&mcp.read("data", "/imported.txt"), &["inside source"]);
    mcp.denied(
        "pk2_extract",
        json!({"archive": "data", "paths": ["/imported.txt"], "to": outside}),
    );
    assert!(!outside.join("imported.txt").exists());

    let dest = extract_root.join("new");
    let args = json!({"archive": "data", "paths": ["/imported.txt"], "to": dest});
    mcp.ok("pk2_extract", args.clone());
    let exported = dest.join("imported.txt");
    assert_eq!(fs::read_to_string(&exported).unwrap(), "inside source\n");
    fs::write(&exported, "host edit\n").unwrap();
    mcp.denied("pk2_extract", args);
    assert_eq!(fs::read_to_string(&exported).unwrap(), "host edit\n");
}

#[test]
fn read_only_allows_queries_but_denies_archive_and_host_writes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    create_archive(&path, &[("note.txt", "original\n")]);
    let source = dir.path().join("source.txt");
    fs::write(&source, "host\n").unwrap();
    let dest = dir.path().join("output");
    let mut mcp = Mcp::start(&[dir.path()], &[dir.path()], Access::ReadOnly);
    mcp.open("data", &path);
    assert_text(&mcp.read("data", "/note.txt"), &["original"]);
    mcp.denied(
        "pk2_write",
        json!({"archive": "data", "path": "/note.txt", "content": "replacement"}),
    );
    mcp.denied("pk2_import", json!({"archive": "data", "source": source, "path": "/source.txt"}));
    mcp.denied("pk2_extract", json!({"archive": "data", "paths": ["/note.txt"], "to": dest}));
    mcp.denied("pk2_save", json!({"archive": "data"}));
    mcp.assert_dirty("data", false);
    assert_text(&mcp.read("data", "/note.txt"), &["original"]);
    assert_eq!(disk_text(&path, "note.txt"), "original\n");
    assert!(!dest.exists());
}

#[path = "../../test-data/queries.rs"]
mod query_fixture;

fn assert_query_pages(mcp: &mut Mcp, tool: &str, mut args: Value, expected: &[Value]) {
    const LIMIT: usize = 2;

    args["limit"] = json!(LIMIT);
    let mut skip = 0;
    for (index, chunk) in expected.chunks(LIMIT).enumerate() {
        let end = index * LIMIT + chunk.len();
        let more = end < expected.len();
        let mut wanted = json!({"records":chunk,"truncated":more});
        if more {
            wanted["next_skip"] = json!(end);
        }
        args["skip"] = json!(skip);
        let page = mcp.ok(tool, args.clone());
        assert_eq!(page, wanted, "{tool} with {args}");
        if more {
            skip = page["next_skip"].as_u64().unwrap();
        }
    }
    for skip in [expected.len(), expected.len() + 1] {
        args["skip"] = json!(skip);
        assert_eq!(
            mcp.ok(tool, args.clone()),
            json!({"records":[],"truncated":false}),
            "{tool} with {args}"
        );
    }
}

#[test]
fn query_tools_match_cli_batch_records_with_exact_pages() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    query_fixture::create(&path);
    let mut mcp = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    mcp.open("data", &path);

    for (mut request, expected) in query_fixture::batch_cases() {
        let op = request.as_object_mut().unwrap().remove("op").unwrap();
        let tool = format!("pk2_{}", op.as_str().unwrap());
        request["archive"] = json!("data");
        let full = mcp.ok(&tool, request.clone());
        if records(&expected).len() > 1 {
            assert_query_pages(&mut mcp, &tool, request, records(&full));
        }
        assert_eq!(query_fixture::normalize_file_mtimes(full), expected, "{tool}");
    }
}

#[test]
fn archive_list_and_staged_diff_paginate_in_exact_order() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("alpha.pk2");
    query_fixture::create(&path);
    let mut mcp = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    for name in ["charlie", "bravo", "delta"] {
        let path = dir.path().join(format!("{name}.pk2"));
        create_archive(&path, &[("note.txt", name)]);
        mcp.open(name, &path);
    }
    mcp.open("alpha", &path);
    for mut edit in query_fixture::edits() {
        let op = edit.as_object_mut().unwrap().remove("op").unwrap();
        let tool = format!("pk2_{}", op.as_str().unwrap());
        edit["archive"] = json!("alpha");
        mcp.ok(&tool, edit);
    }

    let archives = ["alpha", "bravo", "charlie", "delta"].map(|name| {
        let path = dir.path().join(format!("{name}.pk2")).canonicalize().unwrap();
        json!({"name":name,"path":path,"dirty":name == "alpha"})
    });
    assert_query_pages(&mut mcp, "pk2_archives", json!({}), &archives);

    let args = json!({"archive":"alpha"});
    let diff = query_fixture::diff();
    assert_eq!(mcp.ok("pk2_diff", args.clone()), diff);
    assert_query_pages(&mut mcp, "pk2_diff", args, records(&diff));
}

fn tool_request(id: u64, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}})
}

fn receive_rpc(lines: &Receiver<std::io::Result<String>>) -> (u64, Value) {
    let line = lines.recv_timeout(WAIT).expect("waiting for JSON-RPC response").unwrap();
    let mut response: Value = serde_json::from_str(&line).expect("JSON-RPC response");
    assert_eq!(response["jsonrpc"], "2.0", "{response}");
    assert!(response.get("error").is_none(), "{response}");
    let id = response["id"].as_u64().expect("response ID");
    let result = response.as_object_mut().unwrap().remove("result").expect("response result");
    (id, result)
}

fn tool_page(result: &Value) -> Value {
    assert_ne!(result["isError"], true, "{result}");
    let content = &result["content"][0];
    assert_eq!(content["type"], "text", "{result}");
    serde_json::from_str(content["text"].as_str().unwrap()).expect("JSON response in text content")
}

impl Mcp {
    fn pipeline(&mut self, requests: [(&str, Value, Value); 2]) {
        let mut pending = std::collections::BTreeMap::new();
        for (name, args, expected) in requests {
            self.id += 1;
            self.send(&tool_request(self.id, name, args));
            pending.insert(self.id, expected);
        }
        for _ in 0..pending.len() {
            let (id, result) = receive_rpc(&self.lines);
            let expected =
                pending.remove(&id).unwrap_or_else(|| panic!("unexpected response ID {id}"));
            assert_eq!(tool_page(&result), expected, "response to #{id}");
        }
    }
}

#[test]
fn outstanding_requests_on_distinct_sessions_keep_replies_and_edits_separate() {
    let dir = tempdir().unwrap();
    let mut mcp = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    let sessions =
        [("left", "left baseline", "first change"), ("right", "right baseline", "second")];
    for (name, baseline, _) in sessions {
        let path = dir.path().join(format!("{name}.pk2"));
        create_archive(&path, &[("note.txt", baseline)]);
        mcp.open(name, &path);
    }
    mcp.pipeline(sessions.map(|(archive, _, content)| {
        (
            "pk2_write",
            json!({"archive":archive,"path":"/note.txt","content":content}),
            json!({"records":[{"op":"write","path":"/note.txt","size":content.len()}],"truncated":false}),
        )
    }));
    mcp.pipeline(sessions.map(|(archive, _, text)| {
        (
            "pk2_read",
            json!({"archive":archive,"path":"/note.txt"}),
            json!({"records":[{"path":"/note.txt","line":1,"text":text}],"truncated":false}),
        )
    }));
    for (name, baseline, _) in sessions {
        assert_eq!(disk_text(&dir.path().join(format!("{name}.pk2")), "note.txt"), baseline);
    }
}

#[test]
fn outstanding_writes_to_one_archive_publish_together() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    create_archive(&path, &[]);
    let mut mcp = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    mcp.open("data", &path);
    mcp.pipeline(["/a", "/b"].map(|entry| {
        (
            "pk2_write",
            json!({"archive":"data","path":entry,"content":entry}),
            json!({"records":[{"op":"write","path":entry,"size":2}],"truncated":false}),
        )
    }));
    mcp.ok("pk2_save", json!({"archive":"data"}));
    assert_eq!(disk_text(&path, "a"), "/a");
    assert_eq!(disk_text(&path, "b"), "/b");
}

#[test]
fn stdin_eof_exits_successfully_without_publishing_unsaved_edits() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.pk2");
    create_archive(&path, &[("note.txt", "baseline\n")]);
    let baseline = fs::read(&path).unwrap();
    let mut mcp = Mcp::start(&[dir.path()], &[], Access::ReadWrite);
    mcp.open("data", &path);
    mcp.write("data", "/note.txt", "unsaved\n");
    assert_text(&mcp.read("data", "/note.txt"), &["unsaved"]);
    drop(mcp.child.stdin.take());
    assert!(matches!(mcp.lines.recv_timeout(WAIT), Err(mpsc::RecvTimeoutError::Disconnected)));
    assert!(mcp.child.wait().unwrap().success());
    assert_eq!(fs::read(&path).unwrap(), baseline);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
