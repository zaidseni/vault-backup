//! "When everything is done": sleep, hibernate or shut the computer down
//! after the last scan or backup, for work left running overnight.
//!
//! The choice holds for one time and is never saved: a computer that turns
//! itself off tomorrow because of a click today would be a nasty surprise.
//!
//! One job ending is not the end. A scan is followed by the plan, by
//! routines (looked at about twice a minute) and by the copies they
//! release, so the computer has to be quiet for `QUIET` first. Then a
//! countdown is shown for `COUNTDOWN`, over every other window, and
//! anything that starts meanwhile puts it back to waiting. Nothing is ever
//! interrupted: a paused operation or a question waiting for an answer
//! keeps the computer on.

use crate::models::*;
use crate::{db, ops, tray, AppState};
use anyhow::{bail, Result};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

const QUIET: Duration = Duration::from_secs(60);
const COUNTDOWN: Duration = Duration::from_secs(60);
const LOOK: Duration = Duration::from_millis(500);
/// Two looks further apart than this: the computer slept in between.
const GAP: Duration = Duration::from_secs(15);
/// Still running this long after Windows agreed to shut down: something
/// refused to close.
const REFUSED: Duration = Duration::from_secs(150);
const REPORT_KEY: &str = "finish_report";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Sleep,
    Hibernate,
    ShutDown,
}

impl Act {
    pub fn parse(s: &str) -> Option<Act> {
        match s {
            "sleep" => Some(Act::Sleep),
            "hibernate" => Some(Act::Hibernate),
            "shutdown" => Some(Act::ShutDown),
            _ => None,
        }
    }
    fn as_str(self) -> &'static str {
        match self {
            Act::Sleep => "sleep",
            Act::Hibernate => "hibernate",
            Act::ShutDown => "shutdown",
        }
    }
    fn will(self) -> &'static str {
        match self {
            Act::Sleep => "The computer goes to sleep",
            Act::Hibernate => "The computer hibernates",
            Act::ShutDown => "The computer shuts down",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Nothing has run since it was chosen.
    Idle,
    Working,
    Settling,
    Countdown(u64),
    Go,
}

impl Step {
    fn as_str(&self) -> &'static str {
        match self {
            Step::Idle => "idle",
            Step::Working => "working",
            Step::Settling => "settling",
            Step::Countdown(_) | Step::Go => "countdown",
        }
    }
}

struct Watch {
    id: u64,
    act: Act,
    /// Close other programs even when they have unsaved work.
    force: bool,
    /// Something has run since it was chosen.
    worked: bool,
    /// The user does not want to wait for the countdown.
    now: bool,
    last_look: Option<Instant>,
    quiet_since: Option<Instant>,
    lines: Vec<FinishLine>,
}

impl Watch {
    fn new(id: u64, act: Act, force: bool, worked: bool) -> Watch {
        Watch { id, act, force, worked, now: false, last_look: None, quiet_since: None, lines: Vec::new() }
    }

    fn look(&mut self, at: Instant, busy: bool) -> Step {
        let slept = self.last_look.is_some_and(|t| at.saturating_duration_since(t) > GAP);
        self.last_look = Some(at);
        if busy || slept || !self.worked {
            self.quiet_since = None;
        }
        if busy {
            self.now = false;
            return if self.worked { Step::Working } else { Step::Idle };
        }
        if !self.worked {
            return Step::Idle;
        }
        let quiet = at.saturating_duration_since(*self.quiet_since.get_or_insert(at));
        if self.now || quiet >= QUIET + COUNTDOWN {
            Step::Go
        } else if quiet >= QUIET {
            Step::Countdown((QUIET + COUNTDOWN - quiet).as_secs_f64().ceil() as u64)
        } else {
            Step::Settling
        }
    }
}

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static HELD: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static ROUTINE_UPKEEP: Cell<bool> = const { Cell::new(false) };
}

/// Work that is not in the list of operations (an undo, a drive tool, a
/// plan being written): the computer stays on while one of these lives.
pub struct Busy;

impl Busy {
    pub fn hold() -> Busy {
        HELD.fetch_add(1, Ordering::SeqCst);
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        HELD.fetch_sub(1, Ordering::SeqCst);
    }
}

/// An operation started: from here on the end of the work is awaited.
pub fn worked() {
    if ROUTINE_UPKEEP.with(|c| c.get()) {
        return;
    }
    if let Ok(mut w) = WATCH.lock() {
        if let Some(w) = w.as_mut() {
            w.worked = true;
        }
    }
}

/// Runs `f`; operations it starts are the app's own upkeep. A folder
/// rescanned because a file in it changed must not count as the work the
/// computer was asked to wait for.
pub fn as_upkeep<T>(f: impl FnOnce() -> T) -> T {
    ROUTINE_UPKEEP.with(|c| c.set(true));
    let r = f();
    ROUTINE_UPKEEP.with(|c| c.set(false));
    r
}

/// The user stopped an operation by hand. If it was the last one, there is
/// somebody at the computer: wait for the next piece of work instead of
/// counting down in front of them.
pub fn stopped(app: &AppHandle) {
    let more = ops::working(app);
    if let Ok(mut w) = WATCH.lock() {
        if let Some(w) = w.as_mut() {
            w.worked = more;
        }
    }
}

/// The computer must not doze off between the last job and the end.
pub fn holding() -> bool {
    WATCH.lock().ok().is_some_and(|w| w.as_ref().is_some_and(|w| w.worked))
}

/// One finished operation, for the summary. The latest result of the same
/// operation counts.
fn record(key: &str, text: String, bad: bool) {
    if let Ok(mut w) = WATCH.lock() {
        if let Some(w) = w.as_mut() {
            w.lines.retain(|l| l.key != key);
            w.lines.push(FinishLine { key: key.to_string(), text, bad });
        }
    }
}

fn armed() -> bool {
    WATCH.lock().ok().is_some_and(|w| w.is_some())
}

fn name_of(app: &AppHandle, id: &str) -> String {
    app.try_state::<AppState>()
        .and_then(|s| s.db.conn().ok())
        .and_then(|c| db::list_locations(&c).ok())
        .and_then(|ls| ls.into_iter().find(|l| l.id == id).map(|l| l.name))
        .unwrap_or_else(|| "a drive".into())
}

pub fn scan_ended(app: &AppHandle, p: &ScanProgress) {
    if !p.done || !armed() {
        return;
    }
    let (text, bad) = scan_line(&if p.location_id == "candidates" { "likely duplicates".into() } else { name_of(app, &p.location_id) }, p);
    record(&p.op_id, text, bad);
}

/// 412903 as "412,903".
fn count(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut s = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            s.push(',');
        }
        s.push(c);
    }
    s
}

fn scan_line(name: &str, p: &ScanProgress) -> (String, bool) {
    match &p.error {
        Some(e) => (format!("Scan of {name} did not finish: {e}"), true),
        None if p.verified > 0 => (format!("Verified {name}: {} files, {} different", count(p.verified), count(p.mismatches)), p.mismatches > 0),
        None => (format!("Scanned {name}: {} files", count(p.files)), false),
    }
}

/// `what`: "apply" (changes on a drive), "job" or "files".
pub fn copy_ended(app: &AppHandle, what: &str, p: &JobProgress) {
    if !p.done || !armed() {
        return;
    }
    let name = match what {
        "apply" => name_of(app, &p.job_id),
        "job" => "Backup job".into(),
        "format" => "Formatting a drive".into(),
        _ => "Copying files".into(),
    };
    let (text, bad) = copy_line(&name, p);
    record(&format!("{what}:{}", p.job_id), text, bad);
}

fn copy_line(name: &str, p: &JobProgress) -> (String, bool) {
    let mut parts = Vec::new();
    if p.copied > 0 || p.deleted == 0 {
        parts.push(format!("{} copied", count(p.copied)));
    }
    if p.deleted > 0 {
        parts.push(format!("{} erased", count(p.deleted)));
    }
    if p.failed > 0 {
        parts.push(format!("{} failed", count(p.failed)));
    }
    if p.returned > 0 {
        parts.push(format!("{} no longer valid", count(p.returned)));
    }
    let end = match p.status.as_str() {
        "cancelled" => " (stopped)",
        "failed" => " (did not finish)",
        _ => "",
    };
    (format!("{name}: {}{end}", parts.join(", ")), p.failed + p.returned > 0 || !matches!(p.status.as_str(), "done" | "cancelled"))
}

fn options() -> Vec<String> {
    // SAFETY: both take nothing and only report what the computer can do.
    let (sleep, hibernate) = unsafe { (win::IsPwrSuspendAllowed() != 0, win::IsPwrHibernateAllowed() != 0) };
    [(sleep, Act::Sleep), (hibernate, Act::Hibernate), (true, Act::ShutDown)].iter().filter(|(can, _)| *can).map(|(_, a)| a.as_str().to_string()).collect()
}

fn view(w: Option<&Watch>, step: &Step) -> FinishState {
    let seconds = match step {
        Step::Countdown(n) => *n,
        _ => 0,
    };
    match w {
        None => FinishState { action: "none".into(), phase: "off".into(), options: options(), ..Default::default() },
        Some(w) => FinishState { action: w.act.as_str().into(), force: w.force, phase: step.as_str().into(), seconds, options: options(), lines: w.lines.clone() },
    }
}

pub fn state(app: &AppHandle) -> FinishState {
    let busy = busy(app);
    match WATCH.lock() {
        Ok(mut w) => match w.as_mut() {
            Some(w) => {
                let step = w.look(Instant::now(), busy);
                view(Some(w), &step)
            }
            None => view(None, &Step::Idle),
        },
        Err(_) => view(None, &Step::Idle),
    }
}

fn busy(app: &AppHandle) -> bool {
    HELD.load(Ordering::SeqCst) > 0 || !ops::active(app).is_empty() || crate::ready::queued()
}

/// Choose what happens at the end, change it, or (`None`) keep the
/// computer on.
pub fn choose(app: &AppHandle, act: Option<Act>, force: bool) -> Result<FinishState> {
    if let Some(a) = act {
        if !options().iter().any(|o| o == a.as_str()) {
            bail!("This computer cannot do that");
        }
    }
    let working = ops::working(app);
    let mut start = None;
    {
        let mut g = WATCH.lock().map_err(|_| anyhow::anyhow!("the finish watcher stopped"))?;
        match (act, g.as_mut()) {
            (None, _) => *g = None,
            (Some(a), Some(w)) => {
                w.act = a;
                w.force = force;
                w.quiet_since = None;
            }
            (Some(a), None) => {
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                *g = Some(Watch::new(id, a, force, working));
                start = Some(id);
            }
        }
    }
    crate::power::sync(app, !ops::active(app).is_empty());
    if let Some(id) = start {
        let app = app.clone();
        std::thread::spawn(move || run(&app, id));
    }
    let s = state(app);
    let _ = app.emit("finish-state", &s);
    Ok(s)
}

/// Skip the rest of the countdown.
pub fn now() {
    if let Ok(mut w) = WATCH.lock() {
        if let Some(w) = w.as_mut() {
            w.now = true;
        }
    }
}

fn on_top(app: &AppHandle, on: bool) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_always_on_top(on);
    }
}

fn run(app: &AppHandle, id: u64) {
    let mut sent: Option<FinishState> = None;
    let mut counting = false;
    loop {
        let busy = busy(app);
        // Decided and taken under one lock: "Keep on" clicked a moment
        // before the end always wins.
        let (go, state) = {
            let Ok(mut g) = WATCH.lock() else { break };
            let Some(w) = g.as_mut().filter(|w| w.id == id) else { break };
            let step = w.look(Instant::now(), busy);
            let state = view(Some(w), &step);
            (if step == Step::Go { g.take() } else { None }, state)
        };
        if let Some(w) = go {
            on_top(app, false);
            end(app, w);
            return;
        }
        let count = state.phase == "countdown";
        if count != counting {
            counting = count;
            on_top(app, count);
            if count {
                tray::show_main(app);
                let act = Act::parse(&state.action).unwrap_or(Act::ShutDown);
                tray::notify(app, "All done", &format!("{} in {} seconds. Open Vault Backup to keep it on.", act.will(), state.seconds));
            }
        }
        if sent.as_ref() != Some(&state) {
            let _ = app.emit("finish-state", &state);
            sent = Some(state);
        }
        std::thread::sleep(LOOK);
    }
    if counting {
        on_top(app, false);
    }
}

fn end(app: &AppHandle, w: Watch) {
    let _ = app.emit("finish-state", &view(None, &Step::Idle));
    // A sleeping computer keeps no notices on screen and one that is off
    // keeps none at all: the summary waits in the catalog.
    let mut report = FinishReport { action: w.act.as_str().into(), at: chrono::Local::now().to_rfc3339(), lines: w.lines, error: None };
    save_report(app, &report);
    crate::power::sync(app, false);
    let failed = match power_off(w.act, w.force) {
        Ok(()) if w.act == Act::ShutDown => {
            std::thread::sleep(REFUSED);
            Some("Windows did not shut down. Another program probably had unsaved work, or the shutdown was cancelled.".to_string())
        }
        Ok(()) => None,
        Err(e) => Some(format!("{e:#}")),
    };
    if let Some(e) = failed {
        tray::notify(app, "The computer stayed on", &e);
        report.error = Some(e);
        save_report(app, &report);
    }
    let _ = app.emit("finish-report", ());
}

fn save_report(app: &AppHandle, r: &FinishReport) {
    let saved = app.state::<AppState>().db.conn().and_then(|c| db::set_setting(&c, REPORT_KEY, &serde_json::to_string(r)?));
    if let Err(e) = saved {
        eprintln!("finish report: {e}");
    }
}

/// The summary of the last time the computer was turned off, once.
pub fn take_report(c: &rusqlite::Connection) -> Result<Option<FinishReport>> {
    let Some(text) = db::all_settings(c)?.remove(REPORT_KEY).filter(|t| !t.is_empty()) else { return Ok(None) };
    db::set_setting(c, REPORT_KEY, "")?;
    Ok(serde_json::from_str(&text).ok())
}

// ---------------------------------------------------------------- Windows

mod win {
    pub use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, SetLastError, ERROR_MACHINE_LOCKED, HANDLE, LUID};
    pub use windows_sys::Win32::Security::{AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY};
    pub use windows_sys::Win32::System::Power::{IsPwrHibernateAllowed, IsPwrSuspendAllowed, SetSuspendState};
    pub use windows_sys::Win32::System::Shutdown::{ExitWindowsEx, EWX_FORCE, EWX_POWEROFF, EWX_SHUTDOWN, SHTDN_REASON_FLAG_PLANNED, SHTDN_REASON_MAJOR_APPLICATION, SHTDN_REASON_MINOR_MAINTENANCE};
    pub use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
}

/// Every user has the right to turn the computer off, but a program has to
/// switch it on for itself first.
fn allow_power_off() -> Result<()> {
    let mut token: win::HANDLE = std::ptr::null_mut();
    // SAFETY: plain calls on this process's own token with valid out
    // pointers; the handle is closed on every path below.
    unsafe {
        if win::OpenProcessToken(win::GetCurrentProcess(), win::TOKEN_ADJUST_PRIVILEGES | win::TOKEN_QUERY, &mut token) == 0 {
            bail!("Windows refused ({})", std::io::Error::last_os_error());
        }
        let mut luid = win::LUID { LowPart: 0, HighPart: 0 };
        let mut code = 0;
        if win::LookupPrivilegeValueW(std::ptr::null(), win::SE_SHUTDOWN_NAME, &mut luid) == 0 {
            code = win::GetLastError();
        } else {
            let wanted = win::TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [win::LUID_AND_ATTRIBUTES { Luid: luid, Attributes: win::SE_PRIVILEGE_ENABLED }] };
            win::SetLastError(0);
            win::AdjustTokenPrivileges(token, 0, &wanted, 0, std::ptr::null_mut(), std::ptr::null_mut());
            // It reports success even when it changed nothing; the last
            // error tells.
            code = code.max(win::GetLastError());
        }
        win::CloseHandle(token);
        if code != 0 {
            bail!("Windows does not let this account turn the computer off ({})", std::io::Error::from_raw_os_error(code as i32));
        }
    }
    Ok(())
}

fn suspend(hibernate: bool) -> Result<()> {
    // SAFETY: no pointers; returns when the computer is on again.
    if unsafe { win::SetSuspendState(hibernate as u8, 0, 0) } == 0 {
        bail!("Windows did not {} ({})", if hibernate { "hibernate" } else { "go to sleep" }, std::io::Error::last_os_error());
    }
    Ok(())
}

fn power_off(act: Act, force: bool) -> Result<()> {
    allow_power_off()?;
    match act {
        Act::Sleep => suspend(false),
        Act::Hibernate => suspend(true),
        Act::ShutDown => {
            // A full shutdown, not the "fast startup" half-hibernation: the
            // backup drives are let go of completely.
            let how = win::EWX_SHUTDOWN | win::EWX_POWEROFF | if force { win::EWX_FORCE } else { 0 };
            let why = win::SHTDN_REASON_MAJOR_APPLICATION | win::SHTDN_REASON_MINOR_MAINTENANCE | win::SHTDN_REASON_FLAG_PLANNED;
            // SAFETY: no pointers.
            if unsafe { win::ExitWindowsEx(how, why) } != 0 {
                return Ok(());
            }
            let e = std::io::Error::last_os_error();
            // Behind a locked screen Windows may want force. Hibernating
            // turns the computer off as well and loses nobody's work.
            if e.raw_os_error() == Some(win::ERROR_MACHINE_LOCKED as i32) && options().iter().any(|o| o == "hibernate") {
                return suspend(true);
            }
            bail!("Windows did not shut down ({e})")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// Looks every second from `from` to `to`, answering the last step.
    fn pass(w: &mut Watch, t0: Instant, from: u64, to: u64, busy: bool) -> Step {
        (from..=to).map(|n| w.look(t0 + s(n), busy)).last().unwrap()
    }

    #[test]
    fn counts_down_only_after_a_quiet_minute() {
        let t = Instant::now();
        let mut w = Watch::new(1, Act::ShutDown, false, true);
        assert_eq!(pass(&mut w, t, 0, 500, true), Step::Working);
        assert_eq!(pass(&mut w, t, 501, 560, false), Step::Settling);
        assert_eq!(pass(&mut w, t, 561, 561, false), Step::Countdown(60));
        assert_eq!(pass(&mut w, t, 562, 620, false), Step::Countdown(1));
        assert_eq!(pass(&mut w, t, 621, 621, false), Step::Go);
    }

    #[test]
    fn work_that_follows_starts_the_wait_again() {
        let t = Instant::now();
        let mut w = Watch::new(1, Act::ShutDown, false, true);
        // A routine's copy starts half a minute after the scan ended, and
        // another one in the middle of the countdown.
        pass(&mut w, t, 0, 30, false);
        assert_eq!(pass(&mut w, t, 31, 40, true), Step::Working);
        assert_eq!(pass(&mut w, t, 41, 130, false), Step::Countdown(31));
        assert_eq!(pass(&mut w, t, 131, 131, true), Step::Working);
        assert_eq!(pass(&mut w, t, 132, 191, false), Step::Settling);
    }

    #[test]
    fn chosen_before_anything_runs_it_waits_for_work() {
        let t = Instant::now();
        let mut w = Watch::new(1, Act::Sleep, false, false);
        assert_eq!(pass(&mut w, t, 0, 4000, false), Step::Idle);
        // The app's own upkeep runs: still not the work it waits for.
        assert_eq!(pass(&mut w, t, 4001, 4010, true), Step::Idle);
        assert_eq!(pass(&mut w, t, 4011, 4400, false), Step::Idle);
        w.worked = true;
        assert_eq!(pass(&mut w, t, 4401, 4410, true), Step::Working);
        assert_eq!(pass(&mut w, t, 4411, 4531, false), Step::Go);
    }

    #[test]
    fn waking_up_never_ends_the_countdown() {
        let t = Instant::now();
        let mut w = Watch::new(1, Act::ShutDown, false, true);
        assert!(matches!(pass(&mut w, t, 0, 90, false), Step::Countdown(_)));
        // The lid was closed for an hour.
        assert_eq!(w.look(t + s(3690), false), Step::Settling);
        assert_eq!(pass(&mut w, t, 3691, 3749, false), Step::Settling);
        assert_eq!(pass(&mut w, t, 3750, 3750, false), Step::Countdown(60));
    }

    #[test]
    fn now_skips_the_countdown_but_never_running_work() {
        let t = Instant::now();
        let mut w = Watch::new(1, Act::ShutDown, false, true);
        w.now = true;
        assert_eq!(w.look(t, true), Step::Working);
        assert_eq!(w.look(t + s(1), false), Step::Settling, "work in the way cancels the hurry");
        w.now = true;
        assert_eq!(w.look(t + s(2), false), Step::Go);
    }

    #[test]
    fn upkeep_and_held_work() {
        // The only test that touches the shared state.
        *WATCH.lock().unwrap() = Some(Watch::new(9, Act::Sleep, false, false));
        as_upkeep(worked);
        assert!(!holding());
        worked();
        assert!(holding());
        record("scan:a", "first".into(), true);
        record("scan:b", "other".into(), false);
        record("scan:a", "again".into(), false);
        let lines: Vec<String> = WATCH.lock().unwrap().as_ref().unwrap().lines.iter().map(|l| l.text.clone()).collect();
        assert_eq!(lines, ["other", "again"], "the latest result of an operation counts");
        *WATCH.lock().unwrap() = None;
        assert!(!holding());

        let before = HELD.load(Ordering::SeqCst);
        {
            let _a = Busy::hold();
            assert!(HELD.load(Ordering::SeqCst) > before);
        }
    }

    #[test]
    fn the_summary_says_what_went_wrong() {
        let p = JobProgress { copied: 12, failed: 2, status: "done_with_errors".into(), ..Default::default() };
        assert_eq!(copy_line("Vault", &p), ("Vault: 12 copied, 2 failed".into(), true));
        let p = JobProgress { copied: 12, deleted: 3, status: "done".into(), ..Default::default() };
        assert_eq!(copy_line("Vault", &p), ("Vault: 12 copied, 3 erased".into(), false));
        let p = JobProgress { copied: 12, returned: 2, status: "done".into(), ..Default::default() };
        assert_eq!(copy_line("Vault", &p), ("Vault: 12 copied, 2 no longer valid".into(), true));
        let p = JobProgress { status: "failed".into(), ..Default::default() };
        assert_eq!(copy_line("Vault", &p), ("Vault: 0 copied (did not finish)".into(), true));
        let p = JobProgress { deleted: 666, status: "done".into(), ..Default::default() };
        assert_eq!(copy_line("Vault", &p), ("Vault: 666 erased".into(), false));
        let p = ScanProgress { files: 1_412_903, ..Default::default() };
        assert_eq!(scan_line("Vault", &p), ("Scanned Vault: 1,412,903 files".into(), false));
        let p = ScanProgress { verified: 40, mismatches: 1, ..Default::default() };
        assert_eq!(scan_line("Vault", &p), ("Verified Vault: 40 files, 1 different".into(), true));
    }

    #[test]
    fn the_report_is_read_once() {
        let dir = std::env::temp_dir().join(format!("vb-finish-{}", uuid::Uuid::new_v4()));
        let dbx = db::Db::open(&dir).unwrap();
        let c = dbx.conn().unwrap();
        assert!(take_report(&c).unwrap().is_none());
        let r = FinishReport { action: "shutdown".into(), at: "2026-12-24T03:12:00+00:00".into(), lines: vec![], error: None };
        db::set_setting(&c, REPORT_KEY, &serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(take_report(&c).unwrap().unwrap().action, "shutdown");
        assert!(take_report(&c).unwrap().is_none());
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn this_account_may_turn_the_computer_off() {
        // Only switches the right on for this process; nothing is turned off.
        allow_power_off().unwrap();
        assert!(options().contains(&"shutdown".to_string()));
    }
}
