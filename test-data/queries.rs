use std::io;
use std::path::Path;

use pk2_sync::sync::Pk2;
use serde_json::{Value, json};

pub(super) const KEY: &str = "169841";

pub(super) fn create(path: &Path) {
    let binary: [u8; 68] = std::array::from_fn(|index| index as u8);
    let mut archive = Pk2::create_new(path, KEY).unwrap();
    for (name, bytes) in [
        (
            "/a.txt",
            b"header\r\nNEEDLE one\r\nplain\r\nneedle two\r\nlast\r\ntrailer\r\n".as_slice(),
        ),
        ("/b.txt", b"needle three\nb finish\n".as_slice()),
        ("/docs/c.txt", b"c start\nneedle four\n".as_slice()),
        ("/z.bin", binary.as_slice()),
    ] {
        let mut file = archive.create_file(name).unwrap();
        io::Write::write_all(&mut file, bytes).unwrap();
        io::Write::flush(&mut file).unwrap();
    }
}

pub(super) fn edits() -> [Value; 4] {
    [
        json!({"op":"write","path":"/a.txt","content":"changed a\n"}),
        json!({"op":"write","path":"/docs/c.txt","content":"changed c\n"}),
        json!({"op":"write","path":"/new.txt","content":"added\n"}),
        json!({"op":"rm","paths":["/b.txt"]}),
    ]
}

pub(super) fn normalize_file_mtimes(mut page: Value) -> Value {
    for record in page["records"].as_array_mut().expect("query records") {
        if record["type"] == "file" {
            let modified = record["modified"].as_str().expect("file modification timestamp");
            assert!(modified.ends_with('Z') && modified != "1970-01-01T00:00:00Z", "{record}");
            record["modified"] = Value::String("<mtime>".into());
        }
    }
    page
}

pub(super) fn batch_cases() -> Vec<(Value, Value)> {
    serde_json::from_str(
        r##"[
  [{"op":"ls","path":"/"}, {"records":[
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/a.txt","size":54,"type":"file"},
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/b.txt","size":22,"type":"file"},
    {"created":"1970-01-01T00:00:00Z","modified":"1970-01-01T00:00:00Z","path":"/docs","size":null,"type":"directory"},
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/z.bin","size":68,"type":"file"}
  ],"truncated":false}],
  [{"op":"tree","path":"/","depth":2}, {"records":[
    {"created":"1970-01-01T00:00:00Z","modified":"1970-01-01T00:00:00Z","path":"/","size":null,"type":"directory"},
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/a.txt","size":54,"type":"file"},
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/b.txt","size":22,"type":"file"},
    {"created":"1970-01-01T00:00:00Z","modified":"1970-01-01T00:00:00Z","path":"/docs","size":null,"type":"directory"},
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/docs/c.txt","size":20,"type":"file"},
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/z.bin","size":68,"type":"file"}
  ],"truncated":false}],
  [{"op":"stat","paths":["/z.bin","/docs","/b.txt","/a.txt"]}, {"records":[
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/z.bin","size":68,"type":"file"},
    {"created":"1970-01-01T00:00:00Z","modified":"1970-01-01T00:00:00Z","path":"/docs","size":null,"type":"directory"},
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/b.txt","size":22,"type":"file"},
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/a.txt","size":54,"type":"file"}
  ],"truncated":false}],
  [{"op":"glob","patterns":["/*.TXT","/DOCS/*.TXT","/z.*","/a.txt"]}, {"records":[
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/a.txt","size":54,"type":"file"},
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/b.txt","size":22,"type":"file"},
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/docs/c.txt","size":20,"type":"file"},
    {"created":"1970-01-01T00:00:00Z","modified":"<mtime>","path":"/z.bin","size":68,"type":"file"}
  ],"truncated":false}],
  [{"op":"read","path":"/a.txt","lines":[2,5]}, {"records":[
    {"line":2,"path":"/a.txt","text":"NEEDLE one"},
    {"line":3,"path":"/a.txt","text":"plain"},
    {"line":4,"path":"/a.txt","text":"needle two"},
    {"line":5,"path":"/a.txt","text":"last"}
  ],"truncated":false}],
  [{"op":"grep","pattern":"needle","paths":["/"],"glob":["/*.txt","/docs/*.txt"],"fixed_strings":true,"ignore_case":true,"context":1}, {"records":[
    {"line":1,"matched":false,"path":"/a.txt","text":"header"},
    {"line":2,"matched":true,"path":"/a.txt","text":"NEEDLE one"},
    {"line":3,"matched":false,"path":"/a.txt","text":"plain"},
    {"line":4,"matched":true,"path":"/a.txt","text":"needle two"},
    {"line":5,"matched":false,"path":"/a.txt","text":"last"},
    {"line":1,"matched":true,"path":"/b.txt","text":"needle three"},
    {"line":2,"matched":false,"path":"/b.txt","text":"b finish"},
    {"line":1,"matched":false,"path":"/docs/c.txt","text":"c start"},
    {"line":2,"matched":true,"path":"/docs/c.txt","text":"needle four"}
  ],"truncated":false}],
  [{"op":"hex","path":"/z.bin","offset":1,"length":64}, {"records":[
    {"ascii":"................","hex":"01 02 03 04 05 06 07 08 09 0a 0b 0c 0d 0e 0f 10","offset":1,"path":"/z.bin"},
    {"ascii":"............... ","hex":"11 12 13 14 15 16 17 18 19 1a 1b 1c 1d 1e 1f 20","offset":17,"path":"/z.bin"},
    {"ascii":"!\"#$%&'()*+,-./0","hex":"21 22 23 24 25 26 27 28 29 2a 2b 2c 2d 2e 2f 30","offset":33,"path":"/z.bin"},
    {"ascii":"123456789:;<=>?@","hex":"31 32 33 34 35 36 37 38 39 3a 3b 3c 3d 3e 3f 40","offset":49,"path":"/z.bin"}
  ],"truncated":false}],
  [{"op":"du","path":"/docs"}, {"records":[{"directories":0,"files":1,"path":"/docs","size":20}],"truncated":false}],
  [{"op":"info"}, {"records":[{"archive_size":8192,"directories":1,"encrypted":true,"files":4,"size":164}],"truncated":false}],
  [{"op":"verify"}, {"records":[{"files":4,"verified":true}],"truncated":false}]
]"##,
    )
    .unwrap()
}

pub(super) fn diff() -> Value {
    json!({"records":[
        {"after":"file","before":"file","change":"modified","path":"/a.txt"},
        {"after":"file","before":"file","change":"modified","path":"/docs/c.txt"},
        {"after":"file","before":null,"change":"added","path":"/new.txt"},
        {"after":null,"before":"file","change":"removed","path":"/b.txt"},
    ],"truncated":false})
}
