//! What Home and the map draw (docs/DESIGN-v10-map.md): how much of each kind
//! is safe, what came to the vaults week by week, and the way of the files
//! that wait. Read from the record only.

use crate::folders::{self, Stand};
use crate::models::*;
use crate::{library, roles};
use anyhow::Result;
use rusqlite::Connection;
use std::collections::HashMap;

const WEEKS: i64 = 12;

pub fn view(c: &Connection) -> Result<Board> {
    let mut out = Board::default();
    let mut kinds: HashMap<&str, BoardKind> = HashMap::new();
    // A file with a new name on the vault is one file.
    for e in folders::load(c, "")?.into_iter().filter(|e| !e.elsewhere) {
        let family = library::family(e.rel.rsplit('/').next().unwrap_or(&e.rel));
        let k = kinds.entry(family).or_insert_with(|| BoardKind { key: family.into(), ..Default::default() });
        let part = match e.stand {
            Stand::Safe if e.damaged => &mut k.open,
            Stand::Safe => &mut k.safe,
            Stand::Going => &mut k.waiting,
            Stand::New | Stand::Changed | Stand::Older => &mut k.open,
            Stand::Here => &mut k.here,
        };
        part.files += 1;
        part.bytes += e.size;
    }
    out.kinds = library::FAMILIES.iter().filter_map(|f| kinds.remove(f)).collect();
    out.weeks = weeks(c, chrono::Utc::now())?;
    // Before the drives are asked for: a file waits once for each vault it
    // goes to, and is one line of the map each time.
    out.flows = c
        .prepare(
            "SELECT a.source_location_id, a.routine_id, a.target_location_id, COUNT(*), COALESCE(SUM(a.size), 0), SUM(a.status = 'approved') FROM actions a
             JOIN locations t ON t.id = a.target_location_id
             WHERE a.status IN ('pending', 'approved', 'scheduled') AND a.kind IN ('copy', 'replace', 'conflict') AND a.source_location_id <> '' GROUP BY 1, 2, 3",
        )?
        .query_map([], |r| Ok(BoardFlow { from: r.get(0)?, routine_id: r.get(1)?, to: r.get(2)?, files: r.get(3)?, bytes: r.get(4)?, approved: r.get(5)? }))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(out)
}

/// The last twelve weeks, oldest first; the last one ends now.
fn weeks(c: &Connection, now: chrono::DateTime<chrono::Utc>) -> Result<Vec<BoardWeek>> {
    let start = |i: i64| now - chrono::Duration::weeks(WEEKS - i);
    let text = |t: chrono::DateTime<chrono::Utc>| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut out: Vec<BoardWeek> = (0..WEEKS).map(|i| BoardWeek { from: text(start(i)), ..Default::default() }).collect();
    let mut st = c.prepare(
        "SELECT ch.at, ch.size FROM changes ch JOIN locations l ON l.id = ch.location_id
         WHERE ch.kind IN ('copy', 'replace') AND ch.undone_at IS NULL AND l.kind = ?1 AND ch.at >= ?2",
    )?;
    let mut rows = st.query([roles::VAULT, &text(start(0))])?;
    while let Some(r) = rows.next()? {
        let Ok(at) = chrono::DateTime::parse_from_rfc3339(&r.get::<_, String>(0)?) else { continue };
        let i = ((at.with_timezone(&chrono::Utc) - start(0)).num_days() / 7).clamp(0, WEEKS - 1) as usize;
        out[i].files += 1;
        out[i].bytes += r.get::<_, i64>(1)?;
    }
    Ok(out)
}
