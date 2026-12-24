//! Safe eject, asked of Windows directly.
//!
//! What gets ejected is the USB device a drive hangs on, not a letter: a
//! dock with two disks is one device, and a program busy on either disk
//! blocks both. `unit_for` finds that device and every letter on it, so the
//! app can let go of all of them first. `CM_Request_Device_Eject` then does
//! what the taskbar's "Safely remove hardware" does: Windows flushes the
//! disks and either releases the device or refuses. It never forces, so an
//! attempt cannot harm the drive, and trying again is free. After a refusal
//! Windows writes who was in the way to the System log (event 225, readable
//! without administrator rights); that is where the names come from.

use anyhow::{bail, Result};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a refused eject is tried again before the app gives up.
pub const KEEP_TRYING: Duration = Duration::from_secs(60);

/// A program that kept a drive from being ejected.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Blocker {
    pub pid: u32,
    /// What to call it on screen.
    pub name: String,
    /// Where Windows says it runs from (a device path), empty for Windows itself.
    pub path: String,
    /// It lets go by itself after a moment (Windows, Search, antivirus).
    pub passing: bool,
    /// The owner may end it from the app: an ordinary program, not Windows'
    /// own and not this one.
    pub can_end: bool,
}

/// The device behind a drive letter, and everything that leaves with it.
#[derive(Debug, Clone, Default)]
pub struct Unit {
    /// 0 when no removable device was found (a card reader slot, say):
    /// the shell is asked instead.
    devinst: u32,
    pub device_id: String,
    pub letters: Vec<char>,
}

pub enum Attempt {
    Done,
    Blocked(Vec<Blocker>),
    /// No point in trying again.
    Refused(String),
}

// ------------------------------------------------- keeping the app quiet

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// Held while Windows is being asked. The drive watcher and the disk list
/// keep their hands off every drive meanwhile: a look at the wrong moment is
/// itself an open file, and a drive that Windows takes down and puts back
/// after a refusal would look freshly connected and be scanned again.
pub struct Quiet;

impl Quiet {
    pub fn begin() -> Quiet {
        ACTIVE.fetch_add(1, Ordering::SeqCst);
        Quiet
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::SeqCst) > 0
}

// ------------------------------------------------------------ the attempts

/// Pause before the next attempt: short at first (most refusals are a file
/// closed a moment later), longer when somebody is really using the drive.
fn pause_after(attempt: u32) -> Duration {
    Duration::from_millis(match attempt {
        0 => 250,
        1 => 500,
        2 => 1000,
        3 => 1500,
        _ => 2500,
    })
}

/// Ask until it works, it can never work, the time is up or the owner
/// cancels. `Ok(true)` is ejected, `Ok(false)` cancelled.
pub fn keep_asking(mut ask: impl FnMut() -> Attempt, cancel: &AtomicBool, limit: Duration, mut waiting: impl FnMut(&[Blocker])) -> std::result::Result<bool, (String, Vec<Blocker>)> {
    let start = Instant::now();
    let mut n = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let blockers = match ask() {
            Attempt::Done => return Ok(true),
            Attempt::Refused(why) => return Err((why, Vec::new())),
            Attempt::Blocked(b) => b,
        };
        if start.elapsed() >= limit {
            return Err((advice(&blockers), blockers));
        }
        waiting(&blockers);
        let until = Instant::now() + pause_after(n);
        while Instant::now() < until && !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50).min(limit));
        }
        n += 1;
    }
}

/// "DiskHealth and Windows Search"
pub fn names(blockers: &[Blocker]) -> String {
    join(&blockers.iter().map(|b| b.name.clone()).collect::<Vec<_>>())
}

pub fn join(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn advice(blockers: &[Blocker]) -> String {
    if blockers.is_empty() || blockers.iter().all(|b| b.pid <= 4) {
        "Windows itself is still using it and does not say why. Try again in a minute, or shut the PC down and unplug it then: that is always safe.".into()
    } else if blockers.iter().any(|b| b.name == "Windows Search") {
        "Windows Search is reading it. Try again in a minute. To stop this for good, leave the drive out in Windows' Indexing Options.".into()
    } else {
        format!("{} still has it open. Close it and try again.", names(blockers))
    }
}

/// Turn one event 225 into a blocker, if it is about this device.
fn blocker_from_xml(xml: &str, device_id: &str) -> Option<Blocker> {
    let field = |name: &str| -> Option<String> {
        let at = xml.find(&format!("Name='{name}'")).or_else(|| xml.find(&format!("Name=\"{name}\"")))?;
        let rest = &xml[at..];
        let from = rest.find('>')? + 1;
        // An empty value may be written as <Data Name='X'/>.
        if rest[..from].ends_with("/>") {
            return Some(String::new());
        }
        let to = rest.find("</Data>")?;
        Some(rest[from..to].replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&").trim().to_string())
    };
    if !field("DeviceInstance")?.eq_ignore_ascii_case(device_id) {
        return None;
    }
    let pid = field("ProcessId")?.parse().ok()?;
    Some(describe(pid, &field("ProcessName")?))
}

fn describe(pid: u32, path: &str) -> Blocker {
    let parts: Vec<&str> = path.split('\\').filter(|p| !p.is_empty()).collect();
    let file = parts.last().copied().unwrap_or("");
    let lower = file.to_lowercase();
    let stem = file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file);
    let own = pid == std::process::id();
    let windows = pid <= 4 || path.to_lowercase().contains("\\windows\\");
    let (name, passing) = match lower.as_str() {
        _ if own => ("Vault Backup".to_string(), true),
        _ if pid <= 4 => ("Windows".to_string(), true),
        "searchindexer.exe" | "searchprotocolhost.exe" | "searchfilterhost.exe" => ("Windows Search".to_string(), true),
        "msmpeng.exe" => ("Windows Defender".to_string(), true),
        "explorer.exe" => ("a File Explorer window".to_string(), false),
        // The folder under Program Files usually says whose program it is.
        _ => match parts.iter().position(|p| p.to_lowercase().starts_with("program files")).and_then(|i| parts.get(i + 1)).filter(|f| !f.eq_ignore_ascii_case(file) && !f.to_lowercase().contains(&stem.to_lowercase())) {
            Some(folder) => (format!("{stem} ({folder})"), false),
            None => (stem.to_string(), false),
        },
    };
    Blocker { pid, name, path: if pid <= 4 { String::new() } else { path.to_string() }, passing, can_end: !own && !windows && !path.is_empty() }
}

/// Windows is named with every refusal; it only matters when nobody else is.
fn tidy(mut list: Vec<Blocker>) -> Vec<Blocker> {
    let mut seen = std::collections::HashSet::new();
    list.retain(|b| seen.insert(b.pid));
    if list.iter().any(|b| b.pid > 4) {
        list.retain(|b| b.pid > 4);
    }
    list
}

/// The blockers last shown to the owner; only these may be ended.
static SHOWN: Mutex<Vec<Blocker>> = Mutex::new(Vec::new());

fn remember(list: &[Blocker]) {
    if let Ok(mut g) = SHOWN.lock() {
        *g = list.to_vec();
    }
}

/// The program the owner asked to end, if it is one the app showed.
fn shown(pid: u32) -> Option<Blocker> {
    SHOWN.lock().ok()?.iter().find(|b| b.pid == pid && b.can_end).cloned()
}

#[cfg(windows)]
pub use win::{ask, end_program, unit_for};

#[cfg(not(windows))]
pub fn unit_for(_root: &str) -> Result<Unit> {
    bail!("Ejecting works on Windows only")
}
#[cfg(not(windows))]
pub fn ask(_unit: &Unit) -> Attempt {
    Attempt::Refused("Ejecting works on Windows only".into())
}
#[cfg(not(windows))]
pub fn end_program(_pid: u32) -> Result<String> {
    bail!("Works on Windows only")
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, GetDriveTypeW, GetLogicalDrives, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::EventLog::{EvtClose, EvtNext, EvtQuery, EvtQueryChannelPath, EvtQueryReverseDirection, EvtRender, EvtRenderEventXml};
    use windows_sys::Win32::System::Ioctl::{GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER, STORAGE_DEVICE_NUMBER};
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_NATIVE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE};
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const FILE_DEVICE_DISK: u32 = 7;
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn letters() -> Vec<char> {
        // SAFETY: takes nothing, returns a bit mask.
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8).filter(|i| mask & (1 << i) != 0).map(|i| (b'A' + i) as char).collect()
    }

    fn drive_type(letter: char) -> u32 {
        let root = wide(&format!("{letter}:\\"));
        // SAFETY: a NUL-terminated path.
        unsafe { GetDriveTypeW(root.as_ptr()) }
    }

    /// Windows' number for the disk behind a volume or disk path. Opened
    /// without any access right, so it neither needs rights nor counts as use.
    fn disk_number(path: &[u16]) -> Option<u32> {
        // SAFETY: a NUL-terminated path; the handle is closed below.
        let h = unsafe { CreateFileW(path.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut()) };
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut n = STORAGE_DEVICE_NUMBER { DeviceType: 0, DeviceNumber: 0, PartitionNumber: 0 };
        let mut got = 0u32;
        // SAFETY: h is open; n is the structure this control code fills.
        let ok = unsafe { DeviceIoControl(h, IOCTL_STORAGE_GET_DEVICE_NUMBER, null(), 0, &mut n as *mut _ as *mut _, size_of::<STORAGE_DEVICE_NUMBER>() as u32, &mut got, null_mut()) };
        // SAFETY: closing the handle opened above.
        unsafe { CloseHandle(h) };
        (ok != 0 && n.DeviceType == FILE_DEVICE_DISK).then_some(n.DeviceNumber)
    }

    /// Every disk that is present: its number and its device node.
    fn disks() -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        // SAFETY: the set is destroyed below; every structure carries its size
        // and the detail buffer is as large as Windows asked for.
        unsafe {
            let set = SetupDiGetClassDevsW(&GUID_DEVINTERFACE_DISK, null(), null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
            if set == -1 {
                return out;
            }
            for i in 0.. {
                let mut face: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
                face.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
                if SetupDiEnumDeviceInterfaces(set, null(), &GUID_DEVINTERFACE_DISK, i, &mut face) == 0 {
                    break;
                }
                let mut need = 0u32;
                SetupDiGetDeviceInterfaceDetailW(set, &face, null_mut(), 0, &mut need, null_mut());
                if need < 8 {
                    continue;
                }
                // u64s, so the buffer is aligned for the structure's header.
                let mut buf = vec![0u64; (need as usize).div_ceil(8) + 1];
                let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                let mut info: SP_DEVINFO_DATA = std::mem::zeroed();
                info.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(set, &face, detail, need, null_mut(), &mut info) == 0 {
                    continue;
                }
                let p = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
                let len = (0..need as usize / 2).take_while(|k| *p.add(*k) != 0).count();
                let mut path = std::slice::from_raw_parts(p, len).to_vec();
                path.push(0);
                if let Some(n) = disk_number(&path) {
                    out.push((n, info.DevInst));
                }
            }
            SetupDiDestroyDeviceInfoList(set);
        }
        out
    }

    /// The nearest device up the tree that can be taken off the machine.
    fn removable_device(mut node: u32) -> Option<u32> {
        for _ in 0..12 {
            let mut caps = 0u32;
            let mut len = 4u32;
            // SAFETY: caps is the 4-byte buffer this property needs.
            let r = unsafe { CM_Get_DevNode_Registry_PropertyW(node, CM_DRP_CAPABILITIES, null_mut(), &mut caps as *mut u32 as *mut _, &mut len, 0) };
            if r == CR_SUCCESS && caps & CM_DEVCAP_REMOVABLE != 0 {
                return Some(node);
            }
            let mut parent = 0u32;
            // SAFETY: parent receives the handle of the parent node.
            if unsafe { CM_Get_Parent(&mut parent, node, 0) } != CR_SUCCESS {
                return None;
            }
            node = parent;
        }
        None
    }

    /// Test aid: the disk behind a letter, its device, and whether that device
    /// can be taken off the machine.
    #[cfg(test)]
    pub(super) fn trace(letter: char) -> Option<(u32, String, bool)> {
        let n = disk_number(&wide(&format!("\\\\.\\{letter}:")))?;
        let node = disks().iter().find(|(d, _)| *d == n)?.1;
        Some((n, device_id(node), removable_device(node).is_some()))
    }

    fn device_id(node: u32) -> String {
        let mut buf = [0u16; 260];
        // SAFETY: the buffer's length is passed along.
        if unsafe { CM_Get_Device_IDW(node, buf.as_mut_ptr(), buf.len() as u32, 0) } != CR_SUCCESS {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(buf.len())])
    }

    fn system_letter() -> char {
        std::env::var("SystemDrive").ok().and_then(|s| s.chars().next()).unwrap_or('C').to_ascii_uppercase()
    }

    /// The device that carries the drive at `root`, with every letter on it.
    pub fn unit_for(root: &str) -> Result<Unit> {
        let mut c = root.chars();
        let (Some(letter), Some(':')) = (c.next().filter(|l| l.is_ascii_alphabetic()), c.next()) else {
            bail!("{root} is not on a drive with a letter")
        };
        let letter = letter.to_ascii_uppercase();
        if letter == system_letter() {
            bail!("{letter}: is the drive Windows runs from");
        }
        let numbers: Vec<(char, u32)> = letters().into_iter().filter(|l| matches!(drive_type(*l), DRIVE_REMOVABLE | DRIVE_FIXED)).filter_map(|l| disk_number(&wide(&format!("\\\\.\\{l}:"))).map(|n| (l, n))).collect();
        let disks = disks();
        let node_of = |n: u32| disks.iter().find(|(d, _)| *d == n).and_then(|(_, node)| removable_device(*node));
        let node = numbers.iter().find(|(l, _)| *l == letter).and_then(|(_, n)| node_of(*n));
        match node {
            Some(node) => {
                let letters: Vec<char> = numbers.iter().filter(|(_, n)| node_of(*n) == Some(node)).map(|(l, _)| *l).collect();
                if letters.contains(&system_letter()) {
                    bail!("{letter}: is on the same device as Windows");
                }
                Ok(Unit { devinst: node, device_id: device_id(node), letters })
            }
            None if drive_type(letter) == DRIVE_REMOVABLE => Ok(Unit { devinst: 0, device_id: String::new(), letters: vec![letter] }),
            None => bail!("{letter}: is built into this PC, so there is nothing to eject"),
        }
    }

    /// Ask Windows once.
    pub fn ask(unit: &Unit) -> Attempt {
        if unit.devinst == 0 {
            let Some(l) = unit.letters.first() else { return Attempt::Refused("No drive to eject".into()) };
            return match crate::locations::eject(&format!("{l}:\\")) {
                Ok(()) => Attempt::Done,
                Err(_) => Attempt::Blocked(Vec::new()),
            };
        }
        let asked = Instant::now();
        let mut veto: PNP_VETO_TYPE = 0;
        let mut name = [0u16; 260];
        // SAFETY: the name buffer's length is passed along. Passing it also
        // keeps Windows from showing a dialog of its own.
        let r = unsafe { CM_Request_Device_EjectW(unit.devinst, &mut veto, name.as_mut_ptr(), name.len() as u32, 0) };
        if r == CR_SUCCESS && veto == 0 {
            // The letters go with the device; give them a moment.
            let until = Instant::now() + Duration::from_secs(3);
            while Instant::now() < until {
                if !letters().iter().any(|l| unit.letters.contains(l)) {
                    return Attempt::Done;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            return Attempt::Blocked(Vec::new());
        }
        if matches!(r, CR_NO_SUCH_DEVNODE | CR_INVALID_DEVNODE) && !letters().iter().any(|l| unit.letters.contains(l)) {
            return Attempt::Done; // pulled, or ejected from the taskbar meanwhile
        }
        if veto == PNP_VetoInsufficientRights {
            return Attempt::Refused("This Windows account may not eject drives.".into());
        }
        // The log entry follows the refusal by a few milliseconds.
        let mut found = Vec::new();
        for _ in 0..6 {
            found = tidy(blockers_since(asked.elapsed() + Duration::from_millis(200), &unit.device_id));
            if !found.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        remember(&found);
        Attempt::Blocked(found)
    }

    /// Who Windows says blocked this device within the last `within`.
    pub(super) fn blockers_since(within: Duration, device_id: &str) -> Vec<Blocker> {
        let query = wide(&format!("*[System[Provider[@Name='Microsoft-Windows-Kernel-PnP'] and (EventID=225) and TimeCreated[timediff(@SystemTime) <= {}]]]", within.as_millis()));
        let channel = wide("System");
        let mut out = Vec::new();
        // SAFETY: NUL-terminated strings; every handle is closed; the render
        // buffer has the size it is announced with (bytes).
        unsafe {
            let q = EvtQuery(0, channel.as_ptr(), query.as_ptr(), EvtQueryChannelPath | EvtQueryReverseDirection);
            if q == 0 {
                return out;
            }
            let mut events = [0isize; 16];
            let mut n = 0u32;
            if EvtNext(q, events.len() as u32, events.as_mut_ptr(), 500, 0, &mut n) != 0 {
                for e in &events[..n as usize] {
                    let mut buf = vec![0u16; 16 * 1024];
                    let (mut used, mut props) = (0u32, 0u32);
                    if EvtRender(0, *e, EvtRenderEventXml, (buf.len() * 2) as u32, buf.as_mut_ptr() as *mut _, &mut used, &mut props) != 0 {
                        let xml = String::from_utf16_lossy(&buf[..used as usize / 2]);
                        out.extend(blocker_from_xml(&xml, device_id));
                    }
                    EvtClose(*e);
                }
            }
            EvtClose(q);
        }
        out
    }

    /// End a program the app named as blocking, at the owner's request. The
    /// process must still be the one Windows named, not a newcomer that got
    /// its number.
    pub fn end_program(pid: u32) -> Result<String> {
        let Some(b) = shown(pid) else { bail!("That program is no longer in the way") };
        // SAFETY: the handle is closed on every path below.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                bail!("Windows does not let the app end {} (it may run as administrator). Close it yourself, for example in Task Manager.", b.name);
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let same = QueryFullProcessImageNameW(h, PROCESS_NAME_NATIVE, buf.as_mut_ptr(), &mut len) != 0 && String::from_utf16_lossy(&buf[..len as usize]).eq_ignore_ascii_case(&b.path);
            let ended = same && TerminateProcess(h, 1) != 0;
            CloseHandle(h);
            if !same {
                bail!("{} is not running any more", b.name);
            }
            if !ended {
                bail!("{} could not be ended", b.name);
            }
        }
        Ok(b.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISKHEALTH: &str = r"<Event><EventData><Data Name='ProcessId'>13332</Data><Data Name='ProcessName'>\Device\HarddiskVolume3\Program Files\EaseUS\Partition Master\DiskHealth.exe</Data><Data Name='DeviceInstance'>USB\VID_18A5&amp;PID_0237\1608</Data><Data Name='CommandLine'></Data></EventData></Event>";

    #[test]
    fn the_log_entry_names_the_program() {
        let b = blocker_from_xml(DISKHEALTH, r"usb\vid_18a5&pid_0237\1608").unwrap();
        assert_eq!((b.pid, b.name.as_str(), b.passing, b.can_end), (13332, "DiskHealth (EaseUS)", false, true));
        assert!(blocker_from_xml(DISKHEALTH, r"USB\VID_0000&PID_0000\1").is_none(), "another device's refusal");
        assert!(blocker_from_xml("<Event/>", "x").is_none());
    }

    #[test]
    fn windows_and_the_app_itself_cannot_be_ended() {
        let search = describe(900, r"\Device\HarddiskVolume3\Windows\System32\SearchIndexer.exe");
        assert_eq!((search.name.as_str(), search.passing, search.can_end), ("Windows Search", true, false));
        assert!(!describe(4, "System").can_end);
        assert!(!describe(std::process::id(), r"\Device\HarddiskVolume3\x\vault-backup.exe").can_end);
        assert!(!describe(700, r"\Device\HarddiskVolume3\Windows\explorer.exe").can_end);
        // Windows is dropped once somebody else is named.
        let list = tidy(vec![describe(4, "System"), search.clone(), search.clone()]);
        assert_eq!(list, vec![search]);
        assert_eq!(tidy(vec![describe(4, "System")]).len(), 1);
    }

    #[test]
    fn it_keeps_asking_until_the_drive_is_free() {
        let go = AtomicBool::new(false);
        let mut n = 0;
        let mut told = 0;
        let r = keep_asking(
            || { n += 1; if n < 3 { Attempt::Blocked(vec![describe(4, "System")]) } else { Attempt::Done } },
            &go, KEEP_TRYING, |b| { told += 1; assert_eq!(b[0].name, "Windows") },
        );
        assert_eq!((r.unwrap(), n, told), (true, 3, 2));
        // Out of time: the last blocker is reported, with what to do.
        let (why, who) = keep_asking(|| Attempt::Blocked(vec![describe(77, r"\Device\X\Program Files\Foo\foo.exe")]), &go, Duration::ZERO, |_| {}).unwrap_err();
        assert!(why.starts_with("foo still has it open"), "{why}");
        assert_eq!(who.len(), 1);
        // A refusal for good is not repeated, and cancel wins.
        assert!(keep_asking(|| Attempt::Refused("no".into()), &go, KEEP_TRYING, |_| {}).is_err());
        go.store(true, Ordering::Relaxed);
        assert!(!keep_asking(|| panic!("asked after cancel"), &go, KEEP_TRYING, |_| {}).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn the_windows_drive_is_never_ejected() {
        let c = std::env::var("SystemDrive").unwrap_or("C:".into());
        assert!(unit_for(&format!("{c}\\Users")).unwrap_err().to_string().contains("Windows runs from"));
        assert!(unit_for(r"\\server\share").is_err());
        assert!(end_program(std::process::id()).is_err(), "only programs that were shown as blocking");
    }

    /// Looks, never ejects: which letters leave together, and who blocked
    /// them last. `cargo test real_drives -- --ignored --nocapture`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn real_drives() {
        let (number, id, removable) = win::trace(std::env::var("SystemDrive").unwrap_or("C:".into()).chars().next().unwrap()).expect("the Windows disk is found without administrator rights");
        println!("Windows disk: number {number}, {id}, removable: {removable}");
        for l in 'A'..='Z' {
            match unit_for(&format!("{l}:\\")) {
                Ok(u) => {
                    println!("{l}: device {} letters {:?}", u.device_id, u.letters);
                    for b in win::blockers_since(Duration::from_secs(40 * 86400), &u.device_id) {
                        println!("   blocked by {} (pid {}, can end: {})", b.name, b.pid, b.can_end);
                    }
                }
                Err(e) if std::path::Path::new(&format!("{l}:\\")).exists() => println!("{l}: {e}"),
                Err(_) => {}
            }
        }
        // A device that is not plugged in: its id, as Device Manager shows it.
        if let Ok(id) = std::env::var("EJECT_DEVICE") {
            println!("{id}: {:?}", tidy(win::blockers_since(Duration::from_secs(40 * 86400), &id)).iter().map(|b| b.name.clone()).collect::<Vec<_>>());
        }
    }
}
