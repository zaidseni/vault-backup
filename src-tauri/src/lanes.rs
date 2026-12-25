//! Whose turn it is on a disk. A spinning disk that serves two copies at
//! once spends its time moving the head and is slower than one after the
//! other, so it gets one piece of work at a time; flash takes a few. Copies
//! go before scans, and a scan's checksums give their place up when a copy
//! comes, and take it back afterwards.
//!
//! Work asks for all the disks it needs in one go and never holds one while
//! it waits for another, so nothing can wait in a circle.

use crate::health::physical_disks;
use crate::models::PhysicalDisk;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// In order: what stands later here goes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// Checksums and the ends of files: gives way at any moment.
    Read,
    /// A scan listing files. Short, and not interrupted: its picture of the
    /// drive would be out of date.
    Look,
    Copy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lane {
    key: String,
    room: usize,
    /// The drive letter this work knows the disk by, to say what is busy.
    mount: String,
}

/// Work flash does side by side.
const FLASH_ROOM: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Paused: takes no place and nobody waits for it.
    Resting,
    Waiting,
    Going,
}

struct Entry {
    id: u64,
    kind: Kind,
    lanes: Vec<Lane>,
    state: State,
}

struct Road {
    next: u64,
    all: Vec<Entry>,
}

static ROAD: Mutex<Road> = Mutex::new(Road { next: 0, all: Vec::new() });

fn road() -> std::sync::MutexGuard<'static, Road> {
    ROAD.lock().unwrap_or_else(|e| e.into_inner())
}

impl Road {
    /// Work going on in this lane, `me` left out.
    fn going(&self, key: &str, me: u64) -> usize {
        self.all.iter().filter(|e| e.id != me && e.state == State::Going && e.lanes.iter().any(|l| l.key == key)).count()
    }

    fn free(&self, e: &Entry) -> bool {
        e.lanes.iter().all(|l| self.going(&l.key, e.id) < l.room)
    }

    /// The first lane `me` cannot have yet. Work that stands before it and
    /// could go this moment is let through first.
    fn busy(&self, me: &Entry) -> Option<Lane> {
        me.lanes
            .iter()
            .find(|l| {
                let before = self
                    .all
                    .iter()
                    .filter(|e| e.id != me.id && e.state == State::Waiting && (e.kind > me.kind || (e.kind == me.kind && e.id < me.id)))
                    .filter(|e| e.lanes.iter().any(|x| x.key == l.key) && self.free(e))
                    .count();
                self.going(&l.key, me.id) + before >= l.room
            })
            .cloned()
    }
}

/// A place in the queue, given back when dropped.
pub struct Turn {
    id: u64,
}

impl Turn {
    /// Get in line. Nobody waits for it before the first `take`.
    pub fn ask(kind: Kind, lanes: Vec<Lane>) -> Turn {
        let mut r = road();
        r.next += 1;
        let id = r.next;
        r.all.push(Entry { id, kind, lanes, state: State::Resting });
        Turn { id }
    }

    /// Go if the way is free; otherwise the drive letter that is busy (empty
    /// when it is not about one drive).
    pub fn take(&self) -> Result<(), String> {
        let mut r = road();
        let Some(i) = r.all.iter().position(|e| e.id == self.id) else { return Ok(()) };
        if r.all[i].state == State::Going {
            return Ok(());
        }
        r.all[i].state = State::Waiting;
        match r.busy(&r.all[i]) {
            Some(l) => Err(l.mount),
            None => {
                r.all[i].state = State::Going;
                Ok(())
            }
        }
    }

    fn set(&self, state: State) {
        if let Some(e) = road().all.iter_mut().find(|e| e.id == self.id) {
            e.state = state;
        }
    }

    /// Paused: others may go meanwhile.
    pub fn rest(&self) {
        self.set(State::Resting);
    }

    /// Does work that goes first wait for a disk this one holds?
    pub fn wanted(&self) -> bool {
        let r = road();
        let Some(me) = r.all.iter().find(|e| e.id == self.id && e.state == State::Going) else { return false };
        r.all
            .iter()
            .filter(|e| e.state == State::Waiting && e.kind > me.kind)
            .any(|e| e.lanes.iter().any(|l| me.lanes.iter().any(|m| m.key == l.key) && r.going(&l.key, e.id) >= l.room))
    }

    /// Wait for the way to be free. `paused` and `cancel` are watched, and
    /// `tell` hears twice a second what is busy (`None`: paused). False when
    /// it was cancelled.
    pub fn wait(&self, cancel: &AtomicBool, paused: &dyn Fn() -> bool, tell: &mut dyn FnMut(Option<&str>)) -> bool {
        let mut n = 0u32;
        loop {
            if cancel.load(Ordering::Relaxed) {
                self.rest();
                return false;
            }
            let busy = if paused() {
                self.rest();
                None
            } else {
                match self.take() {
                    Ok(()) => return true,
                    Err(m) => Some(m),
                }
            };
            if n % 5 == 0 {
                tell(busy.as_deref());
            }
            n = n.wrapping_add(1);
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Do `work` while it is this one's turn. It gets a flag to stand still by:
/// up while it is paused, when others may use the disks, and until the way is
/// free again after that. The turn has to be taken already.
pub fn while_going<R>(turn: &Turn, pause: &AtomicBool, work: impl FnOnce(&AtomicBool) -> R) -> R {
    /// Ends the watch, also when `work` panics.
    struct Done<'a>(&'a AtomicBool, std::thread::Thread);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
            self.1.unpark();
        }
    }
    let (closed, done) = (AtomicBool::new(pause.load(Ordering::Relaxed)), AtomicBool::new(false));
    std::thread::scope(|s| {
        let watch = s.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if pause.load(Ordering::Relaxed) {
                    closed.store(true, Ordering::Relaxed);
                    turn.rest();
                } else {
                    closed.store(turn.take().is_err(), Ordering::Relaxed);
                }
                std::thread::park_timeout(Duration::from_millis(50));
            }
        });
        let _done = Done(&done, watch.thread().clone());
        work(&closed)
    })
}

impl Drop for Turn {
    fn drop(&mut self) {
        road().all.retain(|e| e.id != self.id);
    }
}

/// Flash answers from anywhere at the same speed. A disk whose kind Windows
/// does not know is treated as a spinning one, which is safe for both.
fn is_flash(d: &PhysicalDisk) -> bool {
    let (media, bus) = (d.media.to_ascii_uppercase(), d.bus.to_ascii_uppercase());
    media.contains("SSD") || media.contains("NVME") || bus.contains("NVME")
}

/// The letter of a path (`E:\`), also in its long form (`\\?\E:\`).
fn mount(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut c = s.chars();
    match (c.next(), c.next()) {
        (Some(l), Some(':')) if l.is_ascii_alphabetic() => Some(format!("{}:\\", l.to_ascii_uppercase())),
        _ => None,
    }
}

/// The disks behind these paths, each once: two letters can be one disk. A
/// place that is not a disk here (a network share) has no queue.
fn lanes_in(disks: &[PhysicalDisk], mounts: &[String]) -> Vec<Lane> {
    let mut out: Vec<Lane> = Vec::new();
    for m in mounts {
        if let Some(d) = crate::health::disk_at(disks, m) {
            let key = format!("disk {}", d.number);
            if !out.iter().any(|l| l.key == key) {
                out.push(Lane { key, room: if is_flash(d) { FLASH_ROOM } else { 1 }, mount: m.clone() });
            }
        }
    }
    out
}

fn mounts<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in paths.into_iter().filter_map(mount) {
        if !out.contains(&m) {
            out.push(m);
        }
    }
    out
}

/// Tests run side by side on one disk and must not wait for each other.
#[cfg(test)]
fn disks() -> Vec<PhysicalDisk> {
    let _ = physical_disks;
    Vec::new()
}
#[cfg(not(test))]
fn disks() -> Vec<PhysicalDisk> {
    physical_disks()
}

pub fn of<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<Lane> {
    lanes_in(&disks(), &mounts(paths))
}

/// One drive at a time is read flat out: several USB drives at once are no
/// faster and have been seen to reset the whole bus.
pub fn reading() -> Lane {
    Lane { key: "reading".into(), room: 1, mount: String::new() }
}

#[cfg(test)]
pub fn named(key: &str, room: usize) -> Lane {
    Lane { key: key.into(), room, mount: format!("{key}:\\") }
}

/// Is any of these a spinning disk?
pub fn spins(lanes: &[Lane]) -> bool {
    lanes.iter().any(|l| l.room == 1 && !l.mount.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::named as lane;

    #[test]
    fn paused_work_lets_others_go_and_waits_for_its_turn_again() {
        let me = Turn::ask(Kind::Copy, vec![named("paused disk", 1)]);
        let other = Turn::ask(Kind::Copy, vec![named("paused disk", 1)]);
        me.take().unwrap();
        assert!(other.take().is_err());
        let pause = AtomicBool::new(false);
        let until = |ok: &dyn Fn() -> bool| (0..100).any(|_| { std::thread::sleep(Duration::from_millis(20)); ok() });
        while_going(&me, &pause, |closed| {
            pause.store(true, Ordering::Relaxed);
            assert!(until(&|| closed.load(Ordering::Relaxed) && other.take().is_ok()), "the way is free while it is paused");
            pause.store(false, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(200));
            assert!(closed.load(Ordering::Relaxed), "it stands still while the other goes");
            other.rest();
            assert!(until(&|| !closed.load(Ordering::Relaxed)), "and goes on after it");
        });
    }

    #[test]
    fn a_spinning_disk_takes_one_copy_and_flash_a_few() {
        let a = Turn::ask(Kind::Copy, vec![lane("t1hdd", 1), lane("t1ssd", 3)]);
        let b = Turn::ask(Kind::Copy, vec![lane("t1ssd", 3), lane("t1hdd", 1)]);
        let c = Turn::ask(Kind::Copy, vec![lane("t1ssd", 3)]);
        assert_eq!(a.take(), Ok(()));
        assert_eq!(b.take(), Err("t1hdd:\\".into()));
        assert_eq!(c.take(), Ok(()), "b holds nothing while it waits");
        drop(a);
        assert_eq!(b.take(), Ok(()));
    }

    #[test]
    fn checksums_give_way_to_a_copy_and_a_listing_does_not() {
        let read = Turn::ask(Kind::Read, vec![lane("t2", 1)]);
        assert_eq!(read.take(), Ok(()));
        assert!(!read.wanted());
        let later = Turn::ask(Kind::Read, vec![lane("t2", 1)]);
        assert!(later.take().is_err() && !read.wanted(), "one scan does not push another away");
        let copy = Turn::ask(Kind::Copy, vec![lane("t2", 1)]);
        assert!(copy.take().is_err() && read.wanted());
        // The scan steps aside and asks again at once: the copy is first.
        read.rest();
        assert!(read.take().is_err());
        assert_eq!(copy.take(), Ok(()));
        drop(copy);
        assert!(later.take().is_err(), "the one that was there first goes on");
        assert_eq!(read.take(), Ok(()));
    }

    #[test]
    fn a_paused_copy_lets_the_next_one_go() {
        let a = Turn::ask(Kind::Copy, vec![lane("t3", 1)]);
        let b = Turn::ask(Kind::Copy, vec![lane("t3", 1)]);
        assert_eq!(a.take(), Ok(()));
        assert!(b.take().is_err());
        a.rest();
        assert_eq!(b.take(), Ok(()));
        assert!(a.take().is_err(), "resumed, it waits like any other");
        let cancel = AtomicBool::new(true);
        assert!(!a.wait(&cancel, &|| false, &mut |_| {}));
    }

    #[test]
    fn two_letters_on_one_disk_are_one_place() {
        let d = |m: &str, number, media: &str, bus: &str| PhysicalDisk { mount_point: m.into(), number, media: media.into(), bus: bus.into(), ..Default::default() };
        let disks = [d("C:\\", 0, "SSD", "NVMe"), d("E:\\", 1, "Unspecified", "USB"), d("F:\\", 1, "Unspecified", "USB"), d("G:\\", 2, "SSD", "USB")];
        let l = lanes_in(&disks, &mounts([Path::new("e:\\a\\b"), Path::new("F:\\"), Path::new(r"\\?\C:\x"), Path::new(r"\\server\share\x")]));
        assert_eq!(l.iter().map(|l| (l.key.as_str(), l.room, l.mount.as_str())).collect::<Vec<_>>(), [("disk 1", 1, "E:\\"), ("disk 0", 3, "C:\\")]);
        assert!(spins(&l) && !spins(&lanes_in(&disks, &["G:\\".into(), "C:\\".into()])));
    }
}
