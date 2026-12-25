//! How far a piece of work is and how fast it goes: one meter for copies,
//! backups and scans, so they all report the same way.

use crate::models::JobProgress;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The speed shown is that of the last seconds, the time left goes by the
/// last minute: one should follow the drive, the other should not jump.
const SHOWN: Duration = Duration::from_secs(4);
const STEADY: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
pub struct Speed {
    seen: VecDeque<(Instant, i64)>,
}

impl Speed {
    /// Note that `total` bytes are done by now.
    pub fn note(&mut self, total: i64) {
        self.note_at(Instant::now(), total);
    }

    fn note_at(&mut self, now: Instant, total: i64) {
        // Work taken back (a file starts over) starts the count over.
        if self.seen.back().is_some_and(|(_, t)| *t > total) {
            self.seen.clear();
        }
        // Many small files report many times a second: a few points do.
        if self.seen.len() >= 2 && now.duration_since(self.seen[self.seen.len() - 2].0) < Duration::from_millis(200) {
            self.seen.pop_back();
        }
        self.seen.push_back((now, total));
        while self.seen.len() > 2 && now.duration_since(self.seen[1].0) > STEADY {
            self.seen.pop_front();
        }
    }

    /// Paused or waiting: that time says nothing about the drive.
    pub fn reset(&mut self) {
        self.seen.clear();
    }

    fn over(&self, window: Duration) -> Option<f64> {
        let (now, total) = *self.seen.back()?;
        let (at, was) = *self.seen.iter().find(|(at, _)| now.duration_since(*at) <= window)?;
        let secs = now.duration_since(at).as_secs_f64();
        (secs >= 0.5).then(|| (total - was) as f64 / secs)
    }

    /// Bytes per second now; 0 until known.
    pub fn rate(&self) -> i64 {
        self.over(SHOWN).unwrap_or(0.0).round() as i64
    }

    /// Seconds for `left` more bytes, once there is something to go by.
    pub fn eta(&self, left: i64) -> Option<i64> {
        let (first, last) = (self.seen.front()?.0, self.seen.back()?.0);
        let rate = self.over(STEADY)?;
        (last.duration_since(first) >= Duration::from_secs(3) && rate >= 1.0).then(|| (left.max(0) as f64 / rate) as i64)
    }
}

/// Why nothing moves.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Hold {
    #[default]
    No,
    /// Other work has the drive with this letter (empty: any drive).
    Busy(String),
    /// The drive with this letter stopped answering or was pulled.
    Gone(String),
    /// Going, but not a byte has moved for a while.
    Quiet,
}

#[derive(Debug, Default)]
struct Now {
    id: u64,
    name: String,
    size: i64,
    done: i64,
    checking: bool,
}

/// Filled by the threads that copy, read by the one that reports.
#[derive(Default)]
pub struct Meter {
    pub copied: AtomicI64,
    /// Bytes read back from the disk, of `to_check`.
    pub checked: AtomicI64,
    pub to_check: AtomicI64,
    /// Bytes of files that were given up: no longer to do.
    pub dropped: AtomicI64,
    now: Mutex<Now>,
    hold: Mutex<Hold>,
    speed: Mutex<Speed>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Meter {
    /// A file is started; with several at once the last one is shown.
    pub fn start(&self, id: u64, name: &str, size: i64) {
        *lock(&self.now) = Now { id, name: name.to_string(), size, done: 0, checking: false };
    }

    pub fn moved(&self, id: u64, bytes: i64) {
        self.copied.fetch_add(bytes, Ordering::Relaxed);
        self.step(id, bytes, false);
    }

    pub fn read_back(&self, id: u64, bytes: i64) {
        self.checked.fetch_add(bytes, Ordering::Relaxed);
        self.step(id, bytes, true);
    }

    fn step(&self, id: u64, bytes: i64, checking: bool) {
        let mut n = lock(&self.now);
        if n.id == id {
            if n.checking != checking {
                n.checking = checking;
                n.done = 0;
            }
            n.done += bytes;
        }
    }

    pub fn work(&self) -> i64 {
        self.copied.load(Ordering::Relaxed) + self.checked.load(Ordering::Relaxed)
    }

    pub fn hold(&self, h: Hold) {
        let mut now = lock(&self.hold);
        if *now != h {
            if h != Hold::Quiet {
                lock(&self.speed).reset();
            }
            *now = h;
        }
    }

    /// Bring a report up to date. `base` is what was done before the copies.
    pub fn fill(&self, prog: &mut JobProgress, base: i64, paused: bool) {
        let (copied, checked) = (self.copied.load(Ordering::Relaxed), self.checked.load(Ordering::Relaxed));
        let dropped = self.dropped.load(Ordering::Relaxed);
        prog.bytes_done = base + copied;
        prog.work_done = base + copied + checked + dropped;
        prog.work_total = (prog.bytes_total + self.to_check.load(Ordering::Relaxed)).max(prog.work_done);
        let hold = lock(&self.hold).clone();
        let mut speed = lock(&self.speed);
        if paused || matches!(hold, Hold::Busy(_) | Hold::Gone(_)) {
            speed.reset();
        } else {
            speed.note(copied + checked);
        }
        prog.rate = speed.rate();
        prog.eta_secs = speed.eta(prog.work_total - prog.work_done);
        let n = lock(&self.now);
        prog.current.clone_from(&n.name);
        prog.current_size = n.size;
        prog.current_done = n.done.min(n.size);
        (prog.step, prog.drive) = match hold {
            Hold::Busy(d) => ("busy".into(), d),
            Hold::Gone(d) => ("gone".into(), d),
            Hold::Quiet => ("quiet".into(), String::new()),
            Hold::No if n.checking => ("checking".into(), String::new()),
            Hold::No => (String::new(), String::new()),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speed_follows_the_drive_and_the_time_left_does_not_jump() {
        let mut s = Speed::default();
        let t = Instant::now();
        let mb = 1_000_000i64;
        assert_eq!((s.rate(), s.eta(mb)), (0, None));
        for i in 0..=30u64 {
            s.note_at(t + Duration::from_secs(i), i as i64 * 100 * mb);
        }
        assert_eq!((s.rate(), s.eta(1000 * mb)), (100 * mb, Some(10)));
        for i in 1..=4u64 {
            s.note_at(t + Duration::from_secs(30 + i), 3000 * mb + i as i64 * 10 * mb);
        }
        assert_eq!(s.rate(), 10 * mb);
        assert!((10..13).contains(&s.eta(1000 * mb).unwrap()));
        // A file that starts over takes its bytes back.
        s.note_at(t + Duration::from_secs(35), 5 * mb);
        assert_eq!((s.rate(), s.eta(mb)), (0, None));
    }

    #[test]
    fn a_report_says_what_moves_and_why_not() {
        let m = Meter::default();
        let mut p = JobProgress { bytes_total: 100, ..Default::default() };
        m.to_check.store(40, Ordering::Relaxed);
        m.start(1, "a.bin", 40);
        m.moved(1, 40);
        m.moved(2, 5); // another file, not the one shown
        m.read_back(1, 10);
        m.fill(&mut p, 10, false);
        assert_eq!((p.bytes_done, p.work_done, p.work_total), (55, 65, 140));
        assert_eq!((p.current.as_str(), p.current_done, p.step.as_str()), ("a.bin", 10, "checking"));
        m.hold(Hold::Gone("E:\\".into()));
        m.fill(&mut p, 10, false);
        assert_eq!((p.step.as_str(), p.drive.as_str(), p.rate), ("gone", "E:\\", 0));
    }
}
