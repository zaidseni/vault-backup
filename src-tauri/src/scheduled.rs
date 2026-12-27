//! The Scheduled page: every change the owner has decided and that is not done
//! yet, by what it waits for, and the ones a scan took back because a file is
//! not what it was. Each can be taken off again, and that can be undone.

use crate::db;
use crate::keep::{Copy, Keep};
use crate::keep_on::load;
use crate::models::*;
use crate::ready;
use anyhow::{bail, Result};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

/// What a decided change still needs, by its id; empty when it can start.
fn needs(c: &Connection, locs: &[Location], status: &str) -> Result<HashMap<i64, String>> {
    let now = db::now();
    let mut st = c.prepare("SELECT id, target_location_id, source_location_id, due_at FROM actions WHERE status = ?1")?;
    let rows = st.query_map(params![status], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)))?;
    let mut known: HashMap<(String, String), String> = HashMap::new();
    let mut out = HashMap::new();
    for row in rows {
        let (id, target, source, due) = row?;
        let need = known.entry((target, source)).or_insert_with_key(|(t, s)| ready::missing(locs, &[t, s]).join(" and "));
        let day = due.filter(|d| *d > now).map(|d| format!("its day, {}", d.get(..10).unwrap_or(&d)));
        out.insert(id, if need.is_empty() { day.unwrap_or_default() } else { need.clone() });
    }
    Ok(out)
}

/// A row, split where its files wait for different things.
fn split(f: ReviewFolder, by: &HashMap<i64, String>) -> Vec<(String, ReviewFolder)> {
    let mut parts: BTreeMap<String, Vec<ReviewFile>> = BTreeMap::new();
    let ReviewFolder { files, .. } = &f;
    for x in files {
        // One decision may be several erases: it waits for all they need.
        let mut need: Vec<&str> = [x.id].iter().chain(&x.more).filter_map(|id| by.get(id)).map(String::as_str).filter(|n| !n.is_empty()).collect();
        need.sort_unstable();
        need.dedup();
        parts.entry(need.join(" and ")).or_default().push(x.clone());
    }
    let whole = parts.len() == 1;
    parts
        .into_iter()
        .map(|(need, files)| {
            let part = ReviewFolder { key: format!("{need}|{}", f.key), bytes: files.iter().map(|x| x.size).sum(), whole: f.whole && whole, same: f.same && whole, files, ..f.clone() };
            (need, part)
        })
        .collect()
}

pub fn view(c: &Connection, locs: &[Location]) -> Result<ScheduledView> {
    let mut groups: Vec<ScheduledGroup> = Vec::new();
    for (status, by_itself) in [("approved", false), ("scheduled", true)] {
        let by = needs(c, locs, status)?;
        if by.is_empty() {
            continue;
        }
        for f in crate::review::folders(c, Some(status))? {
            for (waits_for, f) in split(f, &by) {
                let at = groups.iter().position(|g| g.by_itself == by_itself && g.waits_for == waits_for).unwrap_or_else(|| {
                    groups.push(ScheduledGroup { waits_for, by_itself, ..Default::default() });
                    groups.len() - 1
                });
                let g = &mut groups[at];
                g.files += f.files.len() as i64;
                g.bytes += f.bytes;
                g.folders.push(f);
            }
        }
    }
    // What can start comes first, then what waits, then what runs by itself.
    groups.sort_by(|a, b| (a.by_itself, !a.waits_for.is_empty(), -a.bytes, &a.waits_for).cmp(&(b.by_itself, !b.waits_for.is_empty(), -b.bytes, &b.waits_for)));
    Ok(ScheduledView { groups, trouble: crate::review::folders(c, Some(db::TROUBLE))? })
}

/// Changes taken off, exactly as they were.
struct Off {
    token: i64,
    columns: Vec<String>,
    rows: Vec<Row>,
}

struct Row {
    was: Vec<Value>,
    /// What it was left as; none when it was forgotten.
    left: Option<&'static str>,
}

/// The last few, so that a second one does not end the undo of the first.
static LAST: Mutex<Vec<Off>> = Mutex::new(Vec::new());
const UNDOS: usize = 20;

/// Take these off the schedule; no file is touched. What the owner asked for
/// is forgotten; what the app had proposed is a proposal again under Back up;
/// what a routine would do by itself is not done for these files.
pub fn cancel(c: &Connection, ids: &[i64]) -> Result<Cancelled> {
    // What a routine approved by itself it would approve again.
    let alone: HashSet<String> = crate::routines::list_raw(c)?.into_iter().filter(|r| !r.ask_first).map(|r| r.id).collect();
    let tx = c.unchecked_transaction()?;
    let mut out = Cancelled::default();
    let mut off = Off { token: chrono::Utc::now().timestamp_micros(), columns: Vec::new(), rows: Vec::new() };
    {
        let mut find = tx.prepare("SELECT * FROM actions WHERE id = ?1 AND (status IN ('approved', 'scheduled', 'failed', 'void') OR (status = 'pending' AND fault IS NOT NULL))")?;
        off.columns = find.column_names().iter().map(|s| s.to_string()).collect();
        let n = off.columns.len();
        let col = |name: &str| off.columns.iter().position(|x| x == name).unwrap_or(0);
        let (status, stamp, routine) = (col("status"), col("seen_stamp"), col("routine_id"));
        let mut forget = tx.prepare("DELETE FROM actions WHERE id = ?1")?;
        let mut set = tx.prepare("UPDATE actions SET status = ?2, fault = NULL, note = NULL, updated_at = ?3 WHERE id = ?1")?;
        for id in ids {
            let Some(row) = find.query_row(params![id], |r| (0..n).map(|i| r.get::<_, Value>(i)).collect::<rusqlite::Result<Vec<_>>>()).optional()? else { continue };
            let is = |at: usize, what: &str| matches!(&row[at], Value::Text(t) if t == what);
            let by_itself = matches!(&row[routine], Value::Text(r) if alone.contains(r));
            let left = if by_itself || is(status, "scheduled") {
                Some("rejected")
            } else if is(status, "void") || is(stamp, "user") {
                None
            } else {
                Some("pending")
            };
            match left {
                Some(to) => set.execute(params![id, to, db::now()])?,
                None => forget.execute(params![id])?,
            };
            out.proposed += i64::from(left == Some("pending"));
            out.changes += 1;
            off.rows.push(Row { was: row, left });
        }
    }
    tx.commit()?;
    out.token = off.token;
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.len() == UNDOS {
        last.remove(0);
    }
    last.push(off);
    Ok(out)
}

/// Did the owner say since that this one stays? (`stays`: the other copy.)
fn is_kept(rule: &Keep, goes: &Copy, stays: Option<&Copy>) -> bool {
    rule.left(goes) || rule.held(goes).is_some() || stays.is_some_and(|s| rule.left(s) || rule.held(s).is_some() || rule.both(s, goes) || rule.chosen(goes, s))
}

/// Put back what was taken off, with what the files were when it was
/// decided. One the owner decided otherwise about since stays off.
pub fn undo(c: &Connection, token: i64) -> Result<usize> {
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let Some(nth) = last.iter().position(|o| o.token == token) else { bail!("This can no longer be undone.") };
    let off = &last[nth];
    let at = |name: &str| off.columns.iter().position(|x| x == name).unwrap_or(0);
    let spot = ["target_location_id", "target_rel", "source_location_id", "source_rel"].map(at);
    let tx = c.unchecked_transaction()?;
    let mut n = 0;
    {
        // The file that goes was kept for another one meanwhile, or the one
        // that stays is to go.
        let mut against = tx.prepare(
            "SELECT 1 FROM actions WHERE ?5 = 'delete' AND kind = 'delete' AND status IN ('approved', 'scheduled') AND id <> ?6
             AND ((target_location_id = ?3 AND target_rel = ?4 COLLATE NOCASE) OR (source_location_id = ?1 AND source_rel = ?2 COLLATE NOCASE)) LIMIT 1",
        )?;
        let marks = vec!["?"; off.columns.len()].join(", ");
        let mut put = tx.prepare(&format!("INSERT OR REPLACE INTO actions({}) VALUES({marks})", off.columns.join(", ")))?;
        let mut now = tx.prepare("SELECT id, status FROM actions WHERE id = ?1 OR (kind = ?2 AND target_location_id = ?3 AND target_rel = ?4 COLLATE NOCASE AND source_location_id = ?5)")?;
        let rule = Keep::load(&tx)?;
        let text = |v: &Value| if let Value::Text(t) = v { t.clone() } else { String::new() };
        for Row { was: row, left } in &off.rows {
            let [t, tr, s, sr] = spot.map(|i| &row[i]);
            let id = &row[at("id")];
            let since = now
                .query_map(params![id, row[at("kind")], t, tr, s], |r| Ok((r.get::<_, Value>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            // As it was left, or no more than a proposal.
            if since.iter().any(|(i, status)| status != "pending" && !(i == id && Some(status.as_str()) == *left)) {
                continue;
            }
            if text(&row[at("kind")]) == "delete" {
                let goes = load(&tx, &text(t), &text(tr))?;
                let stays = load(&tx, &text(s), &text(sr))?.filter(|_| (s, sr) != (t, tr));
                if goes.is_some_and(|g| is_kept(&rule, &g, stays.as_ref())) {
                    continue;
                }
            }
            if against.exists(params![t, tr, s, sr, row[at("kind")], row[at("id")]])? {
                continue;
            }
            n += put.execute(params_from_iter(row))?;
        }
    }
    tx.commit()?;
    last.remove(nth);
    // A drive may have been scanned in between.
    crate::approvals::recheck(c)?;
    Ok(n)
}

/// Those of these changes that are decided and can start.
pub fn ready(c: &Connection, ids: &[i64]) -> Result<Vec<Action>> {
    let mut out = Vec::new();
    for id in ids {
        out.extend(db::get_action(c, *id)?.filter(|a| a.status == "approved"));
    }
    Ok(out)
}
