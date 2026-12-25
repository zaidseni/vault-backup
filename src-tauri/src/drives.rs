//! Drive tools (docs/DESIGN-v3-draft.md §4.3): label, check, convert
//! FAT32 to NTFS, format. Everything runs through the elevated worker so the
//! user sees one administrator prompt per operation. Guards live here and
//! are checked in the app before the prompt: the Windows drive and any
//! registered vault, staging drive or cloud folder are refused until the
//! location is retired or removed.

use crate::db;
use crate::models::*;
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DriveOp {
    Label { letter: String, label: String },
    Check { letter: String, fix: bool },
    Convert { letter: String },
    /// `job`: a registered drive, whose files are safe elsewhere (see
    /// `reformat.rs`).
    Format {
        letter: String,
        fs: String,
        label: String,
        quick: bool,
        #[serde(default)]
        job: Option<String>,
    },
}

impl DriveOp {
    pub fn letter(&self) -> &str {
        match self {
            DriveOp::Label { letter, .. } | DriveOp::Check { letter, .. } | DriveOp::Convert { letter } | DriveOp::Format { letter, .. } => letter,
        }
    }
    pub fn describe(&self) -> String {
        match self {
            DriveOp::Label { letter, label } => format!("rename {letter}: to \"{label}\""),
            DriveOp::Check { letter, fix: false } => format!("check {letter}: for errors"),
            DriveOp::Check { letter, fix: true } => format!("check {letter}: and repair errors"),
            DriveOp::Convert { letter } => format!("convert {letter}: from FAT32 to NTFS"),
            DriveOp::Format { letter, fs, quick, .. } => format!("{}format {letter}: as {fs}", if *quick { "quick " } else { "fully " }),
        }
    }
}

/// A single drive letter, upper case, without the colon.
fn letter(s: &str) -> Result<char> {
    let t = s.trim().trim_end_matches('\\').trim_end_matches(':').to_uppercase();
    let mut chars = t.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Ok(c),
        _ => bail!("'{s}' is not a drive letter"),
    }
}

fn system_letter() -> Option<char> {
    std::env::var("SystemDrive").ok().and_then(|s| s.chars().next()).map(|c| c.to_ascii_uppercase())
}

/// Facts about a drive the tools panel shows: file system, label and what
/// is allowed.
pub fn info(conn: Option<&rusqlite::Connection>, drive: &str) -> Result<DriveToolsInfo> {
    let l = letter(drive)?;
    let root = format!("{l}:\\");
    let (fs, label) = volume_facts(&root);
    let disk = crate::locations::list_disks().into_iter().find(|d| d.mount_point.to_uppercase().starts_with(&format!("{l}:")));
    let mut blockers = Vec::new();
    if Some(l) == system_letter() {
        blockers.push("This is the Windows drive".to_string());
    }
    if let Some(exe) = std::env::current_exe().ok().and_then(|p| p.to_str().map(|s| s.to_uppercase())) {
        if exe.starts_with(&format!("{l}:")) && Some(l) != system_letter() {
            blockers.push("Vault Backup is running from this drive".to_string());
        }
    }
    let registered = match conn {
        Some(c) => db::list_locations(c)?,
        None => Vec::new(),
    };
    let mut roles = Vec::new();
    for loc in registered {
        let kind = loc.kind.as_str();
        if loc.root_path.to_uppercase().starts_with(&format!("{l}:")) && matches!(kind, "vault" | "staging" | "cloud" | "device") {
            let role = match kind {
                "vault" => "a vault",
                "staging" => "the staging drive",
                "cloud" => "a cloud folder",
                _ => "a device",
            };
            roles.push(format!("Registered as {role} \"{}\"", loc.name));
        }
    }
    Ok(DriveToolsInfo {
        letter: l.to_string(),
        root,
        name: disk.as_ref().map(|d| d.name.clone()).unwrap_or_default(),
        label,
        file_system: fs.clone(),
        total_bytes: disk.as_ref().map(|d| d.total_bytes as i64).unwrap_or(0),
        free_bytes: disk.as_ref().map(|d| d.free_bytes as i64).unwrap_or(0),
        removable: disk.as_ref().map(|d| d.removable).unwrap_or(false),
        can_convert: fs.eq_ignore_ascii_case("FAT32") || fs.eq_ignore_ascii_case("FAT"),
        blockers,
        registered: roles,
    })
}

/// (file system, label) of a volume root, through GetVolumeInformationW.
#[cfg(windows)]
pub fn volume_facts(root: &str) -> (String, String) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let root_w: Vec<u16> = std::ffi::OsStr::new(root).encode_wide().chain(std::iter::once(0)).collect();
    let mut name = [0u16; 261];
    let mut fs = [0u16; 261];
    let mut serial = 0u32;
    let mut max_len = 0u32;
    let mut flags = 0u32;
    // SAFETY: every buffer is sized as declared and outlives the call.
    let ok = unsafe { GetVolumeInformationW(root_w.as_ptr(), name.as_mut_ptr(), name.len() as u32, &mut serial, &mut max_len, &mut flags, fs.as_mut_ptr(), fs.len() as u32) };
    if ok == 0 {
        return (String::new(), String::new());
    }
    let s = |buf: &[u16]| String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]);
    (s(&fs), s(&name))
}

#[cfg(not(windows))]
pub fn volume_facts(_root: &str) -> (String, String) {
    (String::new(), String::new())
}

/// Can Windows make this type on a drive this large?
pub fn type_fits(fs: &str, total: i64) -> Result<()> {
    if !matches!(fs.to_uppercase().as_str(), "NTFS" | "EXFAT" | "FAT32") {
        bail!("Format as NTFS, exFAT or FAT32");
    }
    if fs.eq_ignore_ascii_case("FAT32") && total > 32 * 1024 * 1024 * 1024 {
        bail!("Windows formats FAT32 only up to 32 GB; use exFAT for a larger drive");
    }
    Ok(())
}

/// A name as Windows can show it for a drive of this type.
pub fn label_for(name: &str, fs: &str) -> String {
    // PowerShell takes the curly quotes for straight ones.
    let clean: String = name.chars().filter(|c| !c.is_control() && !"*?/\\|.,;:+=[]<>\"\u{2018}\u{2019}\u{201A}\u{201B}".contains(*c)).collect();
    let room = if fs.eq_ignore_ascii_case("NTFS") { 32 } else { 11 };
    let mut out = String::new();
    for c in clean.trim().chars() {
        if out.encode_utf16().count() + c.len_utf16() > room {
            break;
        }
        out.push(c);
    }
    out.trim_end().to_string()
}

/// Give the drive the name the app has for it, without a prompt where
/// Windows allows that.
pub fn match_label(conn: &rusqlite::Connection, drive: &str, name: &str) -> Result<String> {
    let i = info(Some(conn), drive)?;
    let label = label_for(name, &i.file_system);
    if label.is_empty() || i.label == label || (i.label.eq_ignore_ascii_case(&label) && !i.file_system.eq_ignore_ascii_case("NTFS")) {
        return Ok(label);
    }
    let op = DriveOp::Label { letter: i.letter, label: label.clone() };
    guard(Some(conn), &op, None)?;
    if run(&op).is_err() {
        run_as_admin(conn, op, None)?;
    }
    Ok(label)
}

/// Refuse what must never run, before any prompt. `typed` is what the user
/// typed to confirm a format: the drive's label, or its letter when it has
/// none.
pub fn guard(conn: Option<&rusqlite::Connection>, op: &DriveOp, typed: Option<&str>) -> Result<DriveToolsInfo> {
    let i = info(conn, op.letter())?;
    if !i.blockers.is_empty() {
        bail!("{}", i.blockers.join(". "));
    }
    if let DriveOp::Format { fs, job: Some(id), .. } = op {
        type_fits(fs, i.total_bytes)?;
        let c = conn.ok_or_else(|| anyhow!("the app's record cannot be read, so nothing says the files are safe"))?;
        crate::reformat::may_format(c, id, letter(op.letter())?, fs, typed)?;
        return Ok(i);
    }
    // A name and a check take nothing away.
    if !i.registered.is_empty() && matches!(op, DriveOp::Format { .. } | DriveOp::Convert { .. }) {
        bail!("{}: change its type from its own panel", i.registered.join(". "));
    }
    if let DriveOp::Format { fs, .. } = op {
        type_fits(fs, i.total_bytes)?;
        // A bare letter is too easy to type by reflex: an unlabeled drive
        // takes the word FORMAT instead.
        let expected = if i.label.is_empty() { "FORMAT".to_string() } else { i.label.clone() };
        if typed.map(|t| t.trim().eq_ignore_ascii_case(&expected)) != Some(true) {
            bail!("Type {} to confirm the format", if i.label.is_empty() { "FORMAT".to_string() } else { format!("the drive's name ({expected})") });
        }
    }
    if let DriveOp::Convert { .. } = op {
        if !i.can_convert {
            bail!("Only FAT32 can be converted in place; {} cannot (back up, format as NTFS, copy back)", if i.file_system.is_empty() { "this drive".to_string() } else { i.file_system.clone() });
        }
    }
    Ok(i)
}

/// Do the operation in this process. Called by the elevated worker.
pub fn run(op: &DriveOp) -> Result<String> {
    let l = letter(op.letter())?;
    match op {
        DriveOp::Label { label, .. } => set_label(l, label),
        DriveOp::Check { fix, .. } => {
            let args = if *fix { vec![format!("{l}:"), "/f".into(), "/x".into()] } else { vec![format!("{l}:"), "/scan".into()] };
            let (out, code) = run_tool("chkdsk", &args, None)?;
            let lower = out.to_lowercase();
            if lower.contains("next time the system restarts") || lower.contains("volume is in use") || lower.contains("cannot lock") {
                bail!("chkdsk could not take {l}: for itself (a window or program is using it). Close them and try again.\n{}", tail(&out, 10));
            }
            // chkdsk exit codes: 0 clean, 1 errors fixed, 2 cleanup done or
            // needed, 3 errors found and not fixed / could not run.
            match code {
                0 => Ok(format!("No problems found on {l}:.\n{}", tail(&out, 25))),
                1 => Ok(format!("Problems were found on {l}: and fixed.\n{}", tail(&out, 25))),
                2 if *fix => Ok(format!("Disk cleanup was performed on {l}:.\n{}", tail(&out, 25))),
                2 => Ok(format!("chkdsk found things to repair on {l}:. Run it again with Fix.\n{}", tail(&out, 25))),
                _ => bail!("chkdsk found problems on {l}: it could not fix (code {code}).\n{}", tail(&out, 25)),
            }
        }
        DriveOp::Convert { .. } => {
            let (_, label) = volume_facts(&format!("{l}:\\"));
            // convert asks for the current label when there is one, and may
            // ask to force a dismount; answer both.
            let answers = format!("{label}\r\nY\r\nY\r\n");
            let (out, _) = run_tool("convert", &[format!("{l}:"), "/FS:NTFS".into(), "/X".into()], Some(&answers))?;
            Ok(tail(&out, 25))
        }
        DriveOp::Format { fs, label, quick, .. } => {
            let mut script = format!(
                "$ErrorActionPreference='Stop'; Format-Volume -DriveLetter '{l}' -FileSystem {} -NewFileSystemLabel '{}' -Force -Confirm:$false",
                fs.to_uppercase(),
                label_for(label, fs).replace('\'', "''")
            );
            if !*quick {
                script.push_str(" -Full");
            }
            script.push_str(" | Format-List DriveLetter, FileSystemLabel, FileSystem, Size, SizeRemaining | Out-String");
            let (out, _) = run_tool("powershell", &["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), script], None)?;
            Ok(format!("Formatted {l}: as {}.\n{}", fs.to_uppercase(), tail(&out, 12)))
        }
    }
}

#[cfg(windows)]
fn set_label(l: char, label: &str) -> Result<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::SetVolumeLabelW;
    let root: Vec<u16> = std::ffi::OsStr::new(&format!("{l}:\\")).encode_wide().chain(std::iter::once(0)).collect();
    let name: Vec<u16> = std::ffi::OsStr::new(label.trim()).encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let ok = unsafe { SetVolumeLabelW(root.as_ptr(), name.as_ptr()) };
    if ok == 0 {
        return Err(anyhow!("{}", std::io::Error::last_os_error()));
    }
    Ok(format!("{l}: is now called \"{}\"", label.trim()))
}

#[cfg(not(windows))]
fn set_label(_l: char, _label: &str) -> Result<String> {
    bail!("Only on Windows")
}

/// Console tools write in the OEM code page, not UTF-8.
#[cfg(windows)]
fn decode_console(bytes: &[u8]) -> String {
    if bytes.is_ascii() {
        return String::from_utf8_lossy(bytes).to_string();
    }
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
    let len = bytes.len() as i32;
    // SAFETY: the pointer and length describe `bytes`; the first call sizes
    // the buffer the second call fills.
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if n <= 0 {
        return String::from_utf8_lossy(bytes).to_string();
    }
    let mut wide = vec![0u16; n as usize];
    let n = unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), n) };
    if n <= 0 {
        return String::from_utf8_lossy(bytes).to_string();
    }
    String::from_utf16_lossy(&wide[..n as usize])
}

#[cfg(not(windows))]
fn decode_console(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

/// Output and exit code; fails on a non-zero code except for chkdsk, whose
/// codes the caller reads.
fn run_tool(program: &str, args: &[String], stdin_text: Option<&str>) -> Result<(String, i32)> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.stdin(if stdin_text.is_some() { Stdio::piped() } else { Stdio::null() });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| anyhow!("could not start {program}: {e}"))?;
    if let (Some(text), Some(mut stdin)) = (stdin_text, child.stdin.take()) {
        let _ = stdin.write_all(text.as_bytes());
    }
    let out = child.wait_with_output()?;
    let mut text = decode_console(&out.stdout);
    let err = decode_console(&out.stderr);
    if !err.trim().is_empty() {
        text.push('\n');
        text.push_str(&err);
    }
    let code = out.status.code().unwrap_or(-1);
    if !out.status.success() && program != "chkdsk" {
        bail!("{program} failed (code {code}):\n{}", tail(&text, 15));
    }
    Ok((text, code))
}

/// The last `n` non-empty lines, for a readable report.
fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

/// Run a drive tool as administrator, after the guards.
pub fn run_as_admin(conn: &rusqlite::Connection, op: DriveOp, typed: Option<&str>) -> Result<String> {
    guard(Some(conn), &op, typed)?;
    let r = crate::worker::run_elevated(&crate::worker::WorkerJob::Drive { op: op.clone(), typed: typed.map(str::to_string) })?;
    if r.ok {
        Ok(r.message)
    } else {
        bail!("Could not {}: {}", op.describe(), r.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_guards_and_tail() {
        assert_eq!(letter("e:\\").unwrap(), 'E');
        assert_eq!(letter("E").unwrap(), 'E');
        assert!(letter("E:\\Pictures").is_err());
        assert_eq!(tail("a\n\nb\nc\n", 2), "b\nc");
        let op = DriveOp::Format { letter: "Q".into(), fs: "ntfs".into(), label: "x".into(), quick: true, job: None };
        assert_eq!(op.describe(), "quick format Q: as ntfs");
        let dir = std::env::temp_dir().join(format!("vault-backup-drives-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = db::Db::open(&dir).unwrap();
        let c = db.conn().unwrap();
        // The Windows drive is always refused.
        if let Some(sys) = system_letter() {
            let e = guard(Some(&c), &DriveOp::Label { letter: sys.to_string(), label: "x".into() }, None).unwrap_err().to_string();
            assert!(e.contains("Windows drive"), "{e}");
            // The worker re-checks without a catalog too.
            let e = guard(None, &DriveOp::Format { letter: sys.to_string(), fs: "ntfs".into(), label: "x".into(), quick: true, job: None }, Some("C")).unwrap_err().to_string();
            assert!(e.contains("Windows drive"), "{e}");
        }
        // A format needs the typed name (Q: does not exist here, so its
        // "name" is the letter).
        let e = guard(Some(&c), &op, Some("wrong")).unwrap_err().to_string();
        assert!(e.contains("Type FORMAT") || e.contains("Type the drive's name"), "{e}");
        // No label: the word FORMAT confirms; the bare letter no longer does.
        if guard(Some(&c), &op, Some("Q")).is_ok() {
            panic!("a bare letter must not confirm a format");
        }
        let e = guard(Some(&c), &DriveOp::Format { letter: "Q".into(), fs: "hfs".into(), label: "x".into(), quick: true, job: None }, Some("Q")).unwrap_err().to_string();
        assert!(e.contains("NTFS, exFAT or FAT32"), "{e}");
    }
}
