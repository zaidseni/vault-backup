//! The Library: one tree over everything the catalog knows, merged across
//! every drive; metrics per folder; the space report per vault; and
//! duplicates grouped as folder pairs with the keep rule (design v4 §6, §7).

use crate::keep::{self, compare, parent, Copy, Keep, Proof};
use crate::models::*;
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

/// Search by name or folder across every drive; one row per distinct path.
pub fn search(conn: &Connection, query: &str, filter: &SearchFilter, limit: usize) -> Result<Vec<LibNode>> {
    let mut sql = String::from(
        "SELECT f.rel_path, f.location_id, l.kind, f.size, f.mtime, f.hash FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind IN ('vault','staging','device','cloud')",
    );
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    for term in query.split_whitespace() {
        sql.push_str(" AND f.rel_path LIKE ? ESCAPE '\\'");
        args.push(Box::new(format!("%{}%", like_escape(term))));
    }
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
    if let Some(b) = filter.min_bytes {
        sql.push_str(" AND f.size >= ?");
        args.push(Box::new(b));
    }
    if let Some(b) = filter.max_bytes {
        sql.push_str(" AND f.size <= ?");
        args.push(Box::new(b));
    }
    sql.push_str(" ORDER BY f.rel_path");
    let mut st = conn.prepare(&sql)?;
    // The kind is read off the name, so it is checked here; rows are read
    // until enough matched (every copy of a path counts towards the cap).
    let cap = limit * 4;
    let mut rows: Vec<Raw> = Vec::new();
    let mut it = st.query_map(rusqlite::params_from_iter(args.iter().map(|a| a.as_ref())), |r| {
        Ok(Raw { rel: r.get(0)?, location_id: r.get(1)?, kind: r.get(2)?, size: r.get(3)?, mtime: r.get(4)?, hash: r.get(5)? })
    })?;
    while let Some(row) = it.next() {
        let row = row?;
        if !filter.families.is_empty() && !filter.families.iter().any(|f| f == family(leaf(&row.rel))) {
            continue;
        }
        rows.push(row);
        if rows.len() >= cap {
            break;
        }
    }
    let by_path = aggregate(rows);
    let mut nodes: Vec<LibNode> = by_path
        .values()
        .map(|p| {
            let mut n = LibNode { name: p.display.clone(), path: p.display.clone(), is_dir: false, family: family(leaf(&p.display)).into(), ..Default::default() };
            add_path(&mut n, p);
            n
        })
        .collect();
    nodes.sort_by(|a, b| a.path.to_lowercase().cmp(&b.path.to_lowercase()));
    nodes.truncate(limit);
    attach_extra_copies(conn, &mut nodes, &by_path)?;
    Ok(nodes)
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
         WHERE l.kind = 'vault' AND f.size >= ?1 AND (f.hash IN ({}) OR f.fingerprint IN ({}))",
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
         WHERE l.kind = 'vault' AND f.size >= ?1 AND f.rel_path IN (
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

/// Walk every duplicate group on the vaults under `opts`, choose the keeper
/// with the keep rule and report each (keeper, extra copy) pair.
fn dedup_scan(conn: &Connection, opts: &DedupOptions, rule: &Keep, mut visit: impl FnMut(&Copy, &Copy, Proof, bool)) -> Result<i64> {
    let within = opts.scope != "vaults";
    let rejected = rejected_erases(conn)?;
    let mut n_groups = 0;
    for copies in groups(conn, opts.min_size, within)? {
        let Some(at) = rule.choose(&copies) else { continue };
        let keep = &copies[at];
        n_groups += 1;
        for (i, c) in copies.iter().enumerate() {
            if i == at || (!within && c.location_id == keep.location_id) {
                continue; // copies inside the kept vault are a within-drive matter
            }
            let proof = compare(keep, c);
            if proof != Proof::Different {
                visit(keep, c, proof, rejected.contains(&(c.location_id.clone(), c.rel.to_lowercase())));
            }
        }
    }
    Ok(n_groups)
}

fn pair_key(keep: &Copy, other: &Copy) -> String {
    format!("{}|{}|{}|{}", keep.location_id, parent(&keep.rel).to_lowercase(), other.location_id, parent(&other.rel).to_lowercase())
}

fn pair_matches(opts: &DedupOptions, keep: &Copy, other: &Copy) -> bool {
    if let Some(id) = opts.location_id.as_deref().filter(|s| !s.is_empty()) {
        if keep.location_id != id && other.location_id != id {
            return false;
        }
    }
    if let Some(p) = opts.prefix.as_deref().map(|p| norm(p).trim_matches('/').to_lowercase()).filter(|p| !p.is_empty()) {
        let under = |rel: &str| {
            let r = rel.to_lowercase();
            r == p || r.starts_with(&format!("{p}/"))
        };
        if !under(&keep.rel) && !under(&other.rel) {
            return false;
        }
    }
    true
}

/// Duplicate pairs on the vaults, largest first.
pub fn dedup_pairs(conn: &Connection, opts: &DedupOptions, locs: &[Location], limit: usize) -> Result<DupReport> {
    let name_of = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone()).unwrap_or_else(|| id.to_string());
    let mut proposed: HashSet<(String, String)> = HashSet::new();
    let mut pst = conn.prepare("SELECT target_location_id, target_rel FROM actions WHERE kind = 'delete' AND status IN ('pending','scheduled','approved')")?;
    for row in pst.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (l, rel) = row?;
        proposed.insert((l, norm(&rel).to_lowercase()));
    }
    let mut pairs: HashMap<String, DupPair> = HashMap::new();
    let mut total_wasted = 0;
    let rule = Keep::load(conn)?;
    let groups = dedup_scan(conn, opts, &rule, |keep, other, proof, is_rejected| {
        if !pair_matches(opts, keep, other) {
            return;
        }
        let key = pair_key(keep, other);
        let p = pairs.entry(key.clone()).or_insert_with(|| DupPair {
            key,
            keep_location_id: keep.location_id.clone(),
            keep_name: name_of(&keep.location_id),
            keep_folder: parent(&keep.rel).to_string(),
            other_location_id: other.location_id.clone(),
            other_name: name_of(&other.location_id),
            other_folder: parent(&other.rel).to_string(),
            chosen: rule.chosen(keep, other),
            ..Default::default()
        });
        if is_rejected {
            p.rejected += 1;
            return;
        }
        p.files += 1;
        p.bytes += other.size;
        p.likely += i64::from(proof == Proof::Likely);
        total_wasted += other.size;
        if proposed.contains(&(other.location_id.clone(), other.rel.to_lowercase())) {
            p.proposed += 1;
        }
        if p.sample.len() < 12 {
            p.sample.push(DupSample { keep_rel: keep.rel.clone(), other_rel: other.rel.clone(), size: other.size, keep_mtime: keep.mtime, other_mtime: other.mtime, proof: proof.as_str().into() });
        }
    })?;
    let mut pairs: Vec<DupPair> = pairs.into_values().filter(|p| p.files > 0 || p.rejected > 0).collect();
    pairs.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| b.files.cmp(&a.files)));
    let truncated = pairs.len() > limit;
    pairs.truncate(limit);
    let likely = db::likely_duplicates(conn)?;
    let here = |id: &str| locs.iter().any(|l| l.id == id && l.online);
    let (mut likely_here, mut likely_here_bytes) = (0, 0);
    for (id, _, size, _) in &likely {
        if here(id) {
            likely_here += 1;
            likely_here_bytes += size;
        }
    }
    Ok(DupReport { pairs, groups, total_wasted, likely: likely.len() as i64, likely_here, likely_here_bytes, truncated })
}

/// Ask for the extra copies of one pair to be erased: pending changes with
/// the keeper recorded, which the Pending page approves and applies, and
/// which land in the drive's trash like every other erase.
pub fn dedup_erase(conn: &Connection, opts: &DedupOptions, locs: &[Location], key: &str) -> Result<usize> {
    let name_of = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone()).unwrap_or_else(|| id.to_string());
    let mut out: Vec<NewAction> = Vec::new();
    dedup_scan(conn, opts, &Keep::load(conn)?, |keep, other, proof, is_rejected| {
        if is_rejected || pair_key(keep, other) != key {
            return;
        }
        let reason = if proof == Proof::Likely {
            format!("Likely the same as {} on {}; both are read in full before this one is erased", keep.rel, name_of(&keep.location_id))
        } else if keep.location_id == other.location_id {
            format!("Same content as {} on this drive (asked from the Library)", keep.rel)
        } else {
            format!("Same content as {}: {} (asked from the Library)", name_of(&keep.location_id), keep.rel)
        };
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
    if out.is_empty() {
        return Ok(0);
    }
    db::add_user_actions(conn, &out)
}

// ------------------------------------------------------ different versions

/// Two files at one path that are known to differ, `a` on the drive that
/// comes first by id.
fn differing(conn: &Connection, min_size: i64) -> Result<Vec<(Copy, Copy)>> {
    let mut out = Vec::new();
    for mut list in same_paths(conn, min_size)? {
        list.sort_by(|a, b| a.location_id.cmp(&b.location_id));
        for i in 0..list.len() {
            for j in i + 1..list.len() {
                if compare(&list[i], &list[j]) == Proof::Different {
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
    for (a, b) in differing(conn, opts.min_size)? {
        if !pair_matches(opts, &a, &b) || both.contains(&key(&a)) || both.contains(&key(&b)) {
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
    for (a, b) in differing(conn, opts.min_size)?.into_iter().filter(|(a, b)| version_key(a, b) == pair) {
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
        let n = dedup_erase(&c, &within, &locs, &p.key).unwrap();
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
