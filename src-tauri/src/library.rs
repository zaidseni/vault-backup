//! The Library: one tree over everything the catalog knows, merged across
//! every drive; metrics per folder; the space report per vault; and
//! duplicates grouped as folder pairs with the keep rule (design v4 §6, §7).

use crate::keep::{self, compare, parent, Copy, Keep, Proof};
use crate::keep_on::{keep_on, Group, To};
use crate::models::*;
use crate::search::{natural, order_key, Folded, Nearest, Words};
use crate::{db, layout, roles};
use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};

pub const FAMILIES: [&str; 6] = ["photos", "video", "audio", "documents", "archives", "other"];

/// Extension family of a file name, for the metrics header.
pub fn family(name: &str) -> &'static str {
    let Some(i) = name.rfind('.') else { return "other" };
    match name[i + 1..].to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "heic" | "heif" | "webp" | "bmp" | "tif" | "tiff" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "orf" | "rw2" | "svg" | "psd" | "ai" => "photos",
        "mp4" | "mov" | "mkv" | "avi" | "wmv" | "m4v" | "mts" | "m2ts" | "3gp" | "webm" | "mpg" | "mpeg" | "ts" | "vob" | "flv" => "video",
        "mp3" | "flac" | "m4a" | "wav" | "aac" | "ogg" | "wma" | "opus" | "aiff" | "aif" | "alac" | "ape" => "audio",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "rtf" | "odt" | "ods" | "odp" | "csv" | "epub" | "pages" | "numbers" | "key" | "one" | "xps" | "html" | "htm" | "eml" | "msg" => "documents",
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "iso" | "dmg" | "cab" | "img" | "bak" => "archives",
        _ => "other",
    }
}

/// The file type of a name: what follows its last dot, lower case.
fn ext(rel: &str) -> String {
    leaf(rel).rsplit_once('.').filter(|(name, _)| !name.is_empty()).map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}

fn norm(rel: &str) -> String {
    rel.replace('\\', "/")
}

fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// Standard folder name for a path's first segment, or "Other".
pub fn top_folder(rel: &str) -> String {
    let first = rel.split('/').next().unwrap_or("");
    layout::STANDARD_FOLDERS
        .iter()
        .find(|f| f.eq_ignore_ascii_case(first))
        .map(|f| f.to_string())
        .unwrap_or_else(|| "Other".to_string())
}

fn leaf(rel: &str) -> &str {
    rel.rfind('/').map(|i| &rel[i + 1..]).unwrap_or(rel)
}

// ------------------------------------------------------------------ browse

struct Raw {
    rel: String,
    location_id: String,
    kind: String,
    size: i64,
    mtime: i64,
    hash: Option<String>,
}

/// Everything known about one path (merged over the drives that hold it).
#[derive(Default)]
struct PathAgg {
    display: String,
    size: i64,
    mtime: i64,
    on_vault: bool,
    vault_hashed: bool,
    on_cloud: bool,
    hashes: Vec<String>,
    holders: Vec<(String, i64)>,
}

fn load_rows(conn: &Connection, path: &str) -> Result<Vec<Raw>> {
    let mut sql = String::from(
        "SELECT f.rel_path, f.location_id, l.kind, f.size, f.mtime, f.hash FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind IN ('vault','staging','device','cloud')",
    );
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if !path.is_empty() {
        sql.push_str(" AND f.rel_path LIKE ? ESCAPE '\\'");
        args.push(Box::new(format!("{}/%", like_escape(path))));
    }
    let mut st = conn.prepare(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(args.iter().map(|a| a.as_ref())), |r| {
        Ok(Raw { rel: r.get(0)?, location_id: r.get(1)?, kind: r.get(2)?, size: r.get(3)?, mtime: r.get(4)?, hash: r.get(5)? })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Merge raw rows into one record per distinct path (case-insensitive).
fn aggregate(rows: Vec<Raw>) -> HashMap<String, PathAgg> {
    let mut cloud_hashes: HashSet<String> = HashSet::new();
    let mut cloud_keys: HashSet<String> = HashSet::new();
    for r in &rows {
        if r.kind == roles::CLOUD {
            cloud_keys.insert(format!("{}|{}", norm(&r.rel).to_lowercase(), r.size));
            if let Some(h) = &r.hash {
                cloud_hashes.insert(h.clone());
            }
        }
    }
    let mut by_path: HashMap<String, PathAgg> = HashMap::new();
    for r in rows {
        let rel = norm(&r.rel);
        let key = rel.to_lowercase();
        let e = by_path.entry(key.clone()).or_default();
        if e.display.is_empty() {
            e.display = rel;
        }
        e.size = e.size.max(r.size);
        e.mtime = e.mtime.max(r.mtime);
        match r.kind.as_str() {
            "vault" => {
                e.on_vault = true;
                if r.hash.is_some() {
                    e.vault_hashed = true;
                }
            }
            "cloud" => e.on_cloud = true,
            _ => {}
        }
        if let Some(h) = &r.hash {
            if !e.hashes.contains(h) {
                e.hashes.push(h.clone());
            }
        }
        if let Some(hd) = e.holders.iter_mut().find(|(l, _)| *l == r.location_id) {
            hd.1 = hd.1.max(r.size);
        } else {
            e.holders.push((r.location_id, r.size));
        }
    }
    // A vault file is "also in the cloud" when the cloud folder has the same
    // path and size, or the same checksum under another name.
    for (key, e) in by_path.iter_mut() {
        if e.on_vault && !e.on_cloud {
            let k = format!("{key}|{}", e.size);
            if cloud_keys.contains(&k) || e.hashes.iter().any(|h| cloud_hashes.contains(h)) {
                e.on_cloud = true;
            }
        }
    }
    by_path
}

fn add_path(node: &mut LibNode, p: &PathAgg) {
    node.files += 1;
    node.bytes += p.size;
    node.mtime = node.mtime.max(p.mtime);
    if p.on_vault {
        node.on_vault += 1;
        if p.on_cloud {
            node.in_cloud += 1;
        }
        if p.vault_hashed {
            node.hashed += 1;
        }
    } else {
        node.only_source += 1;
    }
    for (loc, size) in &p.holders {
        if let Some(h) = node.holders.iter_mut().find(|h| h.location_id == *loc) {
            h.files += 1;
            h.bytes += size;
        } else {
            node.holders.push(Holder { location_id: loc.clone(), files: 1, bytes: *size });
        }
    }
}

/// Extra copies of each file row: inside one of its drives, or on another
/// vault. Device and staging copies of a vault file are its source, not a
/// duplicate, and are left out.
fn attach_extra_copies(conn: &Connection, nodes: &mut [LibNode], by_path: &HashMap<String, PathAgg>) -> Result<()> {
    let mut hashes: Vec<String> = Vec::new();
    for n in nodes.iter().filter(|n| !n.is_dir) {
        if let Some(p) = by_path.get(&n.path.to_lowercase()) {
            hashes.extend(p.hashes.iter().cloned());
        }
    }
    hashes.sort();
    hashes.dedup();
    if hashes.is_empty() {
        return Ok(());
    }
    // hash -> (location_id, kind, lower rel)
    let mut copies: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
    for chunk in hashes.chunks(400) {
        let marks = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT f.hash, f.location_id, l.kind, f.rel_path FROM files f JOIN locations l ON l.id = f.location_id
             WHERE l.kind IN ('vault','staging','device','cloud') AND f.hash IN ({marks})"
        );
        let mut st = conn.prepare(&sql)?;
        let rows = st.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
        })?;
        for row in rows {
            let (h, loc, kind, rel) = row?;
            copies.entry(h).or_default().push((loc, kind, norm(&rel).to_lowercase()));
        }
    }
    for n in nodes.iter_mut().filter(|n| !n.is_dir) {
        let key = n.path.to_lowercase();
        let Some(p) = by_path.get(&key) else { continue };
        let own: HashSet<&str> = p.holders.iter().map(|(l, _)| l.as_str()).collect();
        let mut extra = 0;
        let mut same_path_vaults = 0;
        for h in &p.hashes {
            for (loc, kind, rel) in copies.get(h).map(|v| v.as_slice()).unwrap_or(&[]) {
                if *rel == key && own.contains(loc.as_str()) {
                    // One of this row's own copies: the same path on a second
                    // vault is an extra copy, a device or staging copy is not.
                    if kind == roles::VAULT {
                        same_path_vaults += 1;
                    }
                    continue;
                }
                if own.contains(loc.as_str()) || (kind == roles::VAULT && p.on_vault) {
                    extra += 1;
                }
            }
        }
        n.extra_copies = extra + i64::from(same_path_vaults).saturating_sub(1).max(0);
    }
    Ok(())
}

/// One folder of the merged tree: its totals, metrics and children.
pub fn folder_view(conn: &Connection, path: &str, limit: usize) -> Result<FolderView> {
    let path = norm(path).trim_matches('/').to_string();
    let rows = load_rows(conn, &path)?;
    let by_path = aggregate(rows);
    let skip = if path.is_empty() { 0 } else { path.len() + 1 };

    let mut summary = LibNode {
        name: if path.is_empty() { "Everything".into() } else { leaf(&path).to_string() },
        path: path.clone(),
        is_dir: true,
        ..Default::default()
    };
    let mut families: HashMap<&str, FamilyStat> = HashMap::new();
    let mut children: HashMap<String, LibNode> = HashMap::new();
    for (key, p) in &by_path {
        if key.len() <= skip {
            continue; // the folder's own record under another case, or a file named like the folder
        }
        if skip > 0 && key.as_bytes()[skip - 1] != b'/' {
            continue;
        }
        let rest = &p.display[skip..];
        let rest_key = &key[skip..];
        let (name, is_dir) = match rest.find('/') {
            Some(i) => (&rest[..i], true),
            None => (rest, false),
        };
        let child_key = match rest_key.find('/') {
            Some(i) => format!("d:{}", &rest_key[..i]),
            None => format!("f:{rest_key}"),
        };
        add_path(&mut summary, p);
        let fam = family(leaf(&p.display));
        let fs = families.entry(fam).or_insert_with(|| FamilyStat { family: fam.into(), ..Default::default() });
        fs.files += 1;
        fs.bytes += p.size;
        let node = children.entry(child_key).or_insert_with(|| LibNode {
            name: name.to_string(),
            path: if path.is_empty() { name.to_string() } else { format!("{path}/{name}") },
            is_dir,
            family: if is_dir { String::new() } else { fam.to_string() },
            ..Default::default()
        });
        add_path(node, p);
    }
    let mut children: Vec<LibNode> = children.into_values().collect();
    children.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    let truncated = children.len() > limit;
    children.truncate(limit);
    attach_extra_copies(conn, &mut children, &by_path)?;
    for n in children.iter_mut().chain(std::iter::once(&mut summary)) {
        n.holders.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    }
    let mut fam_list: Vec<FamilyStat> = families.into_values().collect();
    fam_list.sort_by_key(|f| FAMILIES.iter().position(|x| *x == f.family).unwrap_or(99));
    Ok(FolderView { path, summary, families: fam_list, children, truncated })
}

/// Which files a search reads: the conditions the record itself can check.
fn search_sql(filter: &SearchFilter) -> (String, Vec<Box<dyn rusqlite::ToSql>>) {
    let mut sql = format!(
        "SELECT f.rel_path, f.location_id, l.kind, f.size, f.mtime, f.hash FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind IN ('vault','staging','device','cloud'{})",
        if filter.skip_computer { "" } else { ",'computer'" }
    );
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(folder) = filter.folder.as_deref().filter(|f| !f.is_empty()) {
        sql.push_str(" AND f.rel_path LIKE ? ESCAPE '\\'");
        args.push(Box::new(format!("{}/%", like_escape(folder))));
    }
    if !filter.location_ids.is_empty() {
        sql.push_str(" AND f.location_id IN (");
        sql.push_str(&vec!["?"; filter.location_ids.len()].join(","));
        sql.push(')');
        for id in &filter.location_ids {
            args.push(Box::new(id.clone()));
        }
    }
    if let Some(d) = filter.modified_days {
        sql.push_str(" AND f.mtime >= ?");
        args.push(Box::new(chrono::Utc::now().timestamp() - d * 86_400));
    }
    if let Some(d) = filter.older_days {
        sql.push_str(" AND f.mtime < ?");
        args.push(Box::new(chrono::Utc::now().timestamp() - d * 86_400));
    }
    if let Some(b) = filter.min_bytes {
        sql.push_str(" AND f.size >= ?");
        args.push(Box::new(b));
    }
    if let Some(b) = filter.max_bytes {
        sql.push_str(" AND f.size <= ?");
        args.push(Box::new(b));
    }
    (sql, args)
}

/// Every file the filter lets through, one after the other.
fn each_named(conn: &Connection, filter: &SearchFilter, mut with: impl FnMut(&str, &rusqlite::Row) -> rusqlite::Result<()>) -> Result<()> {
    let (sql, args) = search_sql(filter);
    let mut st = conn.prepare(&sql)?;
    let mut rows = st.query(rusqlite::params_from_iter(args.iter().map(|a| a.as_ref())))?;
    while let Some(r) = rows.next()? {
        let rel = r.get_ref(0)?.as_str()?;
        // The kind is read off the name, so it is checked here.
        if !filter.families.is_empty() && !filter.families.iter().any(|f| f == family(leaf(rel))) {
            continue;
        }
        if !filter.extensions.is_empty() && !filter.extensions.contains(&ext(rel)) {
            continue;
        }
        with(rel, r)?;
    }
    Ok(())
}

/// A path found, with what the order needs to know of it.
struct Hit {
    path: PathAgg,
    computer: bool,
    fit: u32,
    /// What the chosen column says, and the whole path for what is equal.
    text: String,
    number: i64,
    key: String,
}

/// Search by name or folder across every drive and this computer: the files
/// that fit best first (or in the order of a column), one row per path. A
/// file on the computer is a row of its own, also where a drive has the same
/// path: only a look at the computer says whether the two are the same.
pub fn search(conn: &Connection, query: &str, filter: &SearchFilter, sort: &SearchSort, limit: usize) -> Result<SearchResult> {
    let words = Words::read(query);
    let (mut rows, mut here): (Vec<Raw>, Vec<Raw>) = Default::default();
    let mut fits: HashMap<String, u32> = HashMap::new();
    let mut f = Folded::default();
    each_named(conn, filter, |rel, r| {
        f.set(rel);
        let Some(fit) = words.fit(&f) else { return Ok(()) };
        let row = Raw { rel: rel.to_string(), location_id: r.get(1)?, kind: r.get(2)?, size: r.get(3)?, mtime: r.get(4)?, hash: r.get(5)? };
        if !words.is_empty() {
            fits.insert(norm(rel).to_lowercase(), fit);
        }
        if row.kind == roles::COMPUTER { here.push(row) } else { rows.push(row) }
        Ok(())
    })?;

    let mut on_computer: HashMap<String, Vec<Raw>> = HashMap::new();
    for r in here {
        on_computer.entry(r.location_id.clone()).or_default().push(r);
    }
    let names: HashMap<String, String> = db::list_locations(conn)?.into_iter().map(|l| (l.id, l.name)).collect();
    let by = sort.col.as_str();
    let mut hits: Vec<Hit> = Vec::new();
    let found = std::iter::once((false, rows)).chain(on_computer.into_values().map(|r| (true, r)));
    for (computer, rows) in found {
        hits.extend(aggregate(rows).into_iter().map(|(low, path)| {
            let text = match by {
                "name" => order_key(leaf(&path.display)),
                "folder" => order_key(path.display.rfind('/').map_or("", |i| &path.display[..i])),
                "where" => order_key(&path.holders.iter().filter_map(|(id, _)| names.get(id)).map(String::as_str).collect::<Vec<_>>().join(",")),
                _ => String::new(),
            };
            let number = match by {
                "size" => path.size,
                "mtime" => path.mtime,
                "prot" => i64::from(path.on_vault) + 2 * i64::from(path.on_vault && path.on_cloud),
                _ => 0,
            };
            Hit { fit: fits.get(&low).copied().unwrap_or(0), key: order_key(&path.display), text, number, computer, path }
        }));
    }
    let total = hits.len();
    let order = |a: &Hit, b: &Hit| {
        // Without a column: what fits best. Empty ones stay last either way.
        let c = b.fit.cmp(&a.fit).then(a.text.is_empty().cmp(&b.text.is_empty()));
        let column = natural(&a.text, &b.text).then(a.number.cmp(&b.number));
        let c = match by {
            "" => c,
            _ => a.text.is_empty().cmp(&b.text.is_empty()).then(if sort.down { column.reverse() } else { column }),
        };
        c.then_with(|| natural(&a.key, &b.key)).then_with(|| a.path.display.cmp(&b.path.display)).then(a.computer.cmp(&b.computer)).then_with(|| a.path.holders.cmp(&b.path.holders))
    };
    if hits.len() > limit {
        hits.select_nth_unstable_by(limit, order);
        hits.truncate(limit);
    }
    hits.sort_unstable_by(order);

    let mut nodes: Vec<LibNode> = Vec::new();
    let mut by_path: HashMap<String, PathAgg> = HashMap::new();
    let mut computer: Vec<bool> = Vec::new();
    for h in hits {
        let rel = h.path.display.clone();
        let mut n = LibNode { name: leaf(&rel).to_string(), path: rel.clone(), is_dir: false, family: family(leaf(&rel)).into(), ..Default::default() };
        add_path(&mut n, &h.path);
        nodes.push(n);
        computer.push(h.computer);
        if !h.computer {
            by_path.insert(rel.to_lowercase(), h.path);
        }
    }
    attach_extra_copies(conn, &mut nodes, &by_path)?;
    let rows = nodes
        .into_iter()
        .zip(computer)
        .map(|(node, computer)| {
            f.set(&node.path);
            // A file here says nothing about the copies of the same path on a drive.
            let node = if computer { LibNode { extra_copies: 0, ..node } } else { node };
            SearchRow { marks: words.marks(&f), computer, node }
        })
        .collect();
    let instead = if total == 0 && !words.is_empty() { nearest(conn, query, &words, filter)? } else { None };
    Ok(SearchResult { rows, total, instead })
}

/// The same search with each word that is nowhere put right, when that finds something.
fn nearest(conn: &Connection, query: &str, words: &Words, filter: &SearchFilter) -> Result<Option<Instead>> {
    let mut near = Nearest::new(words);
    let mut f = Folded::default();
    each_named(conn, filter, |rel, _| {
        f.set(rel);
        near.add(rel, &f);
        Ok(())
    })?;
    let Some(query) = near.instead(query) else { return Ok(None) };
    let found = search(conn, &query, filter, &SearchSort::default(), 1)?;
    Ok((found.total > 0).then_some(Instead { query, files: found.total }))
}

// ------------------------------------------------------------------- space

/// Per vault (and the staging drive): bytes by standard folder and what
/// would free space.
pub fn space_report(conn: &Connection, locs: &[Location]) -> Result<SpaceReport> {
    let assignments = db::folder_vaults(conn)?;
    let name_of = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone()).unwrap_or_else(|| "another vault".into());
    let mut drives = Vec::new();
    for l in locs.iter().filter(|l| l.kind == roles::VAULT || l.kind == roles::STAGING) {
        let mut st = conn.prepare(
            "SELECT CASE WHEN instr(rel_path, '/') > 0 THEN substr(rel_path, 1, instr(rel_path, '/') - 1) ELSE '' END AS top, COUNT(*), COALESCE(SUM(size), 0)
             FROM files WHERE location_id = ?1 GROUP BY top",
        )?;
        let mut by_folder: HashMap<String, FolderBytes> = HashMap::new();
        for row in st.query_map(params![l.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))? {
            let (top, files, bytes) = row?;
            let folder = if top.is_empty() { "Other".to_string() } else { top_folder(&top) };
            let e = by_folder.entry(folder.clone()).or_insert_with(|| FolderBytes { folder, ..Default::default() });
            e.files += files;
            e.bytes += bytes;
        }
        let mut by_folder: Vec<FolderBytes> = by_folder.into_values().collect();
        let order = |f: &str| layout::STANDARD_FOLDERS.iter().position(|s| *s == f).unwrap_or(99);
        by_folder.sort_by_key(|f| order(&f.folder));
        let used_bytes = by_folder.iter().map(|f| f.bytes).sum();
        let used_files = by_folder.iter().map(|f| f.files).sum();
        let (dup_files, dup_wasted): (i64, i64) = conn.query_row(
            "SELECT COALESCE(SUM(n - 1), 0), COALESCE(SUM((n - 1) * size), 0) FROM (
                SELECT size, COUNT(*) n FROM files WHERE location_id = ?1 AND hash IS NOT NULL AND size > 0 GROUP BY hash, size HAVING n > 1)",
            params![l.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (pending_files, pending_bytes): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM actions WHERE kind IN ('delete','release') AND target_location_id = ?1 AND status IN ('pending','scheduled','approved')",
            params![l.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut misplaced = Vec::new();
        if l.kind == roles::VAULT {
            for f in &by_folder {
                if let Some(other) = assignments.get(&f.folder) {
                    if *other != l.id {
                        misplaced.push(Misplaced { folder: f.folder.clone(), files: f.files, bytes: f.bytes, assigned_to: other.clone(), assigned_name: name_of(other) });
                    }
                }
            }
        }
        drives.push(DriveSpace {
            location_id: l.id.clone(),
            name: l.name.clone(),
            kind: l.kind.clone(),
            online: l.online,
            total_bytes: l.total_bytes,
            free_bytes: l.free_bytes,
            used_files,
            used_bytes,
            by_folder,
            dup_files,
            dup_wasted,
            pending_files,
            pending_bytes,
            misplaced,
        });
    }
    drives.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| b.used_bytes.cmp(&a.used_bytes)));
    Ok(SpaceReport { drives })
}

// -------------------------------------------------------------- duplicates

const COPY: &str = "f.location_id, f.rel_path, f.size, f.mtime, f.hash, f.fingerprint";

/// Not a file that reads differently from its checksum on record: it may be
/// damaged, so it neither stays nor goes as a copy.
const WHOLE: &str = "NOT EXISTS (SELECT 1 FROM mismatches m WHERE m.location_id = f.location_id AND m.rel_path = f.rel_path)";

fn row_copy(r: &rusqlite::Row) -> rusqlite::Result<Copy> {
    Ok(Copy { location_id: r.get(0)?, rel: norm(&r.get::<_, String>(1)?), size: r.get(2)?, mtime: r.get(3)?, hash: r.get(4)?, ends: r.get(5)? })
}

/// Files on the vaults that are, or are likely to be, one and the same:
/// checksums that match, then files with the same ends not read in full yet,
/// then (across vaults) the same path and size with nothing read at all.
fn groups(conn: &Connection, min_size: i64, within: bool) -> Result<Vec<Vec<Copy>>> {
    let shared = if within { "GROUP BY g.location_id, g.x HAVING COUNT(*) > 1" } else { "GROUP BY g.x HAVING COUNT(DISTINCT g.location_id) > 1" };
    let again = |col: &str| format!("SELECT g.x FROM (SELECT f2.location_id, f2.{col} AS x FROM files f2 JOIN locations l2 ON l2.id = f2.location_id WHERE l2.kind = 'vault' AND f2.{col} IS NOT NULL AND f2.size > 0) g {shared}");
    let mut st = conn.prepare(&format!(
        "SELECT {COPY} FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind = 'vault' AND f.size >= ?1 AND (f.hash IN ({}) OR f.fingerprint IN ({})) AND {WHOLE}",
        again("hash"),
        again("fingerprint")
    ))?;
    let place = |c: &Copy| if within { c.location_id.clone() } else { String::new() };
    let mut by_hash: HashMap<(String, String), Vec<Copy>> = HashMap::new();
    let mut unread: Vec<Copy> = Vec::new();
    for c in st.query_map(params![min_size.max(1)], row_copy)? {
        let c = c?;
        match &c.hash {
            Some(h) => by_hash.entry((place(&c), h.clone())).or_default().push(c),
            None => unread.push(c),
        }
    }
    // One not read in full joins the files its ends match, unless those are
    // known to be different files: then only a full read can tell.
    let mut ends: HashMap<(String, String), HashSet<String>> = HashMap::new();
    for ((at, h), list) in &by_hash {
        for e in list.iter().filter_map(|c| c.ends.clone()) {
            ends.entry((at.clone(), e)).or_default().insert(h.clone());
        }
    }
    let mut by_ends: HashMap<(String, String), Vec<Copy>> = HashMap::new();
    for c in unread {
        let at = place(&c);
        let Some(e) = c.ends.clone() else { continue };
        match ends.get(&(at.clone(), e.clone())).map(|h| h.iter().collect::<Vec<_>>()).as_deref() {
            None => by_ends.entry((at, e)).or_default().push(c),
            Some([one]) => {
                if let Some(list) = by_hash.get_mut(&(at, one.to_string())) {
                    list.push(c);
                }
            }
            Some(_) => {}
        }
    }
    let enough = |g: &Vec<Copy>| g.len() > 1 && (within || g.iter().any(|c| c.location_id != g[0].location_id));
    let mut out: Vec<Vec<Copy>> = by_hash.into_values().chain(by_ends.into_values()).filter(enough).collect();
    if !within {
        let listed: HashSet<(String, String)> = out.iter().flatten().map(|c| (c.location_id.clone(), c.rel.to_lowercase())).collect();
        for list in same_paths(conn, min_size)? {
            for g in crate::plan::alike(list) {
                if !g.iter().any(|c| listed.contains(&(c.location_id.clone(), c.rel.to_lowercase()))) {
                    out.push(g);
                }
            }
        }
    }
    Ok(out)
}

/// The files that have the same path on two or more vaults, by path.
fn same_paths(conn: &Connection, min_size: i64) -> Result<Vec<Vec<Copy>>> {
    let mut st = conn.prepare(&format!(
        "SELECT {COPY} FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind = 'vault' AND f.size >= ?1 AND {WHOLE} AND f.rel_path IN (
            SELECT g.rel_path FROM files g JOIN locations k ON k.id = g.location_id WHERE k.kind = 'vault'
            GROUP BY g.rel_path HAVING COUNT(DISTINCT g.location_id) > 1)
         ORDER BY f.rel_path"
    ))?;
    let mut out: Vec<Vec<Copy>> = Vec::new();
    for c in st.query_map(params![min_size.max(0)], row_copy)? {
        let c = c?;
        match out.last_mut() {
            Some(l) if l[0].rel.eq_ignore_ascii_case(&c.rel) || l[0].rel.to_lowercase() == c.rel.to_lowercase() => l.push(c),
            _ => out.push(vec![c]),
        }
    }
    out.retain(|l| l.len() > 1);
    Ok(out)
}

fn rejected_erases(conn: &Connection) -> Result<HashSet<(String, String)>> {
    let mut st = conn.prepare("SELECT target_location_id, target_rel FROM actions WHERE kind = 'delete' AND status = 'rejected'")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, norm(&r.get::<_, String>(1)?).to_lowercase())))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Would a name be lost with the copy that goes (see `Keep::same_name`)?
fn renamed(rule: &Keep, keep: &Copy, other: &Copy) -> bool {
    !rule.same_name(keep, other)
}

/// Walk every duplicate group on the vaults under `opts`, choose the keeper
/// with the keep rule and report each (keeper, extra copy) pair the filters
/// let through. The list, the files behind a row and the erase all read this,
/// so an erase never reaches a file that was filtered out.
///
/// Of each name one copy stays. The same content under different names is
/// reported apart (`renamed`), and only when both were read in full: a
/// likeness alone says nothing about two files that not even share a name.
/// Returns the groups, and the pairs left out for that reason.
fn dedup_scan(conn: &Connection, opts: &DedupOptions, rule: &Keep, mut visit: impl FnMut(&Copy, &Copy, Proof, bool)) -> Result<(i64, i64)> {
    let within = opts.scope != "vaults";
    let rejected = rejected_erases(conn)?;
    let shows = Shows::new(opts);
    let (mut n_groups, mut unread) = (0, 0);
    for mut copies in groups(conn, opts.filter.min_bytes.unwrap_or(0), within)? {
        copies.retain(|c| !rule.left(c));
        if copies.len() < 2 {
            continue;
        }
        n_groups += 1;
        let mut each = |list: &[Copy]| -> Option<Copy> {
            let at = rule.choose(list)?;
            let keep = &list[at];
            for (i, c) in list.iter().enumerate() {
                if i == at || (!within && c.location_id == keep.location_id) {
                    continue; // copies inside the kept vault are a within-drive matter
                }
                let both = rule.both(keep, c);
                if !both && rule.stays_beside(c, keep, &copies) {
                    continue;
                }
                let proof = compare(keep, c);
                let listed = proof != Proof::Different && shows.file(c) && shows.place(&[c], &[c, keep]);
                if listed && renamed(rule, keep, c) && proof != Proof::Same {
                    unread += 1;
                } else if listed && (opts.proof.is_empty() || opts.proof == proof.as_str()) {
                    visit(keep, c, proof, both || rejected.contains(&(c.location_id.clone(), c.rel.to_lowercase())));
                }
            }
            Some(keep.clone())
        };
        let names = keep::by_name(&copies, &rule.was);
        let firsts: Vec<Copy> = names.iter().filter_map(|l| each(l)).collect();
        if firsts.len() > 1 {
            // One not read in full must not stand between two that were.
            let (read, not): (Vec<Copy>, Vec<Copy>) = firsts.into_iter().partition(|c| c.hash.is_some());
            each(&read);
            unread += if read.is_empty() { not.len() as i64 - 1 } else { not.len() as i64 };
        }
    }
    Ok((n_groups, unread))
}

/// Every file on record that the filters show.
pub fn each_file(conn: &Connection, opts: &DedupOptions, mut visit: impl FnMut(&Copy)) -> Result<()> {
    let shows = Shows::new(opts);
    let mut st = conn.prepare(&format!("SELECT {COPY} FROM files f WHERE f.size >= ?1"))?;
    for c in st.query_map(params![opts.filter.min_bytes.unwrap_or(0)], row_copy)? {
        let c = c?;
        if shows.file(&c) && shows.place(&[&c], &[&c]) {
            visit(&c);
        }
    }
    Ok(())
}

/// Every duplicate (the copy that stays, the extra one) in these pairs, or in
/// all when none is named, that the filters show and the owner has not
/// decided about. Files with different names are never among them.
pub fn each_duplicate(conn: &Connection, opts: &DedupOptions, pairs: &[String], mut visit: impl FnMut(&Copy, &Copy)) -> Result<()> {
    let asked = asked_erases(conn, &opts.state)?;
    let wanted: HashSet<&str> = pairs.iter().map(String::as_str).collect();
    let rule = Keep::load(conn)?;
    dedup_scan(conn, opts, &rule, |keep, other, _, is_rejected| {
        let was_asked = rule.held(other).is_some() || asked.contains(&(other.location_id.clone(), other.rel.to_lowercase()));
        if !renamed(&rule, keep, other) && state_fits(&opts.state, was_asked, is_rejected) && (wanted.is_empty() || wanted.contains(pair_key(&rule, keep, other).as_str())) {
            visit(keep, other);
        }
    })?;
    Ok(())
}

/// A row: two folders, and apart from the rest those of their files that have
/// different names.
fn pair_key(rule: &Keep, keep: &Copy, other: &Copy) -> String {
    let folders = folders_key(keep, other);
    if renamed(rule, keep, other) { format!("{folders}|names") } else { folders }
}

fn folders_key(keep: &Copy, other: &Copy) -> String {
    format!("{}|{}|{}|{}", keep.location_id, parent(&keep.rel).to_lowercase(), other.location_id, parent(&other.rel).to_lowercase())
}

/// One file of a row, as a number; those of a row together say whether it is
/// still the row that was shown.
fn stamp_of(keep: &Copy, other: &Copy) -> u64 {
    let id = format!("{}\n{}\n{}\n{}\n{}", keep.location_id, keep.rel.to_lowercase(), other.location_id, other.rel.to_lowercase(), other.size);
    u64::from_le_bytes(blake3::hash(id.as_bytes()).as_bytes()[..8].try_into().unwrap_or_default())
}

/// The page's filters, ready to test files with.
struct Shows<'a> {
    f: &'a SearchFilter,
    words: Vec<String>,
    folder: String,
    newer: i64,
    older: i64,
}

impl<'a> Shows<'a> {
    fn new(opts: &'a DedupOptions) -> Self {
        let f = &opts.filter;
        let ago = |d: Option<i64>, none: i64| d.map_or(none, |d| chrono::Utc::now().timestamp() - d * 86_400);
        Shows {
            f,
            words: norm(&opts.words).to_lowercase().split_whitespace().map(String::from).collect(),
            folder: norm(f.folder.as_deref().unwrap_or("")).trim_matches('/').to_lowercase(),
            newer: ago(f.modified_days, i64::MIN),
            older: ago(f.older_days, i64::MAX),
        }
    }

    /// What the file itself is: size, kind, type and date.
    fn file(&self, c: &Copy) -> bool {
        let f = self.f;
        c.size >= f.min_bytes.unwrap_or(0)
            && c.size <= f.max_bytes.unwrap_or(i64::MAX)
            && c.mtime >= self.newer
            && c.mtime < self.older
            && (f.families.is_empty() || f.families.iter().any(|x| x == family(leaf(&c.rel))))
            && (f.extensions.is_empty() || f.extensions.contains(&ext(&c.rel)))
    }

    /// Where it is: one of `on` on the drives asked for, and one of `paths`
    /// under the folder, every word in one path or another.
    fn place(&self, on: &[&Copy], paths: &[&Copy]) -> bool {
        if !self.f.location_ids.is_empty() && !on.iter().any(|c| self.f.location_ids.contains(&c.location_id)) {
            return false;
        }
        if self.words.is_empty() && self.folder.is_empty() {
            return true;
        }
        let rels: Vec<String> = paths.iter().map(|c| c.rel.to_lowercase()).collect();
        let under = |r: &String| r.strip_prefix(&self.folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        (self.folder.is_empty() || rels.iter().any(under)) && self.words.iter().all(|w| rels.iter().any(|r| r.contains(w)))
    }
}

/// Erases that wait or are approved, by drive and path.
fn asked_erases(conn: &Connection, want: &str) -> Result<HashSet<(String, String)>> {
    // For "open" an erase that is only proposed does not count.
    let waiting = if want == "open" { "" } else { "'pending'," };
    let mut st = conn.prepare(&format!("SELECT target_location_id, target_rel FROM actions WHERE kind = 'delete' AND status IN ({waiting}'scheduled','approved')"))?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, norm(&r.get::<_, String>(1)?).to_lowercase())))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Whether the wanted state ("new", "asked", "kept", "open"; any when empty) fits.
fn state_fits(want: &str, asked: bool, rejected: bool) -> bool {
    match want {
        "new" | "open" => !asked && !rejected,
        "asked" => asked && !rejected,
        "kept" => rejected,
        _ => true,
    }
}

fn sample_of(keep: &Copy, other: &Copy, proof: Proof, asked: bool) -> DupSample {
    DupSample { keep_rel: keep.rel.clone(), other_rel: other.rel.clone(), size: other.size, keep_mtime: keep.mtime, other_mtime: other.mtime, proof: proof.as_str().into(), asked }
}

/// Duplicate pairs on the vaults, largest first.
pub fn dedup_pairs(conn: &Connection, opts: &DedupOptions, locs: &[Location], limit: usize) -> Result<DupReport> {
    let name_of = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone()).unwrap_or_else(|| id.to_string());
    let proposed = asked_erases(conn, &opts.state)?;
    let approved = asked_erases(conn, "open")?;
    let mut types: HashMap<String, DupType> = HashMap::new();
    let mut all_types = opts.clone();
    let wanted = std::mem::take(&mut all_types.filter.extensions);
    let mut pairs: HashMap<String, DupPair> = HashMap::new();
    let mut stamps: HashMap<String, u64> = HashMap::new();
    let (mut total_wasted, mut total_files) = (0, 0);
    let rule = Keep::load(conn)?;
    let (mut renamed_files, mut renamed_bytes) = (0, 0);
    let (groups, renamed_unread) = dedup_scan(conn, &all_types, &rule, |keep, other, proof, is_rejected| {
        let going_to = rule.held(other);
        let asked = going_to.is_some() || proposed.contains(&(other.location_id.clone(), other.rel.to_lowercase()));
        if !state_fits(&opts.state, asked, is_rejected) {
            return;
        }
        let e = ext(&other.rel);
        let listed = wanted.is_empty() || wanted.contains(&e);
        if !e.is_empty() && (!is_rejected || opts.state == "kept") {
            let t = types.entry(e.clone()).or_insert_with(|| DupType { ext: e, ..Default::default() });
            t.files += 1;
            t.bytes += other.size;
        }
        if !listed {
            return;
        }
        let key = pair_key(&rule, keep, other);
        let p = pairs.entry(key.clone()).or_insert_with(|| DupPair {
            key,
            keep_location_id: keep.location_id.clone(),
            keep_name: name_of(&keep.location_id),
            keep_folder: parent(&keep.rel).to_string(),
            other_location_id: other.location_id.clone(),
            other_name: name_of(&other.location_id),
            other_folder: parent(&other.rel).to_string(),
            chosen: rule.chosen(keep, other),
            renamed: renamed(&rule, keep, other),
            ..Default::default()
        });
        if is_rejected {
            p.rejected += 1;
            return;
        }
        p.files += 1;
        p.bytes += other.size;
        if going_to.is_none() && rule.held(keep).is_none() {
            *stamps.entry(p.key.clone()).or_default() ^= stamp_of(keep, other);
        }
        if let Some(id) = going_to {
            p.going_to.get_or_insert_with(|| name_of(id));
        }
        p.likely += i64::from(proof == Proof::Likely);
        if p.renamed {
            renamed_files += 1;
            renamed_bytes += other.size;
        } else {
            total_wasted += other.size;
            total_files += 1;
        }
        p.proposed += i64::from(asked);
        p.proposed_bytes += if asked { other.size } else { 0 };
        p.approved += i64::from(going_to.is_none() && approved.contains(&(other.location_id.clone(), other.rel.to_lowercase())));
        if p.sample.len() < 12 {
            p.sample.push(sample_of(keep, other, proof, asked));
        }
    })?;
    let mut pairs: Vec<DupPair> = pairs.into_values().filter(|p| p.files > 0 || p.rejected > 0).collect();
    for p in &mut pairs {
        p.stamp = format!("{:016x}", stamps.get(&p.key).copied().unwrap_or(0));
    }
    pairs.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| b.files.cmp(&a.files)));
    let truncated = pairs.len() > limit;
    pairs.truncate(limit);
    let mut types: Vec<DupType> = types.into_values().collect();
    types.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.ext.cmp(&b.ext)));
    let likely = db::likely_duplicates(conn)?;
    let here = |id: &str| locs.iter().any(|l| l.id == id && l.online);
    let (mut likely_here, mut likely_here_bytes) = (0, 0);
    for (id, _, size, _) in &likely {
        if here(id) {
            likely_here += 1;
            likely_here_bytes += size;
        }
    }
    Ok(DupReport { pairs, groups, total_files, types, total_wasted, likely: likely.len() as i64, likely_here, likely_here_bytes, truncated, renamed_files, renamed_bytes, renamed_unread })
}

/// The files behind one pair, largest first.
pub fn dedup_files(conn: &Connection, opts: &DedupOptions, key: &str, limit: usize) -> Result<Vec<DupSample>> {
    let asked = asked_erases(conn, &opts.state)?;
    let mut out = Vec::new();
    let rule = Keep::load(conn)?;
    dedup_scan(conn, opts, &rule, |keep, other, proof, is_rejected| {
        let asked = rule.held(other).is_some() || asked.contains(&(other.location_id.clone(), other.rel.to_lowercase()));
        if pair_key(&rule, keep, other) == key && state_fits(&opts.state, asked, is_rejected) && (!is_rejected || opts.state == "kept") {
            out.push(sample_of(keep, other, proof, asked));
        }
    })?;
    out.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.other_rel.cmp(&b.other_rel)));
    out.truncate(limit);
    Ok(out)
}

/// Ask for the picked extra copies to be erased: pending changes with the
/// keeper recorded, which the Pending page approves and applies, and which
/// land in the drive's trash like every other erase. Only files the filters
/// show are asked for. Returns how many were not asked for before.
pub fn dedup_erase(conn: &Connection, opts: &DedupOptions, locs: &[Location], picks: &[DupPick]) -> Result<usize> {
    let (out, new) = erases(conn, opts, locs, picks)?;
    if out.is_empty() {
        return Ok(0);
    }
    db::add_user_actions(conn, &out)?;
    Ok(new)
}

/// "Clean up": the owner saw what stays and what goes and said go. The same
/// erases, approved at once with the copy they were shown; returns them by
/// the drive they are on, to be carried out by themselves. Everything else
/// that waits for a decision, or is approved for later, is left as it is.
pub fn dedup_clean(conn: &Connection, opts: &DedupOptions, locs: &[Location], picks: &[DupPick]) -> Result<Vec<Action>> {
    let (out, _) = erases(conn, opts, locs, picks)?;
    let tx = conn.unchecked_transaction()?;
    db::add_user_actions(&tx, &out)?;
    let mut done = Vec::new();
    {
        let mut find = tx.prepare("SELECT id FROM actions WHERE kind = 'delete' AND target_location_id = ?1 AND target_rel = ?2 AND source_location_id = ?3")?;
        // An earlier proposal may name a third copy: what counts is the one shown.
        let mut fix = tx.prepare("UPDATE actions SET status = 'pending', source_rel = ?2, size = ?3, proof = ?4, reason = ?5, due_at = NULL, routine_id = NULL, fault = NULL, note = NULL, seen_stamp = 'user' WHERE id = ?1")?;
        let mut others = tx.prepare("DELETE FROM actions WHERE kind = 'delete' AND target_location_id = ?1 AND target_rel = ?2 AND id <> ?3 AND routine_id IS NULL AND status IN ('pending', 'scheduled', 'approved', 'failed')")?;
        for a in &out {
            let id: i64 = find.query_row(params![a.target_location_id, a.target_rel, a.source_location_id], |r| r.get(0))?;
            fix.execute(params![id, a.source_rel, a.size, a.proof, a.reason])?;
            others.execute(params![a.target_location_id, a.target_rel, id])?;
            db::mark_actions(&tx, &[id], "approved")?;
            done.extend(db::get_action(&tx, id)?);
        }
    }
    tx.commit()?;
    Ok(done)
}

/// Both copies stay. A whole row with nothing filtered out is a choice for
/// its two folders, and holds for files that come later; else it is one for
/// these files. Returns the files it is about.
pub fn dedup_both(conn: &Connection, opts: &DedupOptions, picks: &[DupPick]) -> Result<usize> {
    let picked = by_key(picks);
    let plain = unfiltered(opts)?;
    let asked = asked_erases(conn, &opts.state)?;
    let rule = Keep::load(conn)?;
    let mut files: Vec<(Copy, Copy)> = Vec::new();
    dedup_scan(conn, opts, &rule, |keep, other, _, is_rejected| {
        let was_asked = asked.contains(&(other.location_id.clone(), other.rel.to_lowercase()));
        if is_picked(&rule, &picked, keep, other) && !is_rejected && rule.held(other).is_none() && rule.held(keep).is_none() && state_fits(&opts.state, was_asked, false) {
            files.push((keep.clone(), other.clone()));
        }
    })?;
    let tx = conn.unchecked_transaction()?;
    for (keep, other) in &files {
        tx.execute(
            "DELETE FROM actions WHERE kind = 'delete' AND routine_id IS NULL AND status IN ('pending', 'scheduled', 'approved', 'failed') AND target_location_id = ?1 AND target_rel = ?2",
            params![other.location_id, other.rel],
        )?;
        let by_file = renamed(&rule, keep, other) || keep.location_id == other.location_id && parent(&keep.rel).eq_ignore_ascii_case(parent(&other.rel));
        if plain && !by_file && picked.get(pair_key(&rule, keep, other).as_str()).is_some_and(|f| f.is_none()) {
            keep::set_both(&tx, (&keep.location_id, parent(&keep.rel)), (&other.location_id, parent(&other.rel)), true)?;
            continue;
        }
        crate::keep_on::set_both_files(&tx, keep, other, true)?;
    }
    tx.commit()?;
    Ok(files.len())
}

/// Take back that both copies stay: these are asked about again. For a whole
/// row the choice for its two folders falls first, and what was chosen file by
/// file before stays; for some files of it the others are still kept, now by
/// name.
pub fn dedup_again(conn: &Connection, opts: &DedupOptions, picks: &[DupPick]) -> Result<usize> {
    let picked = by_key(picks);
    let folders: HashSet<&str> = picked.keys().map(|k| k.strip_suffix("|names").unwrap_or(k)).collect();
    let whole = unfiltered(&DedupOptions { state: String::new(), ..opts.clone() })?;
    let rule = Keep::load(conn)?;
    let spots = |k: &Copy, o: &Copy| (keep::spot(k), keep::spot(o));
    let mut files: Vec<(Copy, Copy)> = Vec::new();
    dedup_scan(conn, opts, &rule, |keep, other, _, is_rejected| {
        if is_rejected && is_picked(&rule, &picked, keep, other) {
            files.push((keep.clone(), other.clone()));
        }
    })?;
    let asked: HashSet<_> = files.iter().map(|(k, o)| spots(k, o)).collect();
    let mut rest: Vec<(Copy, Copy)> = Vec::new();
    let everything = DedupOptions { scope: opts.scope.clone(), ..Default::default() };
    dedup_scan(conn, &everything, &rule, |keep, other, _, _| {
        if folders.contains(folders_key(keep, other).as_str()) && rule.both_folders(keep, other) && !asked.contains(&spots(keep, other)) {
            rest.push((keep.clone(), other.clone()));
        }
    })?;
    let tx = conn.unchecked_transaction()?;
    let mut n = 0;
    for (keep, other) in &files {
        let by_folder = rule.both_folders(keep, other);
        if by_folder {
            keep::set_both(&tx, (&keep.location_id, parent(&keep.rel)), (&other.location_id, parent(&other.rel)), false)?;
        }
        let named = whole && by_folder && picked.get(pair_key(&rule, keep, other).as_str()).is_some_and(|f| f.is_none());
        if named && rule.both_files(keep, other) {
            continue;
        }
        n += 1;
        crate::keep_on::set_both_files(&tx, keep, other, false)?;
        tx.execute("DELETE FROM actions WHERE kind = 'delete' AND status = 'rejected' AND target_location_id = ?1 AND target_rel = ?2", params![other.location_id, other.rel])?;
    }
    for (keep, other) in &rest {
        crate::keep_on::set_both_files(&tx, keep, other, true)?;
    }
    tx.commit()?;
    Ok(n)
}

/// Nothing narrowed down: a row is all there is of its two folders.
fn unfiltered(opts: &DedupOptions) -> Result<bool> {
    let bare = DedupOptions { scope: opts.scope.clone(), ..Default::default() };
    Ok(serde_json::to_value(opts)? == serde_json::to_value(&bare)?)
}

/// The erases behind the picked rows, and how many were not asked for yet.
fn erases(conn: &Connection, opts: &DedupOptions, locs: &[Location], picks: &[DupPick]) -> Result<(Vec<NewAction>, usize)> {
    let picked = by_key(picks);
    let asked = asked_erases(conn, &opts.state)?;
    let mut new = 0;
    let mut stamps: HashMap<String, u64> = HashMap::new();
    let name_of = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone()).unwrap_or_else(|| id.to_string());
    let mut out: Vec<NewAction> = Vec::new();
    let rule = Keep::load(conn)?;
    let mut unnamed = false;
    dedup_scan(conn, opts, &rule, |keep, other, proof, is_rejected| {
        let was_asked = asked.contains(&(other.location_id.clone(), other.rel.to_lowercase()));
        // One that waits for a copy on another drive goes after that.
        if rule.held(other).is_some() || rule.held(keep).is_some() || is_rejected || !state_fits(&opts.state, was_asked, is_rejected) {
            return;
        }
        let key = pair_key(&rule, keep, other);
        let Some(files) = picked.get(key.as_str()) else { return };
        *stamps.entry(key).or_default() ^= stamp_of(keep, other);
        unnamed |= files.is_none() && renamed(&rule, keep, other);
        if !is_picked(&rule, &picked, keep, other) {
            return;
        }
        new += usize::from(!was_asked);
        let reason = if proof == Proof::Likely {
            format!("Likely the same as {} on {}; both are read in full before this one is erased", keep.rel, name_of(&keep.location_id))
        } else if keep.location_id == other.location_id {
            format!("Same content as {} on this drive (asked in Files, Twice)", keep.rel)
        } else {
            format!("Same content as {}: {} (asked in Files, Twice)", name_of(&keep.location_id), keep.rel)
        };
        let reason = if renamed(&rule, keep, other) { format!("{reason}; it has another name, you ticked it") } else { reason };
        out.push(NewAction {
            kind: "delete".into(),
            target_location_id: other.location_id.clone(),
            target_rel: other.rel.clone(),
            source_location_id: keep.location_id.clone(),
            source_rel: keep.rel.clone(),
            size: other.size,
            reason,
            proof: proof.as_str().into(),
            ..Default::default()
        });
    })?;
    // A scan or another choice may have changed a row since it was shown:
    // the owner said yes to those files, not to these.
    anyhow::ensure!(!unnamed, "These files have different names: tick the ones that may go.");
    for p in picks {
        if p.stamp.as_deref().is_some_and(|s| s != format!("{:016x}", stamps.get(&p.key).copied().unwrap_or(0))) {
            anyhow::bail!("These files changed since the list was made. Nothing was done; look at it again.");
        }
    }
    Ok((out, new))
}

type Picked<'a> = HashMap<&'a str, Option<HashSet<String>>>;

fn by_key(picks: &[DupPick]) -> Picked<'_> {
    picks.iter().map(|p| (p.key.as_str(), p.files.as_ref().map(|l| l.iter().map(|r| norm(r).to_lowercase()).collect()))).collect()
}

fn is_picked(rule: &Keep, picked: &Picked, keep: &Copy, other: &Copy) -> bool {
    picked.get(pair_key(rule, keep, other).as_str()).is_some_and(|files| files.as_ref().map_or(true, |f| f.contains(&other.rel.to_lowercase())))
}

/// Choose where the picked files are kept: "other" (the copy that would go),
/// "recommended", or a drive. As with an erase, only files the filters show.
/// A whole row with nothing filtered out is a choice for its two folders,
/// which then holds for files that come later too.
pub fn dedup_keep(conn: &Connection, opts: &DedupOptions, locs: &[Location], picks: &[DupPick], to: &str) -> Result<KeptOn> {
    let picked = by_key(picks);
    let plain = unfiltered(opts)?;
    let mut groups: Vec<Group> = Vec::new();
    let mut at: HashMap<(String, String), usize> = HashMap::new();
    let mut folders: Vec<(Copy, Copy)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let asked = asked_erases(conn, &opts.state)?;
    let rule = Keep::load(conn)?;
    dedup_scan(conn, opts, &rule, |keep, other, _, is_rejected| {
        let was_asked = rule.held(other).is_some() || asked.contains(&(other.location_id.clone(), other.rel.to_lowercase()));
        // A copy on a third drive makes the old ones go by themselves.
        if renamed(&rule, keep, other) && !matches!(to, "other" | "recommended") {
            return;
        }
        if !is_picked(&rule, &picked, keep, other) || !state_fits(&opts.state, was_asked, is_rejected) || (is_rejected && opts.state != "kept") {
            return;
        }
        let n = *at.entry(keep::spot(keep)).or_insert_with(|| {
            // Neither stays while a new copy is on its way elsewhere.
            groups.push(Group { copies: vec![keep.clone()], stays: rule.held(keep).is_none().then_some(0) });
            groups.len() - 1
        });
        groups[n].copies.push(other.clone());
        let key = pair_key(&rule, keep, other);
        if plain && !renamed(&rule, keep, other) && picked.get(key.as_str()).is_some_and(|f| f.is_none()) && seen.insert(key) {
            folders.push((keep.clone(), other.clone()));
        }
    })?;
    let to = match to {
        "other" => To::Other,
        "recommended" => To::Recommended,
        id => To::Drive(id, None),
    };
    let out = keep_on(conn, locs, &groups, to)?;
    for (k, o) in &folders {
        let turned = match to {
            To::Other => true,
            To::Drive(id, _) => o.location_id == id && k.location_id != id,
            To::Recommended => false,
        };
        let (a, b) = ((o.location_id.as_str(), parent(&o.rel)), (k.location_id.as_str(), parent(&k.rel)));
        if turned && !(a.0 == b.0 && a.1.eq_ignore_ascii_case(b.1)) {
            keep::set_pair(conn, a, b)?;
        }
    }
    Ok(out)
}

// ------------------------------------------------------ different versions

/// Two files at one path that are known to differ, `a` on the drive that
/// comes first by id.
fn differing(conn: &Connection, opts: &DedupOptions) -> Result<Vec<(Copy, Copy)>> {
    let shows = Shows::new(opts);
    let mut out = Vec::new();
    for mut list in same_paths(conn, 0)? {
        list.sort_by(|a, b| a.location_id.cmp(&b.location_id));
        for i in 0..list.len() {
            for j in i + 1..list.len() {
                let two = [&list[i], &list[j]];
                if compare(two[0], two[1]) == Proof::Different && two.iter().any(|c| shows.file(c)) && shows.place(&two, &two) {
                    out.push((list[i].clone(), list[j].clone()));
                }
            }
        }
    }
    Ok(out)
}

fn version_key(a: &Copy, b: &Copy) -> String {
    format!("{}|{}|{}", a.location_id, b.location_id, parent(&a.rel).to_lowercase())
}

/// Files that share a path on two vaults and are not the same: listed per
/// folder with both dates and sizes, never counted or erased as duplicates.
pub fn versions(conn: &Connection, opts: &DedupOptions, locs: &[Location], limit: usize) -> Result<Vec<VersionPair>> {
    let name_of = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone()).unwrap_or_else(|| id.to_string());
    let both = rejected_erases(conn)?;
    let mut asked: HashSet<(String, String)> = HashSet::new();
    let mut st = conn.prepare("SELECT target_location_id, target_rel FROM actions WHERE kind = 'delete' AND status IN ('pending', 'approved')")?;
    for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, norm(&r.get::<_, String>(1)?).to_lowercase())))? {
        asked.insert(row?);
    }
    let key = |c: &Copy| (c.location_id.clone(), c.rel.to_lowercase());
    let mut out: HashMap<String, VersionPair> = HashMap::new();
    for (a, b) in differing(conn, opts)? {
        if both.contains(&key(&a)) || both.contains(&key(&b)) {
            continue; // both stay: decided
        }
        let p = out.entry(version_key(&a, &b)).or_insert_with(|| VersionPair {
            key: version_key(&a, &b),
            folder: parent(&a.rel).to_string(),
            a_location_id: a.location_id.clone(),
            a_name: name_of(&a.location_id),
            b_location_id: b.location_id.clone(),
            b_name: name_of(&b.location_id),
            ..Default::default()
        });
        p.files += 1;
        p.a_newer += i64::from(a.mtime > b.mtime);
        p.b_newer += i64::from(b.mtime > a.mtime);
        p.asked += i64::from(asked.contains(&key(&a)) || asked.contains(&key(&b)));
        if p.sample.len() < 12 {
            p.sample.push(VersionFile { rel: a.rel.clone(), a_size: a.size, a_mtime: a.mtime, b_size: b.size, b_mtime: b.mtime });
        }
    }
    let mut out: Vec<VersionPair> = out.into_values().collect();
    out.sort_by(|a, b| b.files.cmp(&a.files).then_with(|| a.key.cmp(&b.key)));
    out.truncate(limit);
    Ok(out)
}

/// What the owner wants done with the versions in one folder: keep the
/// "newer" ones, those on "a" or on "b" (the others become erases that wait
/// for approval, each by its own click), or "both". Returns the files.
pub fn decide_versions(conn: &Connection, opts: &DedupOptions, locs: &[Location], pair: &str, keep: &str) -> Result<usize> {
    let name_of = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone()).unwrap_or_else(|| id.to_string());
    let mut out: Vec<NewAction> = Vec::new();
    for (a, b) in differing(conn, opts)?.into_iter().filter(|(a, b)| version_key(a, b) == pair) {
        let (stays, goes) = match keep {
            "a" | "both" => (a, b),
            "b" => (b, a),
            "newer" if a.mtime > b.mtime => (a, b),
            "newer" if b.mtime > a.mtime => (b, a),
            "newer" => continue,
            other => anyhow::bail!("unknown choice '{other}'"),
        };
        out.push(NewAction {
            kind: "delete".into(),
            target_location_id: goes.location_id.clone(),
            target_rel: goes.rel.clone(),
            source_location_id: stays.location_id.clone(),
            source_rel: stays.rel.clone(),
            size: goes.size,
            reason: format!("Another version, not a copy: you keep the one on {}", name_of(&stays.location_id)),
            proof: Proof::Different.as_str().into(),
            ..Default::default()
        });
    }
    db::add_user_actions(conn, &out)?;
    if keep == "both" {
        let mut st = conn.prepare("UPDATE actions SET status = 'rejected', reason = 'Two versions; you keep both', updated_at = ?1 WHERE kind = 'delete' AND target_location_id = ?2 AND target_rel = ?3 AND source_location_id = ?4")?;
        for a in &out {
            st.execute(params![db::now(), a.target_location_id, a.target_rel, a.source_location_id])?;
        }
    }
    Ok(out.len())
}

/// The owner's order of drives and tie-break, for the page.
pub fn keep_rule(conn: &Connection) -> Result<KeepRule> {
    let k = Keep::load(conn)?;
    Ok(KeepRule { order: k.order, newest: k.newest })
}

pub fn set_keep_rule(conn: &Connection, rule: &KeepRule) -> Result<()> {
    keep::set_order(conn, &rule.order, rule.newest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn loc(id: &str, kind: &str) -> Location {
        Location {
            id: id.into(),
            name: id.to_uppercase(),
            kind: kind.into(),
            root_path: format!("X:\\{id}"),
            online: true,
            created_at: db::now(),
            ..Default::default()
        }
    }

    fn seed(c: &Connection, l: &str, rel: &str, size: i64, mtime: i64, hash: Option<&str>) {
        db::upsert_file(c, l, rel, size, mtime, hash, "now").unwrap();
    }

    fn fresh_db(tag: &str) -> Db {
        let dir = std::env::temp_dir().join(format!("vault-backup-lib-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Db::open(&dir).unwrap()
    }

    #[test]
    fn families_follow_extensions() {
        assert_eq!(family("IMG_0001.JPG"), "photos");
        assert_eq!(family("clip.mp4"), "video");
        assert_eq!(family("notes"), "other");
        assert_eq!(family("a.tar.gz"), "archives");
    }

    #[test]
    fn folder_view_merges_drives_and_counts_protection() {
        let dbh = fresh_db("t");
        let c = dbh.conn().unwrap();
        for (id, kind) in [("va", "vault"), ("vb", "vault"), ("cl", "cloud"), ("ph", "device")] {
            db::insert_location(&c, &loc(id, kind)).unwrap();
        }
        seed(&c, "va", "Pictures/2024/a.jpg", 10, 1, Some("h1"));
        seed(&c, "vb", "Pictures/2024/a.jpg", 10, 1, Some("h1")); // same file on two vaults
        seed(&c, "va", "Pictures/2024/b.jpg", 20, 2, None);
        seed(&c, "va", "Documents/t.pdf", 5, 3, Some("h2"));
        seed(&c, "cl", "Documents/t.pdf", 5, 3, None); // cloud copy by path
        seed(&c, "ph", "Pictures/new.jpg", 7, 4, None); // only on the phone
        seed(&c, "ph", "Pictures/2024/a.jpg", 10, 1, None); // the source of a vault file

        let root = folder_view(&c, "", 100).unwrap();
        assert_eq!(root.summary.files, 4);
        assert_eq!(root.summary.on_vault, 3);
        assert_eq!(root.summary.in_cloud, 1);
        assert_eq!(root.summary.only_source, 1);
        assert_eq!(root.summary.bytes, 10 + 20 + 5 + 7);
        let names: Vec<&str> = root.children.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["Documents", "Pictures"]);
        let photos = root.families.iter().find(|f| f.family == "photos").unwrap();
        assert_eq!(photos.files, 3);

        let pics = folder_view(&c, "Pictures", 100).unwrap();
        assert_eq!(pics.children.len(), 2); // 2024/ and new.jpg
        let y = &pics.children[0];
        assert!(y.is_dir);
        assert_eq!(y.files, 2);
        assert_eq!(y.holders.len(), 3, "va, vb and the phone hold files under 2024");

        let deep = folder_view(&c, "Pictures/2024", 100).unwrap();
        let a = deep.children.iter().find(|n| n.name == "a.jpg").unwrap();
        assert_eq!(a.extra_copies, 1, "the other vault's copy counts, the phone's does not");
        assert_eq!(a.hashed, 1);
    }

    fn names(r: &SearchResult) -> Vec<&str> {
        r.rows.iter().map(|n| n.node.path.as_str()).collect()
    }

    #[test]
    fn search_puts_the_best_first_and_sorts_all_of_it() {
        let dbh = fresh_db("s");
        let c = dbh.conn().unwrap();
        for (id, kind) in [("va", "vault"), ("vb", "vault"), ("ph", "device"), ("no", "ignored")] {
            db::insert_location(&c, &loc(id, kind)).unwrap();
        }
        seed(&c, "va", "Love/10.mp3", 1, 1, None);
        seed(&c, "va", "Love/2.mp3", 1, 2, None);
        seed(&c, "va", "Music/Gloves.mp3", 9, 3, None);
        seed(&c, "va", "Videos/Love Song.mp4", 5, 4, Some("h"));
        seed(&c, "vb", "Videos/Love Song.mp4", 5, 4, Some("h"));
        seed(&c, "ph", "videos/love song.mp4", 5, 4, None);
        seed(&c, "no", "Love/left out.mp3", 5, 4, None);
        let all = SearchFilter::default();
        let best = SearchSort::default();
        let r = search(&c, "LOVE", &all, &best, 100).unwrap();
        assert_eq!(names(&r)[1..], ["Music/Gloves.mp3", "Love/2.mp3", "Love/10.mp3"], "then part of a name, then the folder, numbers by value");
        assert!(names(&r)[0].eq_ignore_ascii_case("Videos/Love Song.mp4"));
        assert_eq!((r.total, r.rows[0].node.holders.len(), r.rows[0].node.extra_copies), (4, 3, 1), "one row for a path on three drives");
        assert_eq!((r.rows[0].node.name.len(), r.rows[0].marks.clone()), (13, vec![(7, 11)]), "the name alone; the marks are those of the path");
        assert!(r.instead.is_none());

        // A column sorts everything found, and what is cut off comes after that.
        let by = |col: &str, down| SearchSort { col: col.into(), down };
        let two = |s| names(&search(&c, "love", &all, &s, 2).unwrap()).iter().map(|p| leaf(p).to_lowercase()).collect::<Vec<_>>();
        assert_eq!(two(by("size", true)), ["gloves.mp3", "love song.mp4"]);
        assert_eq!(two(by("mtime", false)), ["10.mp3", "2.mp3"]);
        assert_eq!(two(by("name", false)), ["2.mp3", "10.mp3"]);
        assert_eq!(two(by("name", true)), ["love song.mp4", "gloves.mp3"]);
        assert_eq!(two(by("folder", true))[1], "gloves.mp3");
        assert_eq!(search(&c, "love", &all, &by("size", true), 2).unwrap().total, 4, "all are counted");

        // Filters alone list what they let through.
        let mp3 = SearchFilter { extensions: vec!["mp3".into()], ..Default::default() };
        assert_eq!(names(&search(&c, "", &mp3, &best, 9).unwrap()), ["Love/2.mp3", "Love/10.mp3", "Music/Gloves.mp3"]);
        assert_eq!(names(&search(&c, "-love", &mp3, &best, 9).unwrap()).len(), 0);
        assert_eq!(names(&search(&c, "love", &SearchFilter { location_ids: vec!["ph".into()], ..Default::default() }, &best, 9).unwrap()).len(), 1);
    }

    #[test]
    fn search_shows_the_files_of_this_computer_apart() {
        let dbh = fresh_db("pc");
        let c = dbh.conn().unwrap();
        for (id, kind) in [("va", "vault"), ("pc", "computer")] {
            db::insert_location(&c, &loc(id, kind)).unwrap();
        }
        seed(&c, "va", "Documents/Passport.pdf", 10, 1, Some("h"));
        seed(&c, "pc", "Documents/Passport.pdf", 99, 2, None); // the same path, another file
        seed(&c, "pc", "Downloads/passport scan.pdf", 5, 3, None);
        let best = SearchSort::default();
        let all = search(&c, "passport", &SearchFilter::default(), &best, 9).unwrap();
        assert_eq!(all.rows.iter().map(|r| (r.computer, r.node.bytes, r.node.on_vault)).collect::<Vec<_>>(), [(false, 10, 1), (true, 99, 0), (true, 5, 0)]);
        let drives = search(&c, "passport", &SearchFilter { skip_computer: true, ..Default::default() }, &best, 9).unwrap();
        assert_eq!((drives.total, drives.rows[0].computer), (1, false));
        let pc = search(&c, "passport", &SearchFilter { location_ids: vec!["pc".into()], ..Default::default() }, &best, 9).unwrap();
        assert_eq!(pc.total, 2);

        // Nothing found: a near spelling, with how many it finds under the same filter.
        let r = search(&c, "passaport", &SearchFilter::default(), &best, 9).unwrap();
        let i = r.instead.unwrap();
        assert_eq!((r.total, i.query.as_str(), i.files), (0, "passport", 3));
        assert!(search(&c, "passaport", &SearchFilter { extensions: vec!["jpg".into()], ..Default::default() }, &best, 9).unwrap().instead.is_none());
        assert!(search(&c, "zzzz", &SearchFilter::default(), &best, 9).unwrap().instead.is_none());
    }

    /// Manual: `VB_DB_COPY=<folder with a copy of vault-backup.sqlite> VB_WORDS="a|b" cargo test --release -- --ignored diag_search --nocapture`
    #[test]
    #[ignore]
    fn diag_search_real_copy() {
        let Ok(dir) = std::env::var("VB_DB_COPY") else { return };
        let c = Connection::open_with_flags(std::path::Path::new(&dir).join("vault-backup.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        for q in std::env::var("VB_WORDS").unwrap_or_default().split('|') {
            for (what, sort) in [("best", SearchSort::default()), ("name", SearchSort { col: "name".into(), down: false })] {
                let t = std::time::Instant::now();
                let r = search(&c, q, &SearchFilter::default(), &sort, 1000).unwrap();
                let pc = r.rows.iter().filter(|x| x.computer).count();
                eprintln!("{q:20} {what}: {:6} found, {pc:4} of {} shown on the computer, {:4} ms {:?}", r.total, r.rows.len(), t.elapsed().as_millis(), r.instead);
            }
        }
    }

    #[test]
    fn dedup_pairs_apply_the_keep_rule_and_cluster_by_folder() {
        let dbh = fresh_db("t");
        let c = dbh.conn().unwrap();
        let locs = vec![loc("va", "vault"), loc("vb", "vault")];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        // Within va: two files under Pictures/2024 also under Unprocessed/old.
        seed(&c, "va", "Pictures/2024/a.jpg", 10, 5, Some("h1"));
        seed(&c, "va", "Unprocessed/old/a.jpg", 10, 1, Some("h1"));
        seed(&c, "va", "Pictures/2024/b.jpg", 30, 5, Some("h2"));
        seed(&c, "va", "Unprocessed/old/b.jpg", 30, 1, Some("h2"));
        // Across vaults: same content, Pictures assigned to vb.
        seed(&c, "va", "Pictures/c.jpg", 50, 1, Some("h3"));
        seed(&c, "vb", "Pictures/c.jpg", 50, 1, Some("h3"));
        db::set_folder_vault(&c, "Pictures", Some("vb")).unwrap();

        let within = DedupOptions { scope: "within".into(), ..Default::default() };
        let rep = dedup_pairs(&c, &within, &locs, 100).unwrap();
        assert_eq!(rep.groups, 2);
        assert_eq!(rep.pairs.len(), 1, "two groups, one folder pair");
        let p = &rep.pairs[0];
        assert_eq!(p.keep_folder, "Pictures/2024");
        assert_eq!(p.other_folder, "Unprocessed/old");
        assert_eq!(p.files, 2);
        assert_eq!(p.bytes, 40);
        assert_eq!(rep.total_wasted, 40);

        let vaults = DedupOptions { scope: "vaults".into(), ..Default::default() };
        let rep = dedup_pairs(&c, &vaults, &locs, 100).unwrap();
        assert_eq!(rep.pairs.len(), 1);
        assert_eq!(rep.pairs[0].keep_location_id, "vb", "the assigned vault keeps the file");
        assert_eq!(rep.pairs[0].other_location_id, "va");

        // Asking for the erase creates pending changes that survive a rebuild.
        let pick = DupPick { key: p.key.clone(), files: None, stamp: None };
        let n = dedup_erase(&c, &within, &locs, &[pick]).unwrap();
        assert_eq!(n, 2);
        let acts = db::list_actions(&c, Some("pending"), Some("va"), 100).unwrap();
        assert_eq!(acts.len(), 2);
        assert!(acts.iter().all(|a| a.kind == "delete" && a.source_rel.starts_with("Pictures/2024/")));
        db::replace_pending_actions(&c, &[]).unwrap();
        let acts = db::list_actions(&c, Some("pending"), Some("va"), 100).unwrap();
        assert_eq!(acts.len(), 2, "user-requested erases are kept by the planner");
        let rep = dedup_pairs(&c, &within, &locs, 100).unwrap();
        assert_eq!(rep.pairs[0].proposed, 2);

        // Once the files are gone from the catalog, so are the requests.
        db::delete_file(&c, "va", "Unprocessed/old/a.jpg").unwrap();
        db::delete_file(&c, "va", "Unprocessed/old/b.jpg").unwrap();
        db::replace_pending_actions(&c, &[]).unwrap();
        assert!(db::list_actions(&c, Some("pending"), Some("va"), 100).unwrap().is_empty());
    }

    /// What is filtered out is neither listed nor reached by an erase.
    #[test]
    fn filters_and_picks_limit_what_is_erased() {
        let dbh = fresh_db("t");
        let c = dbh.conn().unwrap();
        let locs = vec![loc("va", "vault"), loc("vb", "vault")];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        let now = chrono::Utc::now().timestamp();
        for (i, (name, size, age)) in [("a.jpg", 10, 1), ("b.PNG", 200, 400), ("c.mp4", 5000, 400), ("d.mp4", 7000, 1)].iter().enumerate() {
            let h = format!("h{i}");
            seed(&c, "va", &format!("Keep/{name}"), *size, 1, Some(&h));
            seed(&c, "va", &format!("Unprocessed/Old/{name}"), *size, now - age * 86_400, Some(&h));
        }
        seed(&c, "vb", "x/one.txt", 60, 1, Some("t"));
        seed(&c, "vb", "x/yy/one.txt", 60, 1, Some("t"));
        let all = DedupOptions { scope: "within".into(), ..Default::default() };
        let with = |filter: SearchFilter| DedupOptions { filter, ..all.clone() };
        let names = |o: &DedupOptions| {
            let rep = dedup_pairs(&c, o, &locs, 100).unwrap();
            let mut n: Vec<String> = rep.pairs.iter().flat_map(|p| dedup_files(&c, o, &p.key, 100).unwrap()).map(|f| leaf(&f.other_rel).to_string()).collect();
            n.sort();
            assert_eq!(rep.total_files, n.len() as i64, "the row and its files agree");
            n
        };
        assert_eq!(names(&all).len(), 5);
        let f = SearchFilter::default;
        assert_eq!(names(&with(SearchFilter { families: vec!["photos".into()], ..f() })), ["a.jpg", "b.PNG"]);
        assert_eq!(names(&with(SearchFilter { extensions: vec!["png".into()], ..f() })), ["b.PNG"]);
        assert_eq!(names(&with(SearchFilter { min_bytes: Some(100), max_bytes: Some(5000), ..f() })), ["b.PNG", "c.mp4"]);
        assert_eq!(names(&with(SearchFilter { modified_days: Some(30), ..f() })), ["a.jpg", "d.mp4"]);
        assert_eq!(names(&with(SearchFilter { older_days: Some(365), location_ids: vec!["va".into()], ..f() })), ["b.PNG", "c.mp4"]);
        assert_eq!(names(&with(SearchFilter { folder: Some("unprocessed\\old".into()), ..f() })).len(), 4);
        assert!(names(&with(SearchFilter { folder: Some("Unproc".into()), ..f() })).is_empty(), "a folder, not the start of its name");
        assert_eq!(names(&DedupOptions { words: "OLD mp4".into(), ..all.clone() }), ["c.mp4", "d.mp4"]);
        assert!(names(&DedupOptions { proof: "likely".into(), ..all.clone() }).is_empty());

        // The types stay on offer while one of them is picked.
        let png = with(SearchFilter { extensions: vec!["png".into()], ..f() });
        let rep = dedup_pairs(&c, &png, &locs, 100).unwrap();
        assert_eq!(rep.types.iter().map(|t| (t.ext.as_str(), t.files)).collect::<Vec<_>>(), [("mp4", 2), ("png", 1), ("txt", 1), ("jpg", 1)]);

        let waiting = || {
            let mut l: Vec<String> = db::list_actions(&c, Some("pending"), None, 100).unwrap().iter().map(|a| leaf(&a.target_rel).to_string()).collect();
            l.sort();
            l
        };
        // The whole row, but only what the filter shows of it.
        let row = |files| DupPick { key: rep.pairs[0].key.clone(), files, stamp: None };
        assert_eq!(dedup_erase(&c, &png, &locs, &[row(None)]).unwrap(), 1);
        assert_eq!(waiting(), ["b.PNG"]);
        // One file of that row and another row together; a filtered-out file is not reached by name either.
        assert_eq!(dedup_erase(&c, &png, &locs, &[row(Some(vec!["Unprocessed/Old/c.mp4".into()]))]).unwrap(), 0);
        let txt = dedup_pairs(&c, &all, &locs, 100).unwrap().pairs.into_iter().find(|p| p.other_location_id == "vb").unwrap();
        let both = [row(Some(vec!["Unprocessed/Old/c.mp4".into(), "Keep/d.mp4".into()])), DupPick { key: txt.key, files: None, stamp: None }];
        assert_eq!(dedup_erase(&c, &all, &locs, &both).unwrap(), 2);
        assert_eq!(waiting(), ["b.PNG", "c.mp4", "one.txt"]);
        // Asked for already, still open, refused.
        assert_eq!(dedup_erase(&c, &all, &locs, &[row(None)]).unwrap(), 2, "only the two that were not waiting yet");
        c.execute("UPDATE actions SET status = 'rejected' WHERE target_rel LIKE '%a.jpg'", []).unwrap();
        c.execute("DELETE FROM actions WHERE target_rel LIKE '%d.mp4'", []).unwrap();
        let state = |s: &str| DedupOptions { state: s.into(), ..all.clone() };
        assert_eq!(names(&state("new")), ["d.mp4"]);
        assert_eq!(names(&state("asked")), ["b.PNG", "c.mp4", "one.txt"]);
        assert_eq!(dedup_erase(&c, &all, &locs, &[row(Some(vec!["Unprocessed/Old/a.jpg".into()]))]).unwrap(), 0, "a refusal stands");
        let kept = dedup_pairs(&c, &state("kept"), &locs, 100).unwrap().pairs;
        assert_eq!((kept.len(), kept[0].files, kept[0].rejected), (1, 0, 1));
        assert_eq!(dedup_files(&c, &state("kept"), &kept[0].key, 100).unwrap().len(), 1);
    }

    /// Counts and times only, on a copy of a real catalog: VB_CATALOG_DIR=<folder>
    /// cargo test real_duplicates -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_duplicates() {
        let Ok(dir) = std::env::var("VB_CATALOG_DIR") else { return };
        let dbh = Db::open(std::path::Path::new(&dir)).unwrap();
        let c = dbh.conn().unwrap();
        let locs = db::list_locations(&c).unwrap();
        for scope in ["within", "vaults"] {
            for families in [vec![], vec!["photos".to_string()]] {
                let o = DedupOptions { scope: scope.into(), filter: SearchFilter { families: families.clone(), ..Default::default() }, ..Default::default() };
                let t = std::time::Instant::now();
                let rep = dedup_pairs(&c, &o, &locs, 1000).unwrap();
                let (listed, t2) = (t.elapsed(), std::time::Instant::now());
                for p in rep.pairs.iter().take(1) {
                    assert_eq!(dedup_files(&c, &o, &p.key, usize::MAX).unwrap().len() as i64, p.files);
                }
                let (one, t3) = (t2.elapsed(), std::time::Instant::now());
                let v = versions(&c, &o, &locs, 300).unwrap().len();
                println!("{scope} {families:?}: {} rows, {} files, {} types, {listed:?}; one row {one:?}; {v} folders of versions {:?}", rep.pairs.len(), rep.total_files, rep.types.len(), t3.elapsed());
            }
        }
    }

    /// Versions follow the filters too, and only what is shown is decided.
    #[test]
    fn a_decision_on_versions_stays_within_the_filters() {
        let dbh = fresh_db("t");
        let c = dbh.conn().unwrap();
        let locs = vec![loc("va", "vault"), loc("vb", "vault")];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        for (rel, h) in [("Docs/a.txt", "1"), ("Docs/b.pdf", "2")] {
            seed(&c, "va", rel, 10, 1, Some(&format!("{h}a")));
            seed(&c, "vb", rel, 20, 2, Some(&format!("{h}b")));
        }
        let o = DedupOptions { scope: "vaults".into(), filter: SearchFilter { extensions: vec!["pdf".into()], ..Default::default() }, ..Default::default() };
        let v = versions(&c, &o, &locs, 100).unwrap();
        assert_eq!((v.len(), v[0].files), (1, 1));
        assert_eq!(decide_versions(&c, &o, &locs, &v[0].key, "newer").unwrap(), 1);
        let acts = db::list_actions(&c, None, None, 100).unwrap();
        assert_eq!(acts.iter().map(|a| a.target_rel.as_str()).collect::<Vec<_>>(), ["Docs/b.pdf"]);
    }

    #[test]
    fn space_report_sums_folders_and_misplaced() {
        let dbh = fresh_db("t");
        let c = dbh.conn().unwrap();
        let locs = vec![loc("va", "vault"), loc("vb", "vault")];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        seed(&c, "va", "Pictures/a.jpg", 10, 1, Some("h1"));
        seed(&c, "va", "Pictures/b.jpg", 10, 1, Some("h1"));
        seed(&c, "va", "Music/s.mp3", 7, 1, None);
        seed(&c, "va", "loose.txt", 1, 1, None);
        db::set_folder_vault(&c, "Music", Some("vb")).unwrap();
        let rep = space_report(&c, &locs).unwrap();
        let va = rep.drives.iter().find(|d| d.location_id == "va").unwrap();
        assert_eq!(va.used_bytes, 28);
        assert_eq!(va.dup_wasted, 10);
        assert_eq!(va.by_folder.iter().find(|f| f.folder == "Other").unwrap().bytes, 1);
        assert_eq!(va.misplaced.len(), 1);
        assert_eq!(va.misplaced[0].folder, "Music");
        assert_eq!(va.misplaced[0].assigned_name, "VB");
    }
}
