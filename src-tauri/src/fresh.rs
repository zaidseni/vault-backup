//! Which drives have been listed by a scan since they were connected. What
//! the catalog says about any other drive is what it held last time, which is
//! enough to plan with and not enough to act on: an approved change starts
//! only when every drive it needs is connected and in this list.

use crate::models::Location;
use std::collections::HashSet;
use std::sync::Mutex;

static CHECKED: Mutex<Option<HashSet<(String, String)>>> = Mutex::new(None);
/// Drives whose running scan has written its list and only compares the ends
/// of files now: that reads and takes nothing back, so copies may start.
static READING: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn with<T, R: Default>(set: &Mutex<Option<HashSet<T>>>, f: impl FnOnce(&mut HashSet<T>) -> R) -> R {
    set.lock().map(|mut s| f(s.get_or_insert_with(HashSet::new))).unwrap_or_default()
}

fn key(l: &Location) -> (String, String) {
    (l.id.clone(), l.root_path.to_lowercase())
}

/// A scan has listed the drive and written its record.
pub fn mark(l: &Location) {
    with(&CHECKED, |s| {
        s.insert(key(l));
    });
}

/// A scan starts: until it has listed the drive, the old list does not count.
pub fn unmark(l: &Location) {
    with(&CHECKED, |s| {
        s.remove(&key(l));
    });
}

/// The drive left, or has just come.
pub fn forget(id: &str) {
    with(&CHECKED, |s| s.retain(|(i, _)| i != id));
}

pub fn is_checked(l: &Location) -> bool {
    with(&CHECKED, |s| s.contains(&key(l)))
}

pub fn set_reading(id: &str, on: bool) {
    with(&READING, |s| {
        if on {
            s.insert(id.to_string());
        } else {
            s.remove(id);
        }
    });
}

pub fn is_reading(id: &str) -> bool {
    with(&READING, |s| s.contains(id))
}

/// The drives as something that acts by itself may see them: one that has
/// not been scanned since it came counts as away.
pub fn only_checked(locs: &[Location]) -> Vec<Location> {
    locs.iter().map(|l| Location { online: l.online && l.checked, ..l.clone() }).collect()
}
