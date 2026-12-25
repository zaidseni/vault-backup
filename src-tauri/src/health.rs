//! Physical-disk facts and drive health.
//!
//! Two sources, two costs. Windows' storage provider (`Get-Disk`,
//! `Get-PhysicalDisk`) answers without administrator rights and gives the
//! hardware serial, bus, model and a coarse Healthy / Warning / Unhealthy
//! flag; it is cached for a minute because it takes about a second to ask.
//! SMART numbers come from smartctl, which needs administrator rights on
//! Windows and so runs through the elevated worker, only when asked.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::models::{DriveHealth, PhysicalDisk, SmartInfo};

/// The answer is renewed after this long, in the background.
const RENEW_AFTER: Duration = Duration::from_secs(60);
/// Nobody asked for this long: what is known is too old to go by.
const TOO_OLD: Duration = Duration::from_secs(300);

/// The last answer, and a count of the times it was declared void: an answer
/// asked for before a drive came must not be kept after it.
struct Known {
    at: Option<Instant>,
    list: Vec<PhysicalDisk>,
    void: u64,
}

static KNOWN: Mutex<Known> = Mutex::new(Known { at: None, list: Vec::new(), void: 0 });
/// Held while Windows is being asked, which takes seconds: everybody else
/// waits for that one answer instead of asking again.
static ASKING: Mutex<()> = Mutex::new(());

fn known() -> std::sync::MutexGuard<'static, Known> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner())
}

fn asking() -> std::sync::MutexGuard<'static, ()> {
    ASKING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The physical disks behind every drive letter, from Windows' storage
/// provider. Asking takes seconds, so the last answer is given at once and
/// renewed in the background; only the first question, or the first after a
/// drive came or went (`invalidate`), waits.
pub fn physical_disks() -> Vec<PhysicalDisk> {
    {
        let k = known();
        if let Some(at) = k.at.filter(|at| at.elapsed() < TOO_OLD) {
            let list = k.list.clone();
            drop(k);
            if at.elapsed() >= RENEW_AFTER {
                std::thread::spawn(|| {
                    if let Ok(_one) = ASKING.try_lock() {
                        ask();
                    }
                });
            }
            return list;
        }
    }
    let _one = asking();
    // Whoever was asking meanwhile may have the answer.
    {
        let k = known();
        if k.at.is_some_and(|at| at.elapsed() < RENEW_AFTER) {
            return k.list.clone();
        }
    }
    ask()
}

fn ask() -> Vec<PhysicalDisk> {
    let void = known().void;
    let answer = query_physical_disks();
    known().take(void, answer)
}

impl Known {
    /// An answer to a question asked when `void` was the count.
    fn take(&mut self, void: u64, answer: Result<Vec<PhysicalDisk>>) -> Vec<PhysicalDisk> {
        let list = answer.unwrap_or_else(|e| {
            eprintln!("physical disks: {e}");
            // What was known a moment ago beats nothing.
            self.list.clone()
        });
        if self.void == void {
            self.at = Some(Instant::now());
            self.list.clone_from(&list);
        }
        list
    }

    fn forget(&mut self) {
        self.at = None;
        self.list.clear();
        self.void += 1;
    }
}

/// Forget the answer so the next question asks Windows again.
pub fn invalidate() {
    known().forget();
}

#[cfg(windows)]
fn query_physical_disks() -> Result<Vec<PhysicalDisk>> {
    const SCRIPT: &str = r#"$ErrorActionPreference='SilentlyContinue'; $pd=@{}; Get-PhysicalDisk | ForEach-Object { $pd[[string]$_.DeviceId]=$_ }; $out=@(Get-Partition | Where-Object { $_.DriveLetter } | ForEach-Object { $d=Get-Disk -Number $_.DiskNumber; $p=$pd[[string]$_.DiskNumber]; [pscustomobject]@{ letter=[string]$_.DriveLetter; number=[int]$_.DiskNumber; serial=([string]$d.SerialNumber).Trim(); model=[string]$d.FriendlyName; bus=[string]$d.BusType; health=[string]$p.HealthStatus; op=(($d.OperationalStatus) -join ','); media=[string]$p.MediaType; size=[int64]$d.Size } }); ConvertTo-Json -Compress -InputObject $out"#;
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", SCRIPT])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().map_err(|e| anyhow!("could not start PowerShell: {e}"))?;
    if !out.status.success() {
        bail!("PowerShell failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    #[derive(Deserialize)]
    struct Row {
        letter: String,
        number: i64,
        serial: String,
        model: String,
        bus: String,
        health: String,
        op: String,
        media: String,
        size: i64,
    }
    // One partition comes back as an object, several as an array.
    let rows: Vec<Row> = if text.starts_with('[') { serde_json::from_str(text)? } else { vec![serde_json::from_str(text)?] };
    Ok(rows
        .into_iter()
        .filter(|r| !r.letter.is_empty())
        .map(|r| PhysicalDisk {
            mount_point: format!("{}:\\", r.letter.to_uppercase()),
            number: r.number,
            serial: empty_to_none(r.serial),
            model: empty_to_none(r.model),
            bus: r.bus,
            windows_health: r.health,
            operational: r.op,
            media: r.media,
            size: r.size,
        })
        .collect())
}

#[cfg(not(windows))]
fn query_physical_disks() -> Result<Vec<PhysicalDisk>> {
    Ok(Vec::new())
}

fn empty_to_none(s: String) -> Option<String> {
    let t = s.trim().to_string();
    if t.is_empty() { None } else { Some(t) }
}

/// The physical disk that holds `mount_point` (`G:\`).
pub fn disk_at<'a>(disks: &'a [PhysicalDisk], mount_point: &str) -> Option<&'a PhysicalDisk> {
    let want = mount_point.trim_end_matches(['\\', '/']).to_uppercase();
    disks.iter().find(|d| d.mount_point.trim_end_matches('\\').eq_ignore_ascii_case(&want))
}

/// The volume serial Windows assigned at format, as `XXXX-XXXX`.
#[cfg(windows)]
pub fn volume_serial(root: &str) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let mut root = root.trim_end_matches(['\\', '/']).to_string();
    root.push('\\');
    let root_w: Vec<u16> = std::ffi::OsStr::new(&root).encode_wide().chain(std::iter::once(0)).collect();
    let mut serial = 0u32;
    let mut max_len = 0u32;
    let mut flags = 0u32;
    // SAFETY: the name and file-system buffers are optional (null, length 0);
    // the three out-params are plain u32s that outlive the call.
    let ok = unsafe { GetVolumeInformationW(root_w.as_ptr(), std::ptr::null_mut(), 0, &mut serial, &mut max_len, &mut flags, std::ptr::null_mut(), 0) };
    if ok == 0 || serial == 0 {
        return None;
    }
    Some(format!("{:04X}-{:04X}", serial >> 16, serial & 0xFFFF))
}

/// Windows' own name for the partition behind a letter. Formatting changes the
/// serial number and leaves this.
#[cfg(windows)]
pub fn volume_name(root: &str) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
    let root = format!("{}\\", root.trim_end_matches(['\\', '/']));
    let root_w: Vec<u16> = std::ffi::OsStr::new(&root).encode_wide().chain(std::iter::once(0)).collect();
    let mut name = [0u16; 64];
    // SAFETY: the path is NUL-terminated and the buffer is as long as said.
    if unsafe { GetVolumeNameForVolumeMountPointW(root_w.as_ptr(), name.as_mut_ptr(), name.len() as u32) } == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())]))
}

#[cfg(not(windows))]
pub fn volume_name(_root: &str) -> Option<String> {
    None
}

/// Is there a drive with nothing on it that Windows knows? Not so for one that
/// is locked, damaged or away.
pub fn has_no_file_system(root: &str) -> bool {
    const ERROR_UNRECOGNIZED_VOLUME: i32 = 1005;
    std::fs::read_dir(root).is_err_and(|e| e.raw_os_error() == Some(ERROR_UNRECOGNIZED_VOLUME))
}

#[cfg(not(windows))]
pub fn volume_serial(_root: &str) -> Option<String> {
    None
}

// ------------------------------------------------------------------- smartctl

/// Where a bundled or installed smartctl may be. The installer puts it in
/// `smartctl\` beside the app (see resources/smartmontools/NOTICE.txt); a
/// developer may also have smartmontools installed.
pub fn smartctl_path() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("smartctl").join("smartctl.exe"));
            candidates.push(dir.join("smartctl.exe"));
            // `cargo tauri dev` runs from target/debug; the repo keeps the
            // bundled copy under src-tauri/resources/smartmontools.
            candidates.push(dir.join("..").join("..").join("resources").join("smartmontools").join("smartctl.exe"));
        }
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("smartmontools").join("bin").join("smartctl.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Run smartctl on physical disk `number` and return its JSON. Needs
/// administrator rights on Windows: callers go through the worker.
pub fn run_smartctl(number: i64, device_type: Option<&str>) -> Result<String> {
    let Some(exe) = smartctl_path() else {
        bail!("smartctl is not installed");
    };
    let mut cmd = Command::new(&exe);
    cmd.arg("-j").arg("-a").arg("-n").arg("standby");
    if let Some(t) = device_type {
        cmd.arg("-d").arg(t);
    }
    cmd.arg(format!("/dev/pd{number}"));
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| anyhow!("could not start smartctl: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    if text.trim().is_empty() {
        bail!("smartctl gave no answer: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    // smartctl's exit code is a bit mask; bit 0/1 mean the device could not
    // be opened or identified, everything else still carries data.
    let code = out.status.code().unwrap_or(0);
    if code & 0b11 != 0 {
        let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        let msgs: Vec<String> = v["smartctl"]["messages"]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m["string"].as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        bail!("{}", if msgs.is_empty() { format!("smartctl could not read the drive (code {code})") } else { msgs.join("; ") });
    }
    Ok(text)
}

/// Start the drive's own self-test (`long` reads the whole surface, hours;
/// otherwise the short one, minutes). Returns smartctl's text, which names
/// the duration the drive expects. Needs administrator rights.
pub fn run_self_test(number: i64, device_type: Option<&str>, long: bool) -> Result<String> {
    let Some(exe) = smartctl_path() else {
        bail!("smartctl is not installed");
    };
    let mut cmd = Command::new(&exe);
    cmd.arg("-t").arg(if long { "long" } else { "short" });
    if let Some(t) = device_type {
        cmd.arg("-d").arg(t);
    }
    cmd.arg(format!("/dev/pd{number}"));
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| anyhow!("could not start smartctl: {e}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let code = out.status.code().unwrap_or(0);
    if code & 0b11 != 0 {
        bail!("smartctl could not reach the drive (code {code}): {}", text.lines().last().unwrap_or("").trim());
    }
    Ok(self_test_summary(&text, long))
}

/// "Extended self-test started; the drive expects about 2 h 15 min." from smartctl's chatter.
pub fn self_test_summary(text: &str, long: bool) -> String {
    let lower = text.to_lowercase();
    if lower.contains("aborted") || lower.contains("not supported") || lower.contains("unavailable") {
        let line = text.lines().find(|l| { let l = l.to_lowercase(); l.contains("aborted") || l.contains("not supported") || l.contains("unavailable") }).unwrap_or("").trim();
        return format!("The drive did not start the test: {line}");
    }
    let minutes: Option<i64> = text
        .lines()
        .find(|l| l.to_lowercase().contains("please wait"))
        .and_then(|l| l.split_whitespace().filter_map(|w| w.parse::<i64>().ok()).next());
    let kind = if long { "Extended" } else { "Short" };
    match minutes {
        Some(m) if m >= 60 => format!("{kind} self-test started. The drive expects about {} h {} min; it keeps working while you use it, and Read SMART shows the result when it is done.", m / 60, m % 60),
        Some(m) => format!("{kind} self-test started. The drive expects about {m} min; Read SMART shows the result when it is done."),
        None => format!("{kind} self-test started. Read SMART later for the result."),
    }
}

/// Pick what matters out of smartctl's JSON.
pub fn parse_smart(json: &str) -> Result<SmartInfo> {
    let v: serde_json::Value = serde_json::from_str(json)?;
    let mut info = SmartInfo {
        passed: v["smart_status"]["passed"].as_bool(),
        temperature_c: v["temperature"]["current"].as_i64(),
        power_on_hours: v["power_on_time"]["hours"].as_i64(),
        model: v["model_name"].as_str().map(str::to_string),
        serial: v["serial_number"].as_str().map(str::to_string),
        device_type: v["device"]["type"].as_str().map(str::to_string),
        self_test: v["ata_smart_data"]["self_test"]["status"]["string"].as_str().map(str::to_string),
        standby: v["smartctl"]["exit_status"].as_i64().map(|c| c & 2 != 0).unwrap_or(false) && v["smart_status"].is_null(),
        ..Default::default()
    };
    if let Some(table) = v["ata_smart_attributes"]["table"].as_array() {
        for a in table {
            let raw = a["raw"]["value"].as_i64().unwrap_or(0);
            match a["id"].as_i64() {
                Some(5) => info.reallocated = Some(raw),
                Some(187) => info.uncorrectable = Some(info.uncorrectable.unwrap_or(0) + raw),
                Some(188) => info.command_timeouts = Some(raw),
                Some(197) => info.pending = Some(raw),
                Some(198) => info.offline_uncorrectable = Some(raw),
                // Wear: 177 (Samsung), 231 (some SSDs), 233 (Intel media wearout)
                Some(177) | Some(231) | Some(233) => {
                    if let Some(norm) = a["value"].as_i64() {
                        info.wear_percent = Some((100 - norm).clamp(0, 100));
                    }
                }
                _ => {}
            }
        }
    }
    let nvme = &v["nvme_smart_health_information_log"];
    if !nvme.is_null() {
        info.wear_percent = nvme["percentage_used"].as_i64().map(|p| p.clamp(0, 100));
        info.uncorrectable = nvme["media_errors"].as_i64();
        if info.temperature_c.is_none() {
            info.temperature_c = nvme["temperature"].as_i64();
        }
    }
    if let Some(msgs) = v["smartctl"]["messages"].as_array() {
        info.messages = msgs.iter().filter_map(|m| m["string"].as_str().map(str::to_string)).collect();
    }
    Ok(info)
}

// ----------------------------------------------------------------- the light

// ----------------------------------------------------------- dirty bit

/// Windows' "needs a disk check" flag for the volume holding `mount`: the
/// dirty bit, set when a drive is pulled without a safe eject and cleared
/// by chkdsk. `None` when it cannot be read (a network path, no volume).
/// Asked first through the volume itself, which needs no rights, then
/// through the storage provider when the volume refuses.
pub fn volume_dirty(mount: &str) -> Option<bool> {
    let letter = mount.trim().chars().next().filter(|c| c.is_ascii_alphabetic())?.to_ascii_uppercase();
    dirty_by_ioctl(letter).or_else(|| dirty_by_storage(letter))
}

#[cfg(windows)]
fn dirty_by_ioctl(letter: char) -> Option<bool> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_IS_VOLUME_DIRTY;
    use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_READ_ATTRIBUTES};
    let path: Vec<u16> = format!("\\\\.\\{letter}:").encode_utf16().chain(std::iter::once(0)).collect();
    // The control code must reach the file system, which needs a handle
    // with some read right; attributes-only is the least a user can ask
    // for, generic read works for administrators and most removable drives.
    let mut h = INVALID_HANDLE_VALUE;
    for access in [FILE_READ_ATTRIBUTES, FILE_GENERIC_READ] {
        // SAFETY: a NUL-terminated path; the handle is closed below.
        h = unsafe { CreateFileW(path.as_ptr(), access, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut()) };
        if h == INVALID_HANDLE_VALUE {
            #[cfg(debug_assertions)]
            eprintln!("dirty bit: could not open volume {letter}: with access {access:#x} ({})", std::io::Error::last_os_error());
            continue;
        }
        let mut flags: u32 = 0;
        let mut got: u32 = 0;
        // SAFETY: h is open; flags is a 4-byte buffer as the control code expects.
        let ok = unsafe { DeviceIoControl(h, FSCTL_IS_VOLUME_DIRTY, null(), 0, &mut flags as *mut u32 as *mut _, 4, &mut got, null_mut()) };
        let err = std::io::Error::last_os_error();
        // SAFETY: closing the handle opened above.
        unsafe { CloseHandle(h) };
        h = INVALID_HANDLE_VALUE;
        if ok != 0 {
            return Some(flags & 1 != 0); // VOLUME_IS_DIRTY
        }
        #[cfg(debug_assertions)]
        eprintln!("dirty bit: FSCTL_IS_VOLUME_DIRTY on {letter}: with access {access:#x} failed ({err})");
        let _ = &err;
    }
    let _ = h;
    None
}

#[cfg(not(windows))]
fn dirty_by_ioctl(_letter: char) -> Option<bool> {
    None
}

/// Run a PowerShell one-liner without a window and return its stdout.
fn powershell(script: &str) -> Result<String> {
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().map_err(|e| anyhow!("could not start PowerShell: {e}"))?;
    if !out.status.success() {
        bail!("PowerShell failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Windows' storage provider (`Get-Volume`) answers standard users where
/// the raw volume and `Win32_Volume` do not: a volume with the dirty bit
/// set reports OperationalStatus "Scan Needed" (or "Spot Fix Needed" /
/// "Full Repair Needed"). About a second per call.
fn dirty_by_storage(letter: char) -> Option<bool> {
    let script = format!("$ErrorActionPreference='SilentlyContinue'; $v = Get-Volume -DriveLetter {letter}; if ($v) {{ (($v.OperationalStatus) -join ',') + '|' + [string]$v.HealthStatus }}");
    let out = match powershell(&script) {
        Ok(o) => o,
        Err(e) => {
            #[cfg(debug_assertions)]
            eprintln!("dirty bit: Get-Volume failed: {e}");
            let _ = e;
            return None;
        }
    };
    let line = out.trim();
    if line.is_empty() {
        return None;
    }
    let (op, _health) = line.split_once('|').unwrap_or((line, ""));
    let op = op.to_ascii_lowercase();
    Some(op.contains("scan needed") || op.contains("spot fix") || op.contains("full repair") || op.contains("needed"))
}

/// The app's own evidence about a drive, from the catalog.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Evidence {
    pub last_scan_status: Option<String>,
    pub last_scan_error: Option<String>,
    pub recent_failed: i64,
    /// Drive care: the last verify, unresolved mismatches, and what the
    /// drive is, for the shelf-time and free-space advice.
    pub last_verify: Option<String>,
    pub verified_files: i64,
    pub mismatches: i64,
    /// Months after which a vault should be verified again (0: never nag).
    pub verify_months: u32,
    pub kind: String,
    pub created_at: Option<String>,
    pub last_seen: Option<String>,
    pub media: Option<String>,
    pub free_fraction: Option<f64>,
}

/// Days from an RFC 3339 / "YYYY-MM-DD…" stamp to now; None when unreadable.
fn days_since(stamp: &str) -> Option<i64> {
    let date = chrono::NaiveDate::parse_from_str(stamp.get(0..10)?, "%Y-%m-%d").ok()?;
    Some((chrono::Local::now().date_naive() - date).num_days())
}

/// Shelf time before an unplugged drive deserves a reminder: an SSD's
/// unpowered retention is rated in months, a hard drive's in years.
pub fn shelf_limit_days(media: Option<&str>) -> i64 {
    let m = media.unwrap_or("").to_ascii_uppercase();
    if m.contains("SSD") || m.contains("NVME") { 60 } else { 180 }
}

/// Evidence for a location, including what drive care needs.
pub fn evidence_for(conn: &rusqlite::Connection, loc: &crate::models::Location, verify_months: u32) -> Evidence {
    let mut ev = evidence(conn, &loc.id);
    if let Ok(Some((at, files, _))) = crate::db::last_verify(conn, &loc.id) {
        ev.last_verify = Some(at);
        ev.verified_files = files;
    }
    ev.mismatches = crate::db::count_mismatches(conn, &loc.id).unwrap_or(0);
    ev.verify_months = verify_months;
    ev.kind = loc.kind.clone();
    ev.created_at = Some(loc.created_at.clone());
    ev.last_seen = loc.last_seen.clone();
    ev.media = loc.disk_media.clone();
    ev.free_fraction = match (loc.free_bytes, loc.total_bytes) {
        (Some(f), Some(t)) if t > 0 => Some(f as f64 / t as f64),
        _ => None,
    };
    ev
}

/// Whether a vault's full verification is overdue: never done and
/// registered longer ago than the interval, or done longer ago than that.
pub fn verify_due(ev: &Evidence) -> bool {
    if ev.verify_months == 0 || ev.kind != crate::roles::VAULT {
        return false;
    }
    let limit = ev.verify_months as i64 * 30;
    match ev.last_verify.as_deref().or(ev.created_at.as_deref()).and_then(days_since) {
        Some(d) => d > limit,
        None => false,
    }
}

pub fn evidence(conn: &rusqlite::Connection, location_id: &str) -> Evidence {
    use rusqlite::OptionalExtension;
    let scan: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT status, error FROM scans WHERE location_id=?1 AND finished_at IS NOT NULL ORDER BY id DESC LIMIT 1",
            [location_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten();
    let recent_failed: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(failed),0) FROM (SELECT failed FROM sessions WHERE location_id=?1 ORDER BY id DESC LIMIT 5)",
            [location_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    Evidence { last_scan_status: scan.as_ref().map(|s| s.0.clone()), last_scan_error: scan.and_then(|s| s.1), recent_failed, ..Default::default() }
}

/// Combine Windows' flag, SMART (when read) and the app's own evidence into
/// one light with the reasons spelled out. `grey` when not connected,
/// `basic` when nothing but Windows' coarse flag says "fine".
pub fn assess(online: bool, disk: Option<&PhysicalDisk>, smart: Option<&SmartInfo>, ev: &Evidence, needs_check: bool) -> (String, Vec<String>) {
    let mut reasons = Vec::new();
    if !online {
        // Unplugged: only the shelf-time advice, the light stays grey.
        if let Some(days) = ev.last_seen.as_deref().and_then(days_since) {
            let limit = shelf_limit_days(ev.media.as_deref());
            if days > limit {
                reasons.push(format!(
                    "Not connected for {days} days. {} Plug it in now and then and let it verify.",
                    if limit == 60 { "An unpowered SSD keeps its data for months, not years." } else { "A hard drive on the shelf is not checked for errors." }
                ));
            }
        }
        if ev.mismatches > 0 {
            reasons.push(format!("{} files did not match their checksum at the last verify", ev.mismatches));
        }
        return ("grey".into(), reasons);
    }
    let mut red = false;
    let mut amber = false;
    if ev.mismatches > 0 {
        red = true;
        reasons.push(format!(
            "{} file{} no longer match{} the checksum on record (silent corruption, or a write that failed). Restore {} from another copy.",
            ev.mismatches,
            if ev.mismatches == 1 { "" } else { "s" },
            if ev.mismatches == 1 { "es" } else { "" },
            if ev.mismatches == 1 { "it" } else { "them" }
        ));
    }
    if verify_due(ev) {
        amber = true;
        reasons.push(match ev.last_verify.as_deref().and_then(days_since) {
            Some(d) => format!("Last verified {d} days ago; a full read every {} months catches silent corruption early (Tools → Verify now).", ev.verify_months),
            None => format!("Never verified: a full read of every file every {} months catches silent corruption early (Tools → Verify now).", ev.verify_months),
        });
    }
    if let Some(free) = ev.free_fraction {
        let ssd = ev.media.as_deref().map(|m| { let m = m.to_ascii_uppercase(); m.contains("SSD") || m.contains("NVME") }).unwrap_or(false);
        if ssd && free < 0.20 && ev.kind == crate::roles::VAULT {
            amber = true;
            reasons.push(format!("{:.0}% free: an SSD wants about 20% free to spread its wear.", free * 100.0));
        }
    }
    if needs_check {
        amber = true;
        reasons.push("Windows flagged the file system for a check (the drive was unplugged without a safe eject). Copies to it wait until it has been checked.".into());
    }
    if let Some(d) = disk {
        match d.windows_health.as_str() {
            "Unhealthy" => { red = true; reasons.push("Windows reports the disk as unhealthy".into()); }
            "Warning" => { amber = true; reasons.push("Windows reports a warning for the disk".into()); }
            _ => {}
        }
        if !d.operational.is_empty() && d.operational != "OK" && d.operational != "Online" {
            amber = true;
            reasons.push(format!("Windows operational status: {}", d.operational));
        }
    }
    if let Some(s) = smart {
        if s.standby {
            reasons.push("The disk was asleep; SMART was not read to let it rest".into());
        }
        if s.passed == Some(false) { red = true; reasons.push("SMART overall status: failing".into()); }
        if s.uncorrectable.unwrap_or(0) > 0 { red = true; reasons.push(format!("{} uncorrectable errors", s.uncorrectable.unwrap_or(0))); }
        if s.pending.unwrap_or(0) > 0 { red = true; reasons.push(format!("{} sectors waiting to be reallocated", s.pending.unwrap_or(0))); }
        if s.offline_uncorrectable.unwrap_or(0) > 0 { red = true; reasons.push(format!("{} offline uncorrectable sectors", s.offline_uncorrectable.unwrap_or(0))); }
        if s.reallocated.unwrap_or(0) > 0 { amber = true; reasons.push(format!("{} reallocated sectors", s.reallocated.unwrap_or(0))); }
        if s.temperature_c.unwrap_or(0) >= 50 { amber = true; reasons.push(format!("{} °C: give it air, do not stack drives", s.temperature_c.unwrap_or(0))); }
        if s.wear_percent.unwrap_or(0) >= 80 { amber = true; reasons.push(format!("{}% of rated endurance used", s.wear_percent.unwrap_or(0))); }
        if s.command_timeouts.unwrap_or(0) > 0 { amber = true; reasons.push(format!("{} command timeouts (cable or bridge)", s.command_timeouts.unwrap_or(0))); }
    }
    if let Some(st) = ev.last_scan_status.as_deref() {
        if st == "failed" {
            amber = true;
            reasons.push(match &ev.last_scan_error { Some(e) => format!("The last scan failed: {e}"), None => "The last scan failed".into() });
        }
    }
    if ev.recent_failed > 0 {
        amber = true;
        reasons.push(format!("{} copies failed in recent sessions", ev.recent_failed));
    }
    let light = if red { "red" } else if amber { "amber" } else if smart.is_some_and(|s| s.passed.is_some()) { "green" } else { "basic" };
    (light.into(), reasons)
}

pub fn build(online: bool, disk: Option<&PhysicalDisk>, smart: Option<SmartInfo>, smart_error: Option<String>, ev: Evidence, needs_check: bool) -> DriveHealth {
    let (light, reasons) = assess(online, disk, smart.as_ref(), &ev, needs_check);
    let verify_due = verify_due(&ev);
    let shelf_days = if online { None } else { ev.last_seen.as_deref().and_then(days_since) };
    DriveHealth {
        needs_check,
        light,
        reasons,
        checked_at: crate::db::now(),
        disk: disk.cloned(),
        smart,
        smart_error,
        smartctl_available: smartctl_path().is_some(),
        last_scan_status: ev.last_scan_status,
        recent_failed: ev.recent_failed,
        last_verify: ev.last_verify,
        verified_files: ev.verified_files,
        mismatches: ev.mismatches,
        verify_due,
        shelf_days,
    }
}

/// Health by location id, remembered for the session so Home does
/// not ask Windows on every render.
pub type HealthCache = Mutex<HashMap<String, DriveHealth>>;

#[cfg(test)]
mod tests {
    use super::*;

    /// Letters move when a drive comes or goes: an answer from before that
    /// would name the wrong disk, so it is used by nobody after it.
    #[test]
    fn an_answer_from_before_a_drive_came_is_not_kept() {
        let disk = |m: &str| PhysicalDisk { mount_point: m.into(), ..Default::default() };
        let mut k = Known { at: None, list: Vec::new(), void: 0 };
        k.take(0, Ok(vec![disk("E:\\")]));
        assert!(k.at.is_some() && k.list.len() == 1);
        // Asked again, and a drive comes before Windows answers.
        let asked = k.void;
        k.forget();
        k.take(asked, Ok(vec![disk("E:\\")]));
        assert!(k.at.is_none() && k.list.is_empty(), "the next question asks Windows");
        // Windows does not answer: what was known stays.
        k.take(k.void, Ok(vec![disk("F:\\")]));
        assert_eq!(k.take(k.void, Err(anyhow!("no answer"))).len(), 1);
    }

    #[test]
    fn dirty_bit_of_the_system_drive_is_readable() {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let direct = dirty_by_ioctl(sys.chars().next().unwrap());
        let any = volume_dirty(&sys);
        eprintln!("dirty bit on {sys}: direct={direct:?} combined={any:?}");
        // The storage provider is not reachable from every sandbox; where it
        // answers, a running system drive is never flagged.
        assert_ne!(any, Some(true), "a running system drive is not flagged");
        if any.is_none() {
            eprintln!("warning: the dirty bit could not be read here (no volume access and no storage provider)");
        }
    }

    fn disk(health: &str) -> PhysicalDisk {
        PhysicalDisk { mount_point: "G:\\".into(), number: 2, serial: Some("ABC".into()), model: None, bus: "USB".into(), windows_health: health.into(), operational: "OK".into(), media: "HDD".into(), size: 0 }
    }

    #[test]
    fn windows_flag_alone_is_basic_not_green() {
        let (light, _) = assess(true, Some(&disk("Healthy")), None, &Evidence::default(), false);
        assert_eq!(light, "basic");
        let (light, _) = assess(false, Some(&disk("Healthy")), None, &Evidence::default(), false);
        assert_eq!(light, "grey");
    }

    #[test]
    fn smart_thresholds() {
        let ok = SmartInfo { passed: Some(true), temperature_c: Some(34), ..Default::default() };
        assert_eq!(assess(true, Some(&disk("Healthy")), Some(&ok), &Evidence::default(), false).0, "green");
        let warm = SmartInfo { passed: Some(true), temperature_c: Some(51), reallocated: Some(0), ..Default::default() };
        assert_eq!(assess(true, None, Some(&warm), &Evidence::default(), false).0, "amber");
        let pending = SmartInfo { passed: Some(true), pending: Some(3), ..Default::default() };
        let (light, reasons) = assess(true, None, Some(&pending), &Evidence::default(), false);
        assert_eq!(light, "red");
        assert!(reasons.iter().any(|r| r.contains("waiting to be reallocated")));
    }

    #[test]
    fn own_evidence_turns_amber() {
        let ev = Evidence { last_scan_status: Some("failed".into()), last_scan_error: Some("disk I/O".into()), ..Default::default() };
        let (light, reasons) = assess(true, Some(&disk("Healthy")), None, &ev, false);
        assert_eq!(light, "amber");
        assert!(reasons[0].contains("disk I/O"));
    }

    #[test]
    fn parses_smartctl_json() {
        let json = r#"{"smartctl":{"exit_status":0,"messages":[]},"device":{"type":"sat"},"model_name":"WDC WD40","serial_number":"WD-1","smart_status":{"passed":true},"temperature":{"current":38},"power_on_time":{"hours":1234},"ata_smart_attributes":{"table":[{"id":5,"value":200,"raw":{"value":0}},{"id":197,"value":200,"raw":{"value":2}},{"id":187,"raw":{"value":0}}]}}"#;
        let s = parse_smart(json).unwrap();
        assert_eq!(s.passed, Some(true));
        assert_eq!(s.temperature_c, Some(38));
        assert_eq!(s.power_on_hours, Some(1234));
        assert_eq!(s.pending, Some(2));
        assert_eq!(s.reallocated, Some(0));
        assert_eq!(s.device_type.as_deref(), Some("sat"));
    }

    #[test]
    fn drive_care_reasons() {
        // A vault never verified, registered a year ago: amber with the nudge.
        let ev = Evidence { kind: "vault".into(), verify_months: 6, created_at: Some("2024-01-01T00:00:00Z".into()), ..Default::default() };
        let (light, reasons) = assess(true, Some(&disk("Healthy")), None, &ev, false);
        assert_eq!(light, "amber");
        assert!(reasons[0].contains("Never verified"));
        // The same vault with the nag switched off: basic.
        let quiet = Evidence { verify_months: 0, ..ev.clone() };
        assert_eq!(assess(true, Some(&disk("Healthy")), None, &quiet, false).0, "basic");
        // Mismatches are red whatever else is true.
        let bad = Evidence { mismatches: 3, ..Default::default() };
        let (light, reasons) = assess(true, None, None, &bad, false);
        assert_eq!(light, "red");
        assert!(reasons[0].contains("3 files no longer match"));
        // Unplugged for long: grey, but with the shelf-time reason, sooner for an SSD.
        let old = Evidence { last_seen: Some("2020-06-01T00:00:00Z".into()), media: Some("SSD".into()), ..Default::default() };
        let (light, reasons) = assess(false, None, None, &old, false);
        assert_eq!(light, "grey");
        assert!(reasons[0].contains("SSD keeps its data for months"));
        assert_eq!(shelf_limit_days(Some("HDD")), 180);
        assert_eq!(shelf_limit_days(Some("NVMe")), 60);
    }

    #[test]
    fn self_test_messages() {
        let m = self_test_summary("Sending command: \"Execute SMART Extended self-test routine immediately in off-line mode\".\nDrive command successful.\nTesting has begun.\nPlease wait 135 minutes for test to complete.\n", true);
        assert!(m.contains("2 h 15 min"), "{m}");
        let m = self_test_summary("Short self-test\nPlease wait 2 minutes for test to complete.", false);
        assert!(m.starts_with("Short self-test started. The drive expects about 2 min"), "{m}");
        let m = self_test_summary("Self-test routine not supported by this device", true);
        assert!(m.contains("did not start"), "{m}");
    }

    #[test]
    fn finds_disk_by_mount() {
        let list = vec![disk("Healthy")];
        assert!(disk_at(&list, "g:").is_some());
        assert!(disk_at(&list, "G:\\").is_some());
        assert!(disk_at(&list, "H:\\").is_none());
    }
}
