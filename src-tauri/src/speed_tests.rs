//! How long the folder pages take on a large catalog. Run by hand:
//! `cargo test --lib speed_ -- --ignored --nocapture`.
use crate::models::*;
use crate::offline_tests::{Bench, T};
use crate::{folders, library, undo};
use std::time::Instant;

#[test]
#[ignore = "measures; run by hand"]
fn speed_of_the_folder_pages_on_a_large_catalog() {
    let b = Bench::new("speed", &[("p", "device"), ("a", "vault"), ("b", "vault")]);
    let c = b.c();
    let tx = c.unchecked_transaction().unwrap();
    {
        let mut st = tx.prepare("INSERT INTO files(location_id, rel_path, size, mtime, hash, last_seen) VALUES(?1, ?2, ?3, ?4, ?5, 's')").unwrap();
        for i in 0..100_000i64 {
            let rel = format!("{}/{}/Folder {}/file {i}.jpg", ["Pictures", "Videos", "Music", "Documents"][(i % 4) as usize], 2000 + i % 25, i % 700);
            let hash = format!("{:032x}", if i % 50 == 0 { i + 1 } else { i });
            for (n, l) in ["p", "a", "b"].iter().enumerate() {
                if n == 0 && i % 3 == 0 || n == 2 && i % 5 == 0 {
                    continue;
                }
                st.execute(rusqlite::params![l, rel, 1000 + i, T + i, if i % 7 == 0 { None } else { Some(&hash) }]).unwrap();
            }
        }
    }
    // A device that comes back with 30,000 changes.
    tx.execute_batch("INSERT INTO news(location_id, rel_path, what, from_rel, size, mtime, hash, at)
        SELECT 'p', rel_path, CASE id % 4 WHEN 0 THEN 'gone' WHEN 1 THEN 'new' WHEN 2 THEN 'changed' ELSE 'moved' END, 'Old/' || rel_path, size, mtime, hash, last_seen FROM files WHERE location_id = 'p' LIMIT 30000").unwrap();
    tx.commit().unwrap();
    let locs = b.locs();
    let time = |what: &str, f: &mut dyn FnMut()| {
        let t = Instant::now();
        f();
        println!("{what}: {} ms", t.elapsed().as_millis());
    };
    time("tree", &mut || { folders::tree(&c, &locs, "").unwrap(); });
    time("tree, one folder", &mut || { folders::tree(&c, &locs, "Pictures/2004").unwrap(); });
    time("twice", &mut || { folders::twice(&c).unwrap(); });
    time("news", &mut || { folders::news_rows(&c, &locs).unwrap(); });
    time("duplicates", &mut || { library::dedup_pairs(&c, &DedupOptions { scope: "vaults".into(), ..Default::default() }, &locs, 500).unwrap(); });
    time("trash", &mut || { undo::last_in_trash(&c, &locs, "a", None).unwrap(); });
}
