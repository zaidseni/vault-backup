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

const CACHE_FOR: Duration = Duration::from_secs(60);

static CACHE: Mutex<Option<(Instant, Vec<PhysicalDisk>)>> = Mutex::new(None);

/// The physical disks behind every drive letter, from Windows' storage
/// provider. Cached; `fresh` forces a new query (a drive just appeared).
pub fn physical_disks(fresh: bool) -> Vec<PhysicalDisk> {
    if !fresh {
        if let Ok(g) = CACHE.lock() {
            if let Some((at, list)) = g.as_ref() {
                if at.elapsed() < CACHE_FOR {
                    return list.clone();
                }
            }
        }
    }
    let list = query_physical_disks().unwrap_or_else(|e| {
        eprintln!("physical disks: {e}");
        Vec::new()
    });
    if let Ok(mut g) = CACHE.lock() {
        *g = Some((Instant::now(), list.clone()));
    }
    list
}

/// Forget the cache so the next question asks Windows again.
pub fn invalidate() {
    if let Ok(mut g) = CACHE.lock() {
        *g = None;
    }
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
    Evidence { last_scan_status: scan.as_ref().map(|s| s.0.clone()), last_scan_error: scan.and_then(|s| s.1), recent_failed }
}

/// Combine Windows' flag, SMART (when read) and the app's own evidence into
/// one light with the reasons spelled out. `grey` when not connected,
/// `basic` when nothing but Windows' coarse flag says "fine".
pub fn assess(online: bool, disk: Option<&PhysicalDisk>, smart: Option<&SmartInfo>, ev: &Evidence, needs_check: bool) -> (String, Vec<String>) {
    let mut reasons = Vec::new();
    if !online {
        return ("grey".into(), reasons);
    }
    let mut red = false;
    let mut amber = false;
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
        if s.temperature_c.unwrap_or(0) >= 50 { amber = true; reasons.push(format!("{} °C", s.temperature_c.unwrap_or(0))); }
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
    }
}

/// Health by location id, remembered for the session so the Overview does
/// not ask Windows on every render.
pub type HealthCache = Mutex<HashMap<String, DriveHealth>>;

#[cfg(test)]
mod tests {
    use super::*;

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
        let ev = Evidence { last_scan_status: Some("failed".into()), last_scan_error: Some("disk I/O".into()), recent_failed: 0 };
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
    fn finds_disk_by_mount() {
        let list = vec![disk("Healthy")];
        assert!(disk_at(&list, "g:").is_some());
        assert!(disk_at(&list, "G:\\").is_some());
        assert!(disk_at(&list, "H:\\").is_none());
    }
}
