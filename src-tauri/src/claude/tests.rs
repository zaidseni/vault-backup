//! What Claude can and cannot do, on temporary drives.

use super::*;
use crate::offline_tests::{Bench, T};
use crate::plan;
use crate::scan::ScanMode;
use rusqlite::params;

fn on(b: &Bench) {
    db::set_setting(&b.c(), "claude", "1").unwrap();
}

fn hide(b: &Bench, list: &[(&str, &str)]) {
    let v: Vec<HiddenFolder> = list.iter().map(|(l, f)| HiddenFolder { location_id: l.to_string(), folder: f.to_string() }).collect();
    db::set_setting(&b.c(), HIDDEN, &serde_json::to_string(&v).unwrap()).unwrap();
}

/// A request the way the helper sends it.
fn call(b: &Bench, what: &str, with: Value) -> Result<Value, String> {
    let v: Value = serde_json::from_str(&serve(&b.db, &json!({ "ask": what, "with": with }).to_string(), &|| {})).unwrap();
    match v.get("error") {
        Some(e) => Err(e.as_str().unwrap().to_string()),
        None => Ok(v["ok"].clone()),
    }
}

fn pair(goes: (&str, &str), stays: (&str, &str)) -> Value {
    json!({ "drive": goes.0, "path": goes.1, "keep_drive": stays.0, "keep_path": stays.1 })
}

fn erase(b: &Bench, files: Vec<Value>) -> Result<Value, String> {
    call(b, "suggest", json!({ "kind": "erase", "title": "Extra copies", "why": "They are on both vaults", "files": files }))
}

fn agree(b: &Bench, v: &Value) -> Result<crate::suggest::Taken> {
    suggest::agree(&b.c(), &b.locs(), v["id"].as_i64().unwrap())
}

fn states(b: &Bench) -> Vec<(String, String, String, String)> {
    let mut v: Vec<_> = b.actions().into_iter().map(|a| (a.kind, a.target_location_id, a.target_rel, a.status)).collect();
    v.sort();
    v
}

/// Two vaults with three files on both, read in full.
fn two(tag: &str) -> Bench {
    let b = Bench::new(tag, &[("a", "vault"), ("b", "vault")]);
    for id in ["a", "b"] {
        for n in ["one", "two", "three"] {
            b.put(id, &format!("Movies/{n}.mkv"), format!("{n} {n} {n}").as_bytes(), T);
        }
    }
    b.scan_all(ScanMode::Deep);
    on(&b);
    b
}

// ------------------------------------------------------------ the protocol

fn say(v: Value) -> Value {
    let out = reply(&v.to_string(), &|what, a| if what == "find" { Err(format!("no luck\nwith {a}")) } else { Ok(json!({ "asked": what })) }).expect("an answer");
    assert!(!out.contains('\n'), "one message, one line");
    serde_json::from_str(&out).unwrap()
}

#[test]
fn it_speaks_both_generations_of_the_protocol() {
    let r = say(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } } }));
    assert_eq!((r["id"].as_i64(), r["result"]["protocolVersion"].as_str(), r["result"]["serverInfo"]["name"].as_str()), (Some(1), Some("2025-06-18"), Some("vault-backup")));
    assert!(r["result"]["instructions"].as_str().unwrap().contains("You cannot approve"));
    assert_eq!(say(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "1999-01-01" } }))["result"]["protocolVersion"], LEGACY[0]);
    assert!(reply(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, &|_, _| unreachable!()).is_none());

    let meta = |v: &str| json!({ "io.modelcontextprotocol/protocolVersion": v, "io.modelcontextprotocol/clientCapabilities": {} });
    let r = say(json!({ "jsonrpc": "2.0", "id": "d", "method": "server/discover", "params": { "_meta": meta(MODERN) } }));
    let r = &r["result"];
    assert_eq!((r["resultType"].as_str(), r["supportedVersions"][0].as_str(), r["cacheScope"].as_str(), r["ttlMs"].is_u64()), (Some("complete"), Some(MODERN), Some("private"), true));
    assert_eq!(r["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "vault-backup");
    let r = say(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": { "_meta": meta("2030-01-01") } }));
    assert_eq!((r["error"]["code"].as_i64(), r["error"]["data"]["supported"][0].as_str()), (Some(-32022), Some(MODERN)));
    let r = say(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": { "_meta": meta(MODERN) } }));
    assert!(r["result"]["ttlMs"].is_u64() && r["result"]["resultType"] == "complete");

    let r = say(json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "drives", "arguments": {} } }));
    assert_eq!((r["result"]["isError"].as_bool(), r["result"]["content"][0]["text"].as_str()), (Some(false), Some(r#"{"asked":"drives"}"#)));
    let r = say(json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "find", "arguments": { "words": "x" } } }));
    assert_eq!(r["result"]["isError"], true);
    for (m, code) in [
        (json!({ "id": 6, "method": "tools/call", "params": { "name": "apply_actions" } }), -32602),
        (json!({ "id": 6, "method": "tools/call", "params": { "name": "drives", "arguments": [] } }), -32602),
        (json!({ "id": 6, "method": "server/discover" }), -32602),
        (json!({ "id": 6, "method": "resources/list" }), -32601),
        (json!({ "id": 6 }), -32600),
    ] {
        assert_eq!(say(m.clone())["error"]["code"], code, "{m}");
    }
    assert!(reply("nonsense", &|_, _| unreachable!()).unwrap().contains("-32700"));
}

// ------------------------------------------------- what cannot be asked for

/// The list is closed: every command of the window is refused, whatever its
/// name, and the tools are these eleven.
#[test]
fn nothing_can_be_approved_started_or_erased_from_outside() {
    let b = two("closed");
    let names: Vec<String> = tools().as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, ["drives", "find", "folder", "duplicates", "duplicate_files", "suggest", "suggest_names", "plan", "suggest_card", "suggestions", "take_back"]);
    let commands: Vec<&str> = include_str!("../lib.rs").lines().filter_map(|l| l.trim().strip_prefix("commands::")).map(|l| l.trim_end_matches(',')).collect();
    assert!(commands.len() > 80 && commands.contains(&"apply_actions") && commands.contains(&"answer_suggestion"));
    for what in commands.into_iter().chain(["agree", "approve", "apply", "purge", "format", "settings", "no", "again", ""]) {
        assert!(call(&b, what, json!({ "id": 1, "ids": [1], "status": "approved", "answer": "agree" })).unwrap_err().contains("no request called"), "{what}");
    }
}

/// Whatever a request did wrong, the catalog lets this connection write
/// nothing but suggestions, and a card only as one.
#[test]
fn the_connection_can_write_suggestions_and_nothing_else() {
    let b = two("guard");
    hide(&b, &[("a", "Secret")]);
    let c = guarded(&b.db).unwrap();
    let tables: Vec<String> = b.c().prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert!(tables.len() > 15);
    for t in &tables {
        let mine = t.starts_with("suggestion");
        let col: String = b.c().query_row(&format!("SELECT name FROM pragma_table_info('{t}') LIMIT 1"), [], |r| r.get(0)).unwrap();
        for schema in ["main.", ""] {
            assert!(c.prepare(&format!("DELETE FROM {schema}{t}")).is_err(), "delete from {t}");
            if !(schema.is_empty() && matches!(t.as_str(), "files" | "twins")) {
                assert_eq!(c.prepare(&format!("UPDATE {schema}{t} SET {col} = {col}")).is_ok(), mine, "update {t}");
                assert_eq!(c.prepare(&format!("INSERT INTO {schema}{t}({col}) VALUES(1)")).is_ok(), mine || t == "routines", "insert into {t}");
            }
        }
    }
    let card = |id: &str, on: i64, status: &str| c.execute("INSERT INTO routines(id, name, enabled, scope, match, action, trigger, status, created_at, updated_at) VALUES(?1, 'x', ?2, '{}', '{}', '{}', '{}', ?3, '', '')", rusqlite::params![id, on, status]);
    for (id, on, status) in [("claude:1", 1, "active"), ("claude:1", 0, "active"), ("claude:1", 1, "suggested"), ("mine", 0, "suggested")] {
        assert!(card(id, on, status).unwrap_err().to_string().contains("only the owner"), "{id} {on} {status}");
    }
    assert!(card("claude:1", 0, "suggested").is_ok());
    for sql in ["DROP TRIGGER only_a_suggestion", "INSERT OR REPLACE INTO routines(id, name, created_at, updated_at) VALUES('claude:1', 'x', '', '')", "DROP TABLE actions", "DROP VIEW temp.files", "ATTACH 'x' AS x", "PRAGMA writable_schema = 1", "CREATE TABLE x(y)", "CREATE TEMP VIEW actions AS SELECT 1", "VACUUM", "DROP TRIGGER actions_approved"] {
        assert!(c.execute_batch(sql).is_err(), "{sql}");
    }
}

#[test]
fn switched_off_it_answers_nothing() {
    let b = two("off");
    assert!(call(&b, "drives", json!({})).is_ok());
    db::set_setting(&b.c(), "claude", "0").unwrap();
    for what in ["drives", "find", "suggestions", "suggest"] {
        assert!(call(&b, what, json!({})).unwrap_err().contains("switched"), "{what}");
    }
    // Off as delivered, and the hidden folders outlive a reset of the settings.
    hide(&b, &[("a", "Movies")]);
    on(&b);
    let s = crate::schedule::reset_settings(&b.c()).unwrap();
    assert!(!s.claude && s.claude_hidden.len() == 1);
    // A list that cannot be read must not mean that nothing is hidden.
    on(&b);
    db::set_setting(&b.c(), HIDDEN, "[{").unwrap();
    assert!(call(&b, "drives", json!({})).is_err() && guarded(&b.db).is_err());
}

// ----------------------------------------------------------------- reading

#[test]
fn the_answers_are_the_records_own_numbers() {
    let b = Bench::new("reads", &[("a", "vault"), ("b", "vault"), ("d", "device")]);
    b.put("a", "Movies/Old/film.mkv", &[1; 3000], T);
    b.put("b", "Movies/film - Copy.mkv", &[1; 3000], T);
    b.put("a", "Documents/Work/plan.PDF", b"plan", T + 86_400);
    b.put("a", "Documents/Work/2020/old.docx", b"older", T);
    b.put("d", "Pictures/new.jpg", b"picture", T);
    b.scan_all(ScanMode::Deep);
    on(&b);
    let d = call(&b, "drives", json!({})).unwrap();
    assert_eq!(d["drives"].as_array().unwrap().iter().map(|d| (d["name"].as_str().unwrap(), d["files_on_record"].as_i64().unwrap())).collect::<Vec<_>>(), [("D", 1), ("A", 3), ("B", 1)]);
    assert!(d["drives"][1]["cannot_be_relied_on"].is_null());

    let f = call(&b, "find", json!({ "limit": 2 })).unwrap();
    assert_eq!((f["all"]["files"].as_i64(), f["all"]["bytes"].as_i64(), f["next_offset"].as_i64()), (Some(5), Some(6000 + 4 + 5 + 7), Some(2)));
    let rest = call(&b, "find", json!({ "limit": 200, "offset": 2 })).unwrap();
    assert!(rest["files"].as_array().unwrap().len() == 3 && rest["next_offset"].is_null());
    for (with, n) in [
        (json!({ "words": "work PLAN" }), 1),
        (json!({ "kinds": ["video"] }), 2),
        (json!({ "types": [".pdf", "jpg"] }), 2),
        (json!({ "drive": "a", "folder": "documents/work" }), 2),
        (json!({ "min_mb": 1 }), 0),
        (json!({ "not_changed_for_days": 30 }), 5),
        (json!({ "changed_within_days": 30 }), 0),
    ] {
        assert_eq!(call(&b, "find", with.clone()).unwrap()["all"]["files"], n, "{with}");
    }
    let f = call(&b, "folder", json!({ "drive": "A", "folder": "Documents\\Work" })).unwrap();
    assert_eq!((f["all"]["files"].as_i64(), f["inside_largest_first"][0]["folder"].as_str(), f["inside_largest_first"][1]["file"].as_str()), (Some(2), Some("2020"), Some("plan.PDF")));

    let d = call(&b, "duplicates", json!({ "between": "vaults" })).unwrap();
    let app = library::dedup_pairs(&b.c(), &DedupOptions { scope: "vaults".into(), ..Default::default() }, &b.locs(), 100).unwrap();
    assert_eq!((d["all"]["files"].as_i64(), d["all"]["bytes"].as_i64(), d["folder_pairs"].as_i64()), (Some(app.total_files), Some(app.total_wasted), Some(1)));
    let f = call(&b, "duplicate_files", json!({ "between": "vaults", "pair": d["pairs_largest_first"][0]["pair"] })).unwrap();
    assert_eq!((f["files"].as_i64(), f["largest_first"][0]["read_in_full"].as_bool()), (Some(1), Some(true)));

    for (what, with, why) in [
        ("folder", json!({ "drive": "Z" }), "no drive called Z"),
        ("folder", json!({ "drive": "A", "folder": "../b" }), "plain path"),
        ("folder", json!({}), "drive is missing"),
        ("find", json!({ "kinds": ["films"] }), "not a kind"),
        ("find", json!({ "limit": -1 }), "whole number"),
        ("find", json!({ "words": 5 }), "must be text"),
        ("duplicates", json!({}), "between is missing"),
    ] {
        assert!(call(&b, what, with.clone()).unwrap_err().contains(why), "{what} {with}");
    }
}

#[test]
fn a_hidden_folder_is_in_no_answer() {
    let b = Bench::new("hidden", &[("a", "vault"), ("b", "vault")]);
    for id in ["a", "b"] {
        b.put(id, "Documents/\u{c4}rzte/zebra1.pdf", b"private private", T);
        b.put(id, "Documents/Open/plan.pdf", b"plan plan", T);
    }
    b.put("a", "Documents/\u{c4}rzte/deep/er/zebra2.mkv", &[7; 900], T);
    b.put("a", "Documents/\u{c4}rzte zwei/near.pdf", b"near", T);
    b.scan_all(ScanMode::Deep);
    on(&b);
    let ask_all = |b: &Bench| -> String {
        let mut s = String::new();
        for (what, with) in [
            ("drives", json!({})),
            ("find", json!({})),
            ("find", json!({ "words": "zebra1" })),
            ("find", json!({ "folder": "Documents/\u{c4}rzte" })),
            ("folder", json!({ "drive": "a" })),
            ("folder", json!({ "drive": "a", "folder": "Documents" })),
            ("folder", json!({ "drive": "a", "folder": "Documents/\u{c4}rzte" })),
            ("folder", json!({ "drive": "a", "folder": "Documents/\u{c4}rzte/deep" })),
            ("duplicates", json!({ "between": "vaults" })),
            ("duplicates", json!({ "between": "inside_one_vault" })),
        ] {
            s += &format!("{:?}\n", call(b, what, with));
        }
        s
    };
    assert!(ask_all(&b).contains("zebra1") && ask_all(&b).contains("zebra2"));
    // Another spelling of the capitals, also beyond ASCII, is the same folder.
    hide(&b, &[("a", "documents\\\u{e4}rzte\\"), ("b", "Documents/\u{c4}rzte")]);
    let all = ask_all(&b);
    assert!(!all.contains("zebra") && all.contains("plan.pdf") && all.contains("near.pdf"), "{all}");
    let d = call(&b, "drives", json!({})).unwrap();
    assert_eq!((d["drives"][0]["files_on_record"].as_i64(), d["drives"][1]["files_on_record"].as_i64()), (Some(2), Some(1)));
    assert_eq!(call(&b, "duplicates", json!({ "between": "vaults" })).unwrap()["all"]["files"], 1);
    // Nor can it be reached by a name Claude knows from elsewhere.
    let z = "Documents/\u{c4}rzte/zebra1.pdf";
    assert!(erase(&b, vec![pair(("b", z), ("a", z))]).is_err());
    assert!(call(&b, "suggest", json!({ "kind": "copy", "title": "x", "why": "x", "files": [{ "drive": "a", "path": "Documents/\u{c4}rzte" }], "to_drive": "b", "to_folder": "Others" })).unwrap_err().contains("not on record"));
    // A whole folder goes without what is hidden in it.
    let s = call(&b, "suggest", json!({ "kind": "copy", "title": "x", "why": "x", "files": [{ "drive": "a", "path": "Documents" }], "to_drive": "b", "to_folder": "Others" })).unwrap();
    assert_eq!(s["files"], 2);
    // Hidden on one drive only: the copy there does not show through the other.
    hide(&b, &[("a", "Documents/\u{c4}rzte")]);
    assert_eq!(call(&b, "duplicates", json!({ "between": "vaults" })).unwrap()["all"]["files"], 1);
    // A whole drive.
    hide(&b, &[("a", "")]);
    let d = call(&b, "drives", json!({})).unwrap();
    assert_eq!(d["drives"].as_array().unwrap().iter().map(|d| d["name"].as_str().unwrap()).collect::<Vec<_>>(), ["B"]);
    assert!(call(&b, "folder", json!({ "drive": "a" })).unwrap_err().contains("The drives are: B."));
}

// ------------------------------------------------------------- suggestions

#[test]
fn a_suggestion_changes_nothing_until_the_owner_agrees() {
    let b = two("quiet");
    let before = states(&b);
    let s = erase(&b, vec![pair(("b", "Movies/one.mkv"), ("a", "Movies/one.mkv"))]).unwrap();
    assert_eq!((s["files"].as_i64(), s["left_out"].as_object().unwrap().len()), (Some(1), 0));
    crate::plan::rebuild(&b.db).unwrap();
    assert_eq!(states(&b), before, "the changes do not know of it");
    b.go("b");
    assert!(b.at("b", "Movies/one.mkv").exists());
    let list = suggest::list(&b.c(), &b.locs(), 10).unwrap();
    assert_eq!((list.len(), list[0].files, list[0].likely, list[0].status.as_str(), &list[0].on, &list[0].other), (1, 1, 0, "open", &vec!["B".to_string()], &vec!["A".to_string()]));

    assert_eq!(agree(&b, &s).unwrap().files, 1);
    crate::plan::rebuild(&b.db).unwrap();
    assert_eq!(b.one("Movies/one.mkv").status, "approved");
    assert!(b.at("b", "Movies/one.mkv").exists(), "and it still waits for Do it now");
    assert!(agree(&b, &s).unwrap_err().to_string().contains("decided already"));
    assert!(call(&b, "take_back", json!({ "id": s["id"] })).unwrap_err().contains("decided already"));
    assert_eq!(call(&b, "suggestions", json!({})).unwrap()[0]["answer"], "agreed");
}

/// From the chat to the trash and back, through a real pipe and the protocol.
#[test]
fn from_the_chat_to_the_trash_and_back() {
    let b = two("whole-way");
    let name = format!(r"\\.\pipe\vault-backup-test-{}", uuid::Uuid::new_v4());
    let mut server = pipe::Server::new(&name).unwrap();
    assert!(pipe::Server::new(&name).is_err(), "nobody else can answer in its place");
    let (db, changes) = (b.db.clone(), std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)));
    let count = changes.clone();
    let app = std::thread::spawn(move || {
        for _ in 0..6 {
            server.one(&mut |l| Some(serve(&db, l, &|| { count.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }))).unwrap();
        }
    });
    let chat = |tool: &str, with: Value| -> Value {
        let line = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": with } }).to_string();
        let r: Value = serde_json::from_str(&reply(&line, &|w, a| pipe::ask(&name, w, a)).unwrap()).unwrap();
        assert_eq!(r["result"]["isError"], false, "{r}");
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    // A caller that hangs up, one that says nothing, one that says too much.
    drop(std::fs::OpenOptions::new().read(true).write(true).open(&name).unwrap());
    let open = || loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(&name) {
            Ok(f) => break f,
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let silent = open();
    std::thread::sleep(Duration::from_millis(1300));
    drop(silent);
    let _ = open().write_all(&vec![b'x'; MAX_REQUEST + 4096]);

    let d = chat("duplicates", json!({ "between": "vaults" }));
    assert_eq!(d["all"]["files"], 3);
    let s = chat("suggest", json!({ "kind": "erase", "title": "Films on both", "why": "One copy is enough", "between": "vaults", "pairs": [d["pairs_largest_first"][0]["pair"]] }));
    assert_eq!(s["files"], 3);
    chat("suggestions", json!({}));
    app.join().unwrap();
    assert_eq!(changes.load(std::sync::atomic::Ordering::Relaxed), 1, "the window hears of the suggestion only");
    assert!(pipe::ask(&name, "drives", &json!({})).unwrap_err().contains("does not answer"));

    agree(&b, &s).unwrap();
    crate::plan::rebuild(&b.db).unwrap();
    let (keep, goes) = if b.one("Movies/one.mkv").target_location_id == "a" { ("b", "a") } else { ("a", "b") };
    b.go(goes);
    assert!(!b.at(goes, "Movies/one.mkv").exists() && b.at(keep, "Movies/one.mkv").exists());
    assert_eq!(b.trashed(goes), ["one.mkv", "three.mkv", "two.mkv"]);
    let session = db::list_sessions(&b.c(), 1).unwrap()[0].id;
    let r = crate::undo::undo_session(&b.db, &b.locs(), session).unwrap();
    assert_eq!((r.undone, r.failed), (3, 0), "{r:?}");
    assert_eq!(std::fs::read(b.at(goes, "Movies/two.mkv")).unwrap(), b"two two two");
}

#[test]
fn two_suggestions_never_erase_each_others_copy() {
    let b = Bench::new("each", &[("a", "vault"), ("b", "vault"), ("c", "vault")]);
    for id in ["a", "b", "c"] {
        b.put(id, "Movies/x.mkv", b"xxxx", T);
    }
    b.scan_all(ScanMode::Deep);
    on(&b);
    let x = |goes, stays| pair((goes, "Movies/x.mkv"), (stays, "Movies/x.mkv"));
    // Inside one suggestion: round in a circle, and one after the other.
    let s = erase(&b, vec![x("a", "b"), x("b", "c"), x("c", "a"), x("a", "c")]).unwrap();
    assert_eq!((s["files"].as_i64(), s["left_out"]["another file of this suggestion depends on it"].as_i64()), (Some(1), Some(3)));
    // Against an open one, both ways.
    assert!(erase(&b, vec![x("b", "a")]).unwrap_err().contains("another open suggestion"));
    assert!(erase(&b, vec![x("c", "a")]).unwrap_err().contains("going away itself"));
    let s2 = erase(&b, vec![x("c", "b")]).unwrap();
    // Against an approved one. The app's own idea about b, not decided, gives way.
    agree(&b, &s).unwrap();
    assert!(b.actions().iter().all(|a| !(a.target_location_id == "b" && a.kind == "delete")), "{:?}", states(&b));
    crate::plan::rebuild(&b.db).unwrap();
    assert!(erase(&b, vec![x("b", "c")]).unwrap_err().contains("approved change needs it"));
    agree(&b, &s2).unwrap();
    crate::plan::rebuild(&b.db).unwrap();
    for id in ["a", "c", "b"] {
        b.go(id);
    }
    assert_eq!(["a", "b", "c"].map(|id| b.at(id, "Movies/x.mkv").exists()), [false, true, false]);
}

/// Every rule, at the time of the suggestion.
#[test]
fn what_does_not_hold_is_left_out() {
    let b = two("rules");
    b.put("b", "Movies/other.mkv", b"one two one", T);
    b.put("b", "Movies/empty.txt", b"", T);
    b.put("a", "Movies/empty.txt", b"", T);
    b.put("b", "Movies/first.mkv", &std::fs::read(b.at("a", "Movies/one.mkv")).unwrap(), T);
    b.scan_all(ScanMode::Deep);
    let left = |files: Vec<Value>, why: &str| {
        let e = erase(&b, files).unwrap_err();
        assert!(e.contains(why), "{why}: {e}");
    };
    let one = || pair(("b", "Movies/one.mkv"), ("a", "Movies/one.mkv"));
    left(vec![pair(("b", "Movies/other.mkv"), ("a", "Movies/one.mkv"))], "not the same file");
    left(vec![pair(("b", "Movies/empty.txt"), ("a", "Movies/empty.txt"))], "not the same file");
    left(vec![pair(("a", "Movies/one.mkv"), ("a", "movies/ONE.mkv"))], "one and the same");
    left(vec![pair(("b", "Movies/first.mkv"), ("a", "Movies/one.mkv"))], "has another name");
    left(vec![pair(("b", "Movies/none.mkv"), ("a", "Movies/one.mkv"))], "No file fits");
    // Proposed by the app is not decided; refused is.
    let seen = || call(&b, "duplicates", json!({ "between": "vaults" })).unwrap()["all"]["files"].as_i64().unwrap();
    assert_eq!(seen(), 3);
    // Refused under Back up, chosen under Find.
    let (mine, theirs) = {
        let a = b.one("Movies/two.mkv");
        (a.target_location_id.clone(), a.source_location_id.clone())
    };
    db::set_actions_status(&b.c(), &[b.one("Movies/two.mkv").id], "rejected").unwrap();
    left(vec![pair((&mine, "Movies/two.mkv"), (&theirs, "Movies/two.mkv"))], "chose to keep it");
    assert_eq!(seen(), 2);
    crate::keep::set_pair(&b.c(), ("b", "Movies"), ("a", "Movies")).unwrap();
    left(vec![one()], "chose to keep it");
    crate::keep::set_pair(&b.c(), ("a", "Movies"), ("b", "Movies")).unwrap();
    // Two names that differ in capitals only.
    b.c().execute("INSERT INTO twins(location_id, rel_path, size, mtime) VALUES('a', 'Movies/ONE.mkv', 1, 1)", []).unwrap();
    left(vec![one()], "other capitals");
    b.c().execute("DELETE FROM twins", []).unwrap();
    // The owner said no; asked again, they may still agree.
    let s = erase(&b, vec![one()]).unwrap();
    let id = s["id"].as_i64().unwrap();
    suggest::decline(&b.c(), id).unwrap();
    left(vec![one()], "said no");
    assert_eq!(call(&b, "suggestions", json!({})).unwrap()[0]["answer"], "no");
    suggest::reopen(&b.c(), id).unwrap();
    agree(&b, &s).unwrap();
    left(vec![one()], "takes it away already");
    // The words the owner reads are one line of a fair length.
    let t = call(&b, "suggest", json!({ "kind": "erase", "title": format!("A\n\u{202e}B {}", "x".repeat(200)), "why": "w", "files": [pair(("b", "Movies/three.mkv"), ("a", "Movies/three.mkv"))] })).unwrap();
    let l = suggest::list(&b.c(), &b.locs(), 0).unwrap();
    assert!(l[0].id == t["id"].as_i64().unwrap() && l[0].title.starts_with("A B x") && l[0].title.chars().count() == 80);
}

/// An old list cannot be relied on, for the file that goes or the one that stays.
#[test]
fn a_drive_in_doubt_takes_no_suggestion_and_no_agreement() {
    let b = two("doubt");
    let one = || vec![pair(("b", "Movies/one.mkv"), ("a", "Movies/one.mkv"))];
    let s = erase(&b, one()).unwrap();
    let report = serde_json::to_string(&GoneReport::default()).unwrap();
    for id in ["a", "b"] {
        for (put, back) in [
            ("INSERT INTO gone_reports(location_id, report) VALUES(?1, ?2)", "DELETE FROM gone_reports"),
            ("INSERT INTO scans(location_id, started_at, status, error) VALUES(?1, '2026-01-01', 'incomplete', ?2)", "DELETE FROM scans WHERE status = 'incomplete'"),
        ] {
            b.c().execute(put, params![id, report]).unwrap();
            assert!(erase(&b, one()).unwrap_err().contains("cannot be relied on"), "{id} {put}");
            assert!(agree(&b, &s).unwrap_err().to_string().contains("cannot be relied on"), "{id} {put}");
            assert_eq!(suggest::list(&b.c(), &b.locs(), 0).unwrap().len(), 1, "it stays open");
            b.c().execute(back, []).unwrap();
        }
    }
    b.c().execute("DELETE FROM scans WHERE location_id = 'a'", []).unwrap();
    assert!(erase(&b, one()).unwrap_err().contains("never scanned"));
}

/// Checked again when the owner agrees, file by file.
#[test]
fn what_changed_meanwhile_is_left_out_of_the_agreement() {
    let b = two("meanwhile");
    let s = erase(&b, ["one", "two", "three"].map(|n| pair(("b", &format!("Movies/{n}.mkv")), ("a", &format!("Movies/{n}.mkv")))).to_vec()).unwrap();
    assert_eq!(s["files"], 3);
    b.put("b", "Movies/one.mkv", b"changed", T + 100);
    std::fs::remove_file(b.at("a", "Movies/two.mkv")).unwrap();
    b.scan_all(ScanMode::Deep);
    let t = agree(&b, &s).unwrap();
    assert_eq!((t.files, t.left()), (1, 2), "{t:?}");
    assert_eq!(b.actions().iter().filter(|a| a.status == "approved").map(|a| a.target_rel.as_str()).collect::<Vec<_>>(), ["Movies/three.mkv"]);
    // Nothing left: nothing is approved, and it says so.
    let c = Bench::new("none-left", &[("a", "vault"), ("b", "vault")]);
    for id in ["a", "b"] {
        c.put(id, "x.bin", b"xx", T);
        c.put(id, "y.bin", b"yy", T);
    }
    c.scan_all(ScanMode::Deep);
    on(&c);
    let s = erase(&c, vec![pair(("b", "x.bin"), ("a", "x.bin"))]).unwrap();
    c.put("a", "x.bin", b"zz", T + 9);
    c.scan_all(ScanMode::Deep);
    assert!(agree(&c, &s).unwrap_err().to_string().contains("Nothing was approved: 1: the copy that stays changed since"));
    assert!(c.actions().iter().all(|a| a.status != "approved"));
}

#[test]
fn files_not_read_in_full_are_said_to_be_only_likely() {
    let b = Bench::new("likely", &[("a", "vault"), ("b", "vault")]);
    for id in ["a", "b"] {
        b.put(id, "Movies/x.mkv", b"same here", T);
    }
    b.scan_all(ScanMode::Quick);
    b.c().execute("UPDATE files SET hash = NULL", []).unwrap();
    on(&b);
    let s = erase(&b, vec![pair(("b", "Movies/x.mkv"), ("a", "Movies/x.mkv"))]).unwrap();
    assert_eq!(suggest::list(&b.c(), &b.locs(), 0).unwrap()[0].likely, 1);
    agree(&b, &s).unwrap();
    let a = b.one("Movies/x.mkv");
    assert!(a.status == "approved" && a.proof == "likely" && a.reason.contains("both are read in full"), "{a:?}");
    // Different after all: the full read before the erase finds out.
    b.c().execute("UPDATE files SET fingerprint = NULL", []).unwrap();
    std::fs::write(b.at("a", "Movies/x.mkv"), b"same hers").unwrap();
    std::fs::File::options().write(true).open(b.at("a", "Movies/x.mkv")).unwrap().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(T as u64)).unwrap();
    b.go("b");
    assert!(b.at("b", "Movies/x.mkv").exists());
}

#[test]
fn copies_and_moves_go_to_free_places_with_room() {
    let b = Bench::new("moves", &[("a", "vault"), ("b", "vault"), ("d", "device")]);
    b.put("a", "Trip/one.jpg", b"one", T);
    b.put("a", "Trip/deep/two.jpg", b"two", T);
    b.put("b", "Pictures/Trip/one.jpg", b"mine", T);
    b.put("d", "Pictures/new.jpg", b"new", T);
    b.scan_all(ScanMode::Deep);
    on(&b);
    let go = |kind: &str, from: (&str, &str), to: (&str, &str)| call(&b, "suggest", json!({ "kind": kind, "title": "Trip", "why": "together", "files": [{ "drive": from.0, "path": from.1 }], "to_drive": to.0, "to_folder": to.1 }));
    for (kind, from, to, why) in [
        ("move", ("d", "Pictures/new.jpg"), ("a", "Pictures"), "keeps its files"),
        ("copy", ("a", "Trip"), ("d", "Pictures"), "neither"),
        ("copy", ("a", "Trip"), ("b", ".vault-backup-trash/x"), "not a folder"),
        ("copy", ("a", "Trip"), ("b", "a:b"), "not a folder"),
        ("copy", ("a", "Trip"), ("b", "$RECYCLE.BIN/x"), "not a folder"),
        ("copy", ("a", "Trip"), ("b", "System Volume Information"), "not a folder"),
        ("copy", ("a", "Trip"), ("b", "x/../y"), "not a folder"),
        ("copy", ("a", "Trip"), ("b", ""), "missing"),
        ("copy", ("a", ""), ("b", "x"), "needs path"),
        ("move", ("a", "Trip"), ("a", "Trip/deep"), "into itself"),
        ("copy", ("a", "Trip/one.jpg"), ("b", "Pictures/Trip"), "there already"),
    ] {
        let e = go(kind, from, to).unwrap_err();
        assert!(e.contains(why), "{kind} {from:?} {to:?}: {e}");
    }
    b.c().execute("UPDATE locations SET free_bytes = 2 WHERE id = 'b'", []).unwrap();
    let locs: Vec<Location> = b.locs().into_iter().map(|l| if l.id == "b" { Location { free_bytes: Some(2), ..l } } else { l }).collect();
    let items = suggest::copy_items(&b.c(), &[("a".into(), "Trip".into())], "b", "New").unwrap();
    assert!(suggest::make(&b.c(), &locs, Kind::Copy, "t", "w", items).unwrap_err().to_string().contains("does not have the room"));

    let s = go("move", ("a", "Trip"), ("b", "Pictures")).unwrap();
    assert_eq!((s["files"].as_i64(), s["left_out"]["a file with this name is there already"].as_i64()), (Some(1), Some(1)));
    assert!(go("copy", ("a", "Trip/deep/two.jpg"), ("b", "Pictures/Trip/deep")).unwrap_err().contains("another open suggestion"));
    assert_eq!(suggest::list(&b.c(), &b.locs(), 0).unwrap()[0].folder, "Pictures/Trip/deep");
    let before = states(&b);
    assert!(!before.iter().any(|a| a.0 == "move"));
    agree(&b, &s).unwrap();
    b.go("b");
    assert_eq!(std::fs::read(b.at("b", "Pictures/Trip/deep/two.jpg")).unwrap(), b"two");
    assert!(!b.at("a", "Trip/deep/two.jpg").exists() && b.at("a", "Trip/one.jpg").exists());
    assert_eq!(std::fs::read(b.at("b", "Pictures/Trip/one.jpg")).unwrap(), b"mine");
}

#[test]
fn a_drive_that_leaves_takes_its_suggestions_along() {
    let b = two("leaves");
    erase(&b, vec![pair(("b", "Movies/one.mkv"), ("a", "Movies/one.mkv"))]).unwrap();
    db::delete_location(&b.c(), "a").unwrap();
    assert!(suggest::list(&b.c(), &b.locs(), 10).unwrap().is_empty());
    assert_eq!(db::count(&b.c(), "SELECT COUNT(*) FROM suggestion_files").unwrap(), 0);
}

/// The same size and a different beginning or end, never read in full: known
/// to be different. (Found in review: it was taken for a duplicate.)
#[test]
fn files_known_to_differ_by_their_ends_are_never_suggested_or_agreed_to() {
    let b = Bench::new("ends", &[("a", "vault"), ("b", "vault")]);
    b.put("a", "Movies/VTS_01_1.vob", &[1; 5000], T);
    b.put("b", "Movies/VTS_01_1.vob", &[2; 5000], T);
    b.scan_all(ScanMode::Quick);
    b.c().execute("UPDATE files SET hash = NULL, fingerprint = 'ends of ' || location_id", []).unwrap();
    on(&b);
    let it = || vec![pair(("a", "Movies/VTS_01_1.vob"), ("b", "Movies/VTS_01_1.vob"))];
    assert!(erase(&b, it()).unwrap_err().contains("not the same file"));
    // Not known when it was suggested, known when the owner agrees.
    b.c().execute("UPDATE files SET fingerprint = NULL", []).unwrap();
    let s = erase(&b, it()).unwrap();
    assert_eq!(suggest::list(&b.c(), &b.locs(), 0).unwrap()[0].likely, 1);
    b.c().execute("UPDATE files SET fingerprint = 'ends of ' || location_id", []).unwrap();
    assert!(agree(&b, &s).unwrap_err().to_string().contains("not the same file"));
    assert!(b.actions().iter().all(|a| a.status != "approved"));
}

/// Something else is about to take the place of the copy that stays.
#[test]
fn a_copy_about_to_be_replaced_is_not_one_that_stays() {
    for (kind, proof, status) in [("copy", "in_way", "approved"), ("move", "in_way", "pending"), ("replace", "", "pending"), ("conflict", "", "scheduled"), ("replace", "", "approved")] {
        let b = two("replaced");
        let it = || vec![pair(("a", "Movies/one.mkv"), ("b", "Movies/one.mkv"))];
        let s = erase(&b, it()).unwrap();
        b.c()
            .execute(
                "INSERT INTO actions(kind, target_location_id, target_rel, source_location_id, source_rel, size, reason, status, proof, created_at, updated_at)
                 VALUES(?1, 'b', 'Movies/one.mkv', 'a', 'Movies/two.mkv', 1, '', ?3, ?2, '2026-01-01', '2026-01-01')",
                params![kind, proof, status],
            )
            .unwrap();
        assert!(agree(&b, &s).unwrap_err().to_string().contains("copy that stays"), "{kind} {proof} {status}");
        take_all_back(&b);
        assert!(erase(&b, it()).unwrap_err().contains("copy that stays"), "{kind} {proof} {status}");
    }
}

fn take_all_back(b: &Bench) {
    for s in suggest::list(&b.c(), &b.locs(), 0).unwrap().iter().filter(|s| s.status == "open") {
        call(b, "take_back", json!({ "id": s.id })).unwrap();
    }
}

/// A folder hidden later: what was suggested before does not tell of it, and
/// nothing can be sent there to find out what is in it.
#[test]
fn a_folder_hidden_later_does_not_show_through_suggestions() {
    let b = two("later");
    b.put("a", "Papers/plan.pdf", b"plan", T);
    b.scan_all(ScanMode::Deep);
    erase(&b, vec![pair(("a", "Movies/one.mkv"), ("b", "Movies/one.mkv"))]).unwrap();
    let copy = |to: &str| call(&b, "suggest", json!({ "kind": "copy", "title": "Papers", "why": "w", "files": [{ "drive": "a", "path": "Papers" }], "to_drive": "b", "to_folder": to }));
    copy("New").unwrap();
    let n = || call(&b, "suggestions", json!({})).unwrap().as_array().unwrap().len();
    assert_eq!(n(), 2);
    for (list, left) in [(vec![("a", "Movies")], 1), (vec![("b", "movies")], 1), (vec![("b", "New/Papers")], 1), (vec![("a", "")], 0)] {
        hide(&b, &list);
        assert_eq!(n(), left, "{list:?}");
    }
    take_all_back(&b);
    hide(&b, &[("b", "Movies/Secret"), ("b", "Safe/Papers")]);
    for to in ["Movies/Secret", "movies/secret/deeper", "Safe"] {
        assert!(copy(to).unwrap_err().contains("not a folder"), "{to}");
    }
    assert!(copy("Movies").is_ok());
}

/// The owner can always come back to a no, however long ago it was.
#[test]
fn every_no_stays_in_reach() {
    let b = two("nos");
    let x = |goes, stays, n: &str| vec![pair((goes, &format!("Movies/{n}.mkv")), (stays, &format!("Movies/{n}.mkv")))];
    let s = erase(&b, x("a", "b", "one")).unwrap();
    suggest::decline(&b.c(), s["id"].as_i64().unwrap()).unwrap();
    agree(&b, &erase(&b, x("a", "b", "two")).unwrap()).unwrap();
    let l = suggest::list(&b.c(), &b.locs(), 0).unwrap();
    assert_eq!(l.iter().map(|s| s.status.as_str()).collect::<Vec<_>>(), ["declined"], "agreed ones are cut, refused ones never");
    assert!(erase(&b, x("a", "b", "one")).unwrap_err().contains("said no"));
    // Keeping the other one instead is another question.
    assert!(erase(&b, x("b", "a", "one")).is_ok());
}

/// By hand: answers the program itself, started with `--claude <pipe>`, from
/// invented drives. `VB_PIPE` names the pipe, `VB_DIR` a folder where the file
/// "agree" is the owner's click and "stop" the end.
#[test]
#[ignore]
fn serves_a_real_helper() {
    let (Ok(name), Ok(dir)) = (std::env::var("VB_PIPE"), std::env::var("VB_DIR")) else { return };
    let dir = std::path::PathBuf::from(dir);
    let b = std::sync::Arc::new(two("by-hand"));
    let db = b.db.clone();
    std::thread::spawn(move || {
        let mut s = pipe::Server::new(&name).unwrap();
        loop {
            s.one(&mut |l| Some(serve(&db, l, &|| {}))).unwrap();
        }
    });
    let until = Instant::now() + Duration::from_secs(50);
    let mut agreed = false;
    while Instant::now() < until && !dir.join("stop").exists() {
        if !agreed && dir.join("agree").exists() {
            let id = suggest::list(&b.c(), &b.locs(), 0).unwrap()[0].id;
            let t = suggest::agree(&b.c(), &b.locs(), id).unwrap();
            crate::plan::rebuild(&b.db).unwrap();
            b.go("a");
            b.go("b");
            let trash = [b.trashed("a"), b.trashed("b")];
            let session = db::list_sessions(&b.c(), 1).unwrap()[0].id;
            let u = crate::undo::undo_session(&b.db, &b.locs(), session).unwrap();
            std::fs::write(dir.join("done"), format!("agreed {} | in the trash {trash:?} | undone {} failed {}", t.files, u.undone, u.failed)).unwrap();
            agreed = true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// By hand: how long the requests take on a catalog of 400,000 files.
#[test]
#[ignore]
fn a_large_catalog_answers_in_time() {
    let b = Bench::new("large", &[("a", "vault"), ("b", "vault"), ("d", "device")]);
    b.put("a", "x.bin", b"x", T);
    b.scan_all(ScanMode::Quick);
    b.c()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200000)
             INSERT INTO files(location_id, rel_path, size, mtime, hash, last_seen)
             SELECT l.id, 'Movies/Folder ' || (i % 3000) || '/deeper/a file with a fair name ' || i || '.mkv', 1000 + i, 1600000000, 'h' || i, '2026-01-01' FROM n, locations l WHERE l.id IN ('a', 'b');
             ANALYZE;",
        )
        .unwrap();
    on(&b);
    for hidden in [false, true] {
        if hidden {
            hide(&b, &[("a", "Movies/Folder 7"), ("b", "Documents/Private"), ("d", "Pictures")]);
        }
        for (what, with) in [
            ("drives", json!({})),
            ("find", json!({ "words": "folder 12" })),
            ("folder", json!({ "drive": "a" })),
            ("duplicates", json!({ "between": "vaults" })),
            ("suggest", json!({ "kind": "erase", "title": "t", "why": "w", "between": "vaults", "words": if hidden { "folder 11" } else { "folder 2" } })),
        ] {
            let t = Instant::now();
            let r = call(&b, what, with);
            eprintln!("hidden {hidden} {what}: {:?} {}", t.elapsed(), format!("{r:?}").chars().take(90).collect::<String>());
        }
    }
    let t = Instant::now();
    let id = suggest::list(&b.c(), &b.locs(), 0).unwrap()[0].id;
    eprintln!("agree: {:?} {:?}", suggest::agree(&b.c(), &b.locs(), id).map(|t| t.files), t.elapsed());
}

#[test]
fn this_computer_is_hidden_until_a_folder_is_allowed() {
    use crate::computer;
    let b = Bench::new("claude-pc", &[("pc", "computer"), ("v", "vault")]);
    on(&b);
    b.put("pc", "Downloads/film.mkv", b"film", T);
    b.put("pc", "Pictures/private.jpg", b"private", T);
    b.put("v", "Movies/other.mkv", b"other", T);
    for f in ["Downloads", "Pictures"] {
        computer::add_folder(&b.c(), &b.locs(), &b.at("pc", f).to_string_lossy()).unwrap();
    }
    b.scan_all(ScanMode::Quick);
    let find = |w: &str| call(&b, "find", json!({ "words": w })).unwrap()["all"]["files"].as_i64().unwrap();
    let copy = |rel: &str| call(&b, "suggest", json!({ "kind": "copy", "title": "t", "why": "w", "files": [{ "drive": "PC", "path": rel }], "to_drive": "V", "to_folder": "Movies" }));
    assert_eq!((find("film"), find("private"), find("other")), (0, 0, 1));
    assert!(call(&b, "folder", json!({ "drive": "PC", "folder": "Downloads" })).is_err() && copy("Downloads/film.mkv").is_err());
    assert!(!call(&b, "drives", json!({})).unwrap().to_string().contains("\"PC\""));
    computer::let_claude(&b.c(), "pc", "Downloads", true).unwrap();
    assert_eq!((find("film"), find("private")), (1, 0));
    assert!(!call(&b, "folder", json!({ "drive": "PC", "folder": "" })).unwrap().to_string().contains("Pictures"));
    copy("Downloads/film.mkv").unwrap();
    assert!(copy("Pictures/private.jpg").is_err());
    computer::let_claude(&b.c(), "pc", "Downloads", false).unwrap();
    assert_eq!(find("film"), 0);
    assert_eq!(call(&b, "suggestions", json!({})).unwrap().as_array().unwrap().len(), 0, "nor what was suggested from it");
}

/// OneDrive and the Documents in it are two rows on the page.
#[test]
fn a_folder_inside_an_allowed_one_has_its_own_say() {
    use crate::computer;
    let b = Bench::new("claude-nest", &[("pc", "computer"), ("v", "vault")]);
    on(&b);
    b.put("pc", "OneDrive/Documents/private.txt", b"private", T);
    b.put("pc", "OneDrive/private too.txt", b"private too", T);
    for f in ["OneDrive/Documents", "OneDrive"] {
        computer::add_folder(&b.c(), &b.locs(), &b.at("pc", f).to_string_lossy()).unwrap();
    }
    b.scan_all(ScanMode::Quick);
    let find = || call(&b, "find", json!({ "words": "private" })).map(|v| v["all"]["files"].as_i64().unwrap()).unwrap_or(0);
    computer::let_claude(&b.c(), "pc", "OneDrive", true).unwrap();
    assert_eq!(find(), 1, "Documents was not allowed");
    computer::let_claude(&b.c(), "pc", "OneDrive/Documents", true).unwrap();
    assert_eq!(find(), 2);
    computer::let_claude(&b.c(), "pc", "OneDrive/Documents", false).unwrap();
    assert_eq!(find(), 1, "hidden again");
}

// -------------------------------------------------------- names and cards

#[test]
fn new_names_wait_for_the_owner_and_stay_on_their_drive() {
    let b = two("names");
    hide(&b, &[("a", "Secret")]);
    let ask = |path: &str, new: &str| call(&b, "suggest_names", json!({ "title": "Films", "why": "Their full names", "files": [{ "drive": "A", "path": path, "new_path": new }] }));
    assert!(ask("Movies/one.mkv", "Movies/Films/One (2001)/One (2001).avi").unwrap_err().contains("type"));
    assert!(ask("Movies/one.mkv", "../one.mkv").is_err());
    assert!(ask("Movies/one.mkv", "Secret/one.mkv").is_err());
    assert!(ask("Movies/none.mkv", "Movies/x.mkv").is_err());
    let s = ask("Movies/one.mkv", "Movies/Films/One (2001)/One (2001).mkv").unwrap();
    assert_eq!(s["files"], 1);
    assert!(b.actions().iter().all(|a| a.kind != "move"), "nothing before the yes");
    let list = suggest::list(&b.c(), &b.locs(), 5).unwrap();
    assert_eq!((list[0].maker.as_str(), list[0].kind.as_str()), ("claude", "move"));
    suggest::agree(&b.c(), &b.locs(), list[0].id).unwrap();
    b.go("a");
    assert!(b.at("a", "Movies/Films/One (2001)/One (2001).mkv").exists());
    assert_eq!(crate::names::Was::load(&b.c()).unwrap().of("a", "Movies/Films/One (2001)/One (2001).mkv"), ["Movies/one.mkv"]);
}

#[test]
fn a_card_routes_nothing_before_the_yes_and_no_is_remembered() {
    use crate::routines;
    let b = Bench::new("card", &[("a", "vault"), ("b", "vault"), ("d", "device")]);
    b.put("d", "Pictures/Screenshot_20260514-183205.png", b"screen", T);
    b.put("d", "Secret/x.png", b"x", T);
    b.scan_all(ScanMode::Quick);
    on(&b);
    let card = |to: &str| call(&b, "suggest_card", json!({ "title": "Screenshots", "why": "There is more room", "to": to, "subfolders": ["screenshots"] }));
    let s = card("B").unwrap();
    assert!(s["does"].as_str().unwrap().starts_with("Keep Screenshots on any device on B"), "{s}");
    assert!(card("B").unwrap_err().contains("already"));
    assert!(card("D").is_err() && card("nowhere").is_err());
    plan::rebuild(&b.db).unwrap();
    let mine = || routines::list(&b.c(), &b.locs()).unwrap().into_iter().find(|r| r.maker == "claude").unwrap();
    assert_eq!((mine().status.as_str(), mine().enabled), ("suggested", false));
    let to = || b.one("Pictures/Screenshot_20260514-183205.png").target_location_id;
    // Undecided: as if it were not there.
    let before = to();
    routines::dismiss_suggestion(&b.c(), &mine().id).unwrap();
    assert_eq!((mine().status.as_str(), mine().action.kind.as_str()), ("dismissed", "keep"), "its files are not left out");
    assert!(card("B").unwrap_err().contains("said no"));
    let other = if before == "a" { "B" } else { "A" };
    if other == "A" {
        card("A").unwrap();
        let id = routines::list_raw(&b.c()).unwrap().into_iter().find(|r| r.status == "suggested" && r.id.starts_with(routines::CLAUDES)).unwrap().id;
        routines::accept(&b.c(), &id).unwrap();
    } else {
        routines::set_status(&b.c(), &mine().id, "suggested").unwrap();
        routines::accept(&b.c(), &mine().id).unwrap();
    }
    plan::rebuild(&b.db).unwrap();
    assert_ne!(to(), before);
    // A hidden folder is not told of in the plan either.
    hide(&b, &[("d", "Secret")]);
    let plan = call(&b, "plan", json!({})).unwrap().to_string();
    assert!(plan.contains("Pictures") && !plan.contains("Secret"), "{plan}");
}
