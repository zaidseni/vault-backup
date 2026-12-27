//! Sorting files into subfolders and giving them names that sort
//! (docs/DESIGN-v10-map.md, 4). Fixed rules over what is on record: no file
//! is opened, nothing is asked of the internet, and a drive may be away. Only
//! loose files are proposed; a folder the owner named stays as it is. What is
//! agreed to becomes an approved move within one drive.

use crate::approvals::Seen;
use crate::keep::{self, Copy, Keep};
use crate::models::*;
use crate::suggest::{self, Item, Kind};
use crate::{db, library, planned, roles};
use anyhow::{bail, Result};
use chrono::{Datelike, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};

/// A subfolder of the system: its key, where it is, its name, an example.
pub struct Sort {
    pub key: &'static str,
    pub folder: &'static str,
    pub label: &'static str,
    pub from: &'static str,
    pub to: &'static str,
    /// By year below it.
    years: bool,
}

const fn s(key: &'static str, folder: &'static str, label: &'static str, from: &'static str, to: &'static str, years: bool) -> Sort {
    Sort { key, folder, label, from, to, years }
}

pub const SORTS: [Sort; 29] = [
    s("photos", "Pictures/Photos", "Photos", "IMG_20260514_183205.jpg", "2026/2026-05-14 18.32.05.jpg", true),
    s("screenshots", "Pictures/Screenshots", "Screenshots", "Screenshot_20260514-183205.png", "2026/2026-05-14 18.32.05.png", true),
    s("received", "Pictures/Received", "Received pictures", "IMG-20260514-WA0003.jpg", "2026/2026-05-14 WA0003.jpg", true),
    s("wallpapers", "Pictures/Wallpapers", "Wallpapers", "wallpaper lake.jpg", "wallpaper lake.jpg", false),
    s("graphics", "Pictures/Graphics", "Graphics", "logo.svg", "logo.svg", false),
    s("films", "Movies/Films", "Films", "Some.Film.2019.1080p.mkv", "Some Film (2019)/Some Film (2019).mkv", false),
    s("series", "Movies/Series", "Series", "some.show.s01e02.mkv", "some show/Season 01/some show S01E02.mkv", false),
    s("anime", "Movies/Anime", "Anime", "[Group] Some Show - 02.mkv", "Some Show/Season 01/Some Show S01E02.mkv", false),
    s("clips", "Videos/Clips", "Own videos", "VID_20260514_183205.mp4", "2026/2026-05-14 18.32.05.mp4", true),
    s("received_videos", "Videos/Received", "Received videos", "VID-20260514-WA0001.mp4", "2026/2026-05-14 WA0001.mp4", true),
    s("recordings", "Videos/Screen recordings", "Screen recordings", "Screen Recording 2026-05-14 183205.mp4", "2026/2026-05-14 18.32.05.mp4", true),
    s("songs", "Music/Songs", "Songs", "Artist - Title.mp3", "Artist - Title.mp3", false),
    s("albums", "Music/Albums", "Albums", "", "", false),
    s("audiobooks", "Music/Audiobooks", "Audiobooks", "Some Book.m4b", "Some Book.m4b", false),
    s("podcasts", "Music/Podcasts", "Podcasts", "Podcast 12.mp3", "Podcast 12.mp3", false),
    s("voice", "Music/Voice notes", "Voice notes", "PTT-20260514-WA0001.opus", "2026-05-14 WA0001.opus", false),
    s("finance", "Documents/Finance", "Finance", "invoice 14-05-2026.pdf", "2026-05-14 invoice.pdf", false),
    s("contracts", "Documents/Contracts", "Contracts", "contract_2026-05-14.pdf", "2026-05-14 contract.pdf", false),
    s("personal", "Documents/Personal", "Personal papers", "cv.docx", "cv.docx", false),
    s("health", "Documents/Health", "Health", "vaccine 2026-05-14.pdf", "2026-05-14 vaccine.pdf", false),
    s("studies", "Documents/Studies", "Studies", "lecture 3.pdf", "lecture 3.pdf", false),
    s("work", "Documents/Work", "Work", "meeting 20260514.docx", "2026-05-14 meeting.docx", false),
    s("manuals", "Documents/Manuals", "Manuals", "camera manual.pdf", "camera manual.pdf", false),
    s("books", "Documents/Books", "Books", "Some Book.epub", "Some Book.epub", false),
    s("installers", "Software/Installers", "Programs", "setup.exe", "setup.exe", false),
    s("phone_apps", "Software/Phone apps", "Phone apps", "app.apk", "app.apk", false),
    s("disc_images", "Software/Disc images", "Disc images", "system.iso", "system.iso", false),
    s("archives", "Others/Archives", "Archives", "old.zip", "old.zip", false),
    s("models", "Others/3D models", "3D models", "part.stl", "part.stl", false),
];

pub fn sort(key: &str) -> Option<&'static Sort> {
    SORTS.iter().find(|s| s.key == key)
}

/// What a file is, by its name, and the name it would get.
#[derive(Debug, Clone, PartialEq)]
struct Known {
    key: &'static str,
    /// Folders below the one of the sort.
    below: String,
    /// The new name without the type, when one follows from the old one.
    stem: Option<String>,
}

fn known(key: &'static str) -> Option<Known> {
    Some(Known { key, below: String::new(), stem: None })
}

// ------------------------------------------------------------ dates in names

#[derive(Debug, Clone, PartialEq)]
struct Dated {
    date: NaiveDate,
    time: Option<String>,
    /// The name without them.
    rest: String,
}

/// A date (and time) written in a name. Never a guess: 03-04-2026 could be
/// two days, and is none.
fn dated(stem: &str) -> Option<Dated> {
    let c: Vec<char> = stem.chars().collect();
    let digits = |at: usize, n: usize| -> Option<i32> { (at + n <= c.len() && c[at..at + n].iter().all(char::is_ascii_digit)).then(|| c[at..at + n].iter().collect::<String>().parse().ok()).flatten() };
    let digit = |at: usize| c.get(at).is_some_and(char::is_ascii_digit);
    let sep = |at: usize| c.get(at).filter(|x| matches!(x, '-' | '.' | '_' | ' ')).copied();
    let valid = |y: i32, m: i32, d: i32| if (1970..=2099).contains(&y) { NaiveDate::from_ymd_opt(y, m as u32, d as u32) } else { None };
    for i in 0..c.len() {
        if !digit(i) || (i > 0 && digit(i - 1)) {
            continue;
        }
        let long = (|| {
            let (a, b) = (sep(i + 4)?, sep(i + 7)?);
            (a == b && !digit(i + 10)).then_some(())?;
            Some((valid(digits(i, 4)?, digits(i + 5, 2)?, digits(i + 8, 2)?)?, i + 10))
        })();
        let short = || (!digit(i + 8)).then(|| Some((valid(digits(i, 4)?, digits(i + 4, 2)?, digits(i + 6, 2)?)?, i + 8))).flatten();
        let turned = || {
            let (a, b) = (sep(i + 2)?, sep(i + 5)?);
            let (d, m) = (digits(i, 2)?, digits(i + 3, 2)?);
            (a == b && !digit(i + 10) && (d > 12 || d == m)).then_some(())?;
            Some((valid(digits(i + 6, 4)?, m, d)?, i + 10))
        };
        let Some((date, end)) = long.or_else(short).or_else(turned) else { continue };
        // " at ", "T", or one or two marks, then the time.
        let mut t = end;
        if c[t.min(c.len())..].iter().take(4).collect::<String>().eq_ignore_ascii_case(" at ") {
            t += 4;
        } else {
            let from = t;
            while t < c.len() && t - from < 3 && matches!(c[t], '-' | '_' | ' ' | 'T') {
                t += 1;
            }
        }
        let clock = |h: i32, m: i32, s: i32| (t > end && h < 24 && m < 60 && s < 60).then(|| format!("{h:02}.{m:02}.{s:02}"));
        let close = (|| {
            let time = clock(digits(t, 2)?, digits(t + 2, 2)?, digits(t + 4, 2)?)?;
            // Thousandths belong to the time, a longer number does not.
            let more = (t + 6..c.len()).take_while(|k| digit(*k)).count();
            matches!(more, 0 | 3).then_some((time, t + 6 + more))
        })();
        let apart = || {
            let marks = |at: usize| c.get(at).is_some_and(|x| matches!(x, '.' | '-' | '_' | ':'));
            (marks(t + 2) && marks(t + 5) && !digit(t + 8)).then_some(())?;
            Some((clock(digits(t, 2)?, digits(t + 3, 2)?, digits(t + 6, 2)?)?, t + 8))
        };
        let (time, end) = close.or_else(apart).map_or((None, end), |(t, e)| (Some(t), e));
        let rest: String = c[..i].iter().chain(&[' ']).chain(&c[end..]).collect();
        return Some(Dated { date, time, rest: words(&rest) });
    }
    None
}

/// Without marks at the ends and double spaces; the words stay as they are.
fn words(s: &str) -> String {
    let s: String = s.chars().map(|c| if c == '_' { ' ' } else { c }).collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ").trim_matches(|c: char| matches!(c, ' ' | '-' | '.' | ',' | '(' | '[')).to_string()
}

fn date_first(d: &Dated, rest: &str) -> String {
    let when = d.time.as_ref().map_or(d.date.to_string(), |t| format!("{} {t}", d.date));
    if rest.is_empty() { when } else { format!("{when} {rest}") }
}

// ------------------------------------------------------------ what a file is

/// Lower case, without accents: "Fatura Março" and "fatura marco" are one.
/// Letter for letter, so that a place in one is the same place in the other.
fn plain(s: &str) -> String {
    s.chars()
        .map(|c| match c.to_lowercase().next().unwrap_or(c) {
            '\u{e0}'..='\u{e5}' => 'a',
            '\u{e8}'..='\u{eb}' => 'e',
            '\u{ec}'..='\u{ef}' => 'i',
            '\u{f2}'..='\u{f6}' => 'o',
            '\u{f9}'..='\u{fc}' => 'u',
            '\u{e7}' => 'c',
            '\u{f1}' => 'n',
            c => c,
        })
        .collect()
}

const WORDS: [(&str, &[&str]); 7] = [
    ("finance", &["invoice", "invoices", "fatura", "faturas", "factura", "receipt", "receipts", "recibo", "recibos", "payslip", "holerite", "contracheque", "tax", "taxes", "imposto", "irpf", "boleto", "nfe", "extrato", "comprovante", "statement", "budget", "orcamento", "payment", "pagamento"]),
    ("contracts", &["contract", "contracts", "contrato", "contratos", "agreement", "lease", "aluguel", "nda", "procuracao"]),
    ("personal", &["passport", "passaporte", "cv", "resume", "curriculo", "curriculum", "certidao", "visa", "visto", "cnh", "rg", "cpf"]),
    ("health", &["medical", "exame", "exames", "prescription", "prescricao", "vaccine", "vaccination", "vacina", "laudo", "atestado", "diagnosis"]),
    ("studies", &["thesis", "tese", "dissertation", "dissertacao", "assignment", "lecture", "homework", "syllabus", "aula", "aulas", "tcc", "monografia"]),
    ("work", &["meeting", "minutes", "proposal", "proposta", "reuniao", "agenda", "briefing"]),
    ("manuals", &["manual", "datasheet", "handbook", "instructions", "instrucoes"]),
];

fn document(stem: &str) -> Option<Known> {
    let p = plain(stem);
    let have: HashSet<&str> = p.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let mut hits = WORDS.iter().filter(|(_, w)| w.iter().any(|w| have.contains(w)));
    // Two answers are none: Claude, or the owner, can tell.
    let (key, _) = hits.next().filter(|_| hits.next().is_none())?;
    Some(Known { key, below: String::new(), stem: dated(stem).filter(|d| !d.rest.is_empty()).map(|d| date_first(&d, &d.rest)) })
}

fn has(p: &str, any: &[&str]) -> bool {
    any.iter().any(|w| p.contains(w))
}

/// "IMG_1234", "DSC01234", "P1010001": a camera's own numbers.
fn camera(p: &str) -> bool {
    let numbered = |rest: &str| {
        let d = rest.trim_start_matches(['_', '-', ' ']);
        d.len() >= 3 && d.len() <= 8 && d.chars().all(|c| c.is_ascii_digit())
    };
    ["img", "dsc", "dscf", "dscn", "_mg", "mvi", "gopr", "gh", "gx", "dji", "vid", "mov", "p", "pict", "sam", "cimg"].iter().any(|m| p.strip_prefix(m).is_some_and(numbered))
}

fn by_date(key: &'static str, stem: &str, mark: &[&str]) -> Option<Known> {
    let d = dated(stem);
    let name = d.as_ref().map(|d| {
        // What says that it is a photo or a screenshot is said by the folder.
        let rest: Vec<&str> = d.rest.split(' ').filter(|w| !mark.contains(&plain(w.trim_matches('-')).as_str())).collect();
        date_first(d, &words(&rest.join(" ")))
    });
    Some(Known { key, below: d.map(|d| d.date.year().to_string()).unwrap_or_default(), stem: name })
}

fn received(p: &str) -> bool {
    has(p, &["-wa0", "-wa1", "-wa2", "whatsapp", "telegram", "fb_img", "signal-20", "messenger"]) || p.starts_with("photo_20") || p.starts_with("video_20")
}

const MARKS: [&str; 22] = ["img", "pxl", "vid", "dsc", "mvi", "photo", "video", "screenshot", "screen", "shot", "recording", "whatsapp", "image", "signal", "captura", "de", "tela", "ecra", "pantalla", "ptt", "aud", "record"];

fn picture(stem: &str, ext: &str, dirs: &str) -> Option<Known> {
    let p = plain(stem);
    if has(&p, &["screenshot", "screen shot", "captura de tela", "captura de ecra", "captura de pantalla", "bildschirmfoto", "schermata"]) {
        return by_date("screenshots", stem, &MARKS);
    }
    if received(&p) {
        return by_date("received", stem, &MARKS);
    }
    if has(&p, &["wallpaper", "wallhaven", "papel de parede"]) || dirs.split('/').any(|d| d.starts_with("wallpaper")) {
        return known("wallpapers");
    }
    if matches!(ext, "svg" | "psd" | "ai" | "xcf" | "eps") {
        return known("graphics");
    }
    let stamped = dated(stem).is_some_and(|d| d.time.is_some());
    if stamped || camera(&p) || matches!(ext, "cr2" | "cr3" | "nef" | "arw" | "dng" | "orf" | "rw2") {
        return by_date("photos", stem, &MARKS);
    }
    None
}

/// What a release name says after the title.
const QUALITY: [&str; 16] = ["2160p", "1080p", "1080i", "720p", "576p", "480p", "bluray", "brrip", "bdrip", "webrip", "web-dl", "webdl", "dvdrip", "hdtv", "x264", "x265"];

fn video(stem: &str, size: i64, dirs: &str) -> Option<Known> {
    let p = plain(stem);
    let title = |s: &str| {
        let s: String = s.chars().map(|c| if c == '.' { ' ' } else { c }).collect();
        words(&s)
    };
    // `p` has a letter for a letter, not a byte for a byte.
    let before = |at: usize| -> String { stem.chars().take(p[..at].chars().count()).collect() };
    if let Some((at, end, season, episode)) = episode(&p) {
        let name = title(&before(at));
        if name.is_empty() {
            return None;
        }
        let key = if dirs.split('/').any(|d| d.starts_with("anime")) { "anime" } else { "series" };
        // Two episodes in one file, or one in parts: the old name says more.
        let next = p[end..].trim_start_matches('-');
        let more = (next.starts_with('e') || next.len() < p.len() - end) && next.trim_start_matches('e').starts_with(|c: char| c.is_ascii_digit());
        let stem = (!more && !in_parts(&p)).then(|| format!("{name} S{season:02}E{episode:02}"));
        return Some(Known { key, below: format!("{name}/Season {season:02}"), stem });
    }
    // "[Group] Title - 05 [1080p]"
    if let Some(rest) = stem.strip_prefix('[').and_then(|r| r.split_once(']')).map(|(_, r)| r) {
        if let Some((name, n)) = rest.rsplit_once(" - ") {
            let n: String = n.trim_start().chars().take_while(char::is_ascii_digit).collect();
            let name = title(name);
            if let (Ok(e), true, false) = (n.parse::<u32>(), n.len() >= 2 && n.len() <= 4, name.is_empty()) {
                return Some(Known { key: "anime", below: format!("{name}/Season 01"), stem: Some(format!("{name} S01E{e:02}")) });
            }
        }
    }
    if has(&p, &["screen recording", "screen_recording", "screenrecord", "gravacao de tela", "bandicam"]) {
        return by_date("recordings", stem, &MARKS);
    }
    if received(&p) {
        return by_date("received_videos", stem, &MARKS);
    }
    let parts: Vec<(usize, &str)> = p.split(['.', ' ', '_', '(', ')', '[', ']']).scan(0, |at, w| { let i = *at; *at += w.len() + 1; Some((i, w)) }).collect();
    let quality = parts.iter().position(|(_, w)| QUALITY.iter().any(|q| w == q || w.starts_with(&format!("{q}-"))));
    // The last year before the quality; a film may have one in its title.
    let year = parts.iter().take(quality.unwrap_or(parts.len())).rev().find(|(i, w)| *i > 0 && w.len() == 4 && w.parse::<i32>().is_ok_and(|y| (1920..=2099).contains(&y)));
    if let Some((at, y)) = year {
        let inside = p[..*at].ends_with('(');
        let name = title(&before(*at));
        if (quality.is_some() || (inside && size > 200 << 20)) && !name.is_empty() {
            return Some(Known { key: "films", below: format!("{name} ({y})"), stem: (!in_parts(&p)).then(|| format!("{name} ({y})")) });
        }
    }
    if dated(stem).is_some_and(|d| d.time.is_some()) || camera(&p) {
        return by_date("clips", stem, &MARKS);
    }
    None
}

/// "CD1", "part 2", "disc.1": one film in several files.
fn in_parts(p: &str) -> bool {
    let words: Vec<&str> = p.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let number = |w: &str| !w.is_empty() && w.len() <= 2 && w.chars().all(|c| c.is_ascii_digit());
    let part = |w: &str| ["cd", "disc", "disk", "part", "pt"].iter().find_map(|m| w.strip_prefix(m)).map(str::to_string);
    words.iter().enumerate().any(|(i, w)| part(w).is_some_and(|n| number(&n) || (n.is_empty() && words.get(i + 1).is_some_and(|x| number(x)))))
}

/// "s01e02" or "1x02": where it begins and ends, the season and the episode.
fn episode(p: &str) -> Option<(usize, usize, u32, u32)> {
    let b = p.as_bytes();
    let run = |from: usize| b[from.min(b.len())..].iter().take_while(|c| c.is_ascii_digit()).count();
    let num = |from: usize, n: usize| p[from..from + n].parse::<u32>().ok();
    for i in 1..b.len() {
        if b[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        let from = if b[i] == b's' { i + 1 } else { i };
        let n = run(from);
        let e = from + n;
        let mark = if from > i { b'e' } else { b'x' };
        if !(1..=2).contains(&n) || b.get(e) != Some(&mark) {
            continue;
        }
        let m = run(e + 1);
        if (if from > i { 1..=4 } else { 2..=3 }).contains(&m) && !b.get(e + 1 + m).is_some_and(|c| c.is_ascii_alphanumeric() && *c != b'e') {
            return Some((i, e + 1 + m, num(from, n)?, num(e + 1, m)?));
        }
    }
    None
}

fn sound(stem: &str, ext: &str, dirs: &str) -> Option<Known> {
    let p = plain(stem);
    if matches!(ext, "m4b" | "aax") || p.contains("audiobook") {
        return known("audiobooks");
    }
    if p.contains("podcast") || dirs.split('/').any(|d| d == "podcasts") {
        return known("podcasts");
    }
    if ext == "amr" || p.starts_with("ptt-") || (p.starts_with("aud-") && p.contains("-wa")) || has(&p, &["voice memo", "voice note", "gravacao de voz", "nota de voz"]) || (p.starts_with("recording") && dated(stem).is_some()) {
        return by_date("voice", stem, &MARKS).map(|k| Known { below: String::new(), ..k });
    }
    let (artist, song) = stem.split_once(" - ")?;
    let words = |s: &str| s.chars().any(char::is_alphabetic);
    if words(artist) && words(song) { known("songs") } else { None }
}

fn split(leaf: &str) -> (&str, &str) {
    leaf.rsplit_once('.').filter(|(s, e)| !s.is_empty() && !e.is_empty()).unwrap_or((leaf, ""))
}

fn by_name(rel: &str, size: i64) -> Option<Known> {
    let leaf = rel.rsplit('/').next().unwrap_or(rel);
    let (stem, ext) = split(leaf);
    let (ext, dirs) = (ext.to_lowercase(), plain(keep::parent(rel)));
    match ext.as_str() {
        "exe" | "msi" | "msix" | "appx" | "dmg" | "pkg" | "deb" | "rpm" => return known("installers"),
        "apk" | "xapk" | "ipa" => return known("phone_apps"),
        "iso" | "img" | "vhd" | "vhdx" => return known("disc_images"),
        "epub" | "mobi" | "azw3" | "cbz" | "cbr" | "djvu" => return known("books"),
        "stl" | "3mf" | "step" | "stp" | "gcode" => return known("models"),
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" => return known("archives"),
        "m4b" | "aax" | "amr" => return sound(stem, &ext, &dirs),
        "xcf" | "eps" => return known("graphics"),
        _ => {}
    }
    match library::family(leaf) {
        "photos" => picture(stem, &ext, &dirs),
        "video" => video(stem, size, &dirs),
        "audio" => sound(stem, &ext, &dirs),
        "documents" => document(stem),
        _ => None,
    }
}

/// The sort of a file: that of the folder it is in, else what its name says.
/// The map asks this of every file.
pub fn sort_of(rel: &str, size: i64) -> Option<&'static str> {
    let low = rel.to_lowercase();
    SORTS.iter().find(|s| low.strip_prefix(&s.folder.to_lowercase()).is_some_and(|r| r.starts_with('/'))).map(|s| s.key).or_else(|| by_name(rel, size).map(|k| k.key))
}

// ---------------------------------------------------------- what is proposed

/// Folders nobody chose the name of.
const NOBODYS: [&str; 24] = [
    "dcim", "camera", "camera roll", "camera uploads", "download", "downloads", "new folder", "nova pasta", "nueva carpeta", "whatsapp", "whatsapp images", "whatsapp video", "whatsapp documents", "saved pictures", "media", "misc",
    "various", "unsorted", "temp", "sent", "imported", "import", "screenshots", "bluetooth",
];

fn nobodys(dir: &str) -> bool {
    let d = plain(dir);
    let d = d.rsplit_once(" (").filter(|(_, n)| n.trim_end_matches(')').chars().all(|c| c.is_ascii_digit())).map_or(d.as_str(), |(a, _)| a);
    let year = |s: &str| s.len() == 4 && s.parse::<i32>().is_ok_and(|y| (1970..=2099).contains(&y));
    // "100APPLE", "101_PANA"; "2026", "2026-05", "05"
    let cameras = d.len() == 8 && d.is_ascii() && d[..3].chars().all(|c| c.is_ascii_digit()) && !d[3..].chars().all(|c| c.is_ascii_digit());
    let month = |s: &str| s.len() == 2 && s.parse::<u32>().is_ok_and(|m| (1..=12).contains(&m));
    NOBODYS.contains(&d) || cameras || year(d) || month(d) || d.split_once('-').is_some_and(|(y, m)| year(y) && month(m))
}

/// Does the file lie loose: on top of the drive or a standard folder, or only
/// in folders nobody named?
fn loose(rel: &str) -> bool {
    let dir = keep::parent(rel);
    if dir.is_empty() {
        return true;
    }
    let low = rel.to_lowercase();
    // In a folder of the system: only what is not in its year yet.
    if let Some(s) = SORTS.iter().find(|s| low.starts_with(&format!("{}/", s.folder.to_lowercase()))) {
        return s.years && dir.len() == s.folder.len();
    }
    let mut dirs = dir.split('/');
    let first = dirs.next().unwrap_or("");
    crate::layout::is_standard(first) && dirs.all(nobodys)
}

/// Goes where the file goes whose name it shares.
const BESIDE: [&str; 10] = ["srt", "sub", "idx", "ass", "vtt", "nfo", "xmp", "aae", "thm", "lrc"];

/// The new path of a file; `names`: also a new name.
fn target(rel: &str, k: &Known, mtime: i64, names: bool) -> Option<String> {
    let s = sort(k.key)?;
    let leaf = rel.rsplit('/').next().unwrap_or(rel);
    let (stem, ext) = split(leaf);
    let mut below = k.below.clone();
    if s.years && below.is_empty() {
        // A camera's file keeps the day it was taken; its number says nothing.
        below = chrono::DateTime::from_timestamp(mtime, 0)?.with_timezone(&chrono::Local).year().to_string();
    }
    let stem = k.stem.as_deref().filter(|n| names && !n.is_empty()).unwrap_or(stem);
    let leaf = if ext.is_empty() { stem.to_string() } else { format!("{stem}.{ext}") };
    let dir = if below.is_empty() { s.folder.to_string() } else { format!("{}/{below}", s.folder) };
    Some(format!("{dir}/{leaf}"))
}

/// One file, on each drive that has it at this place.
#[derive(Debug, Clone)]
struct Move {
    key: &'static str,
    rel: String,
    to: String,
    on: Vec<(String, Seen)>,
    size: i64,
}

/// The switches of the page.
pub fn settings(c: &Connection) -> Result<TidySettings> {
    Ok(db::all_settings(c)?.get("tidy").and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default())
}

pub fn set(c: &Connection, s: &TidySettings) -> Result<()> {
    db::set_setting(c, "tidy", &serde_json::to_string(s)?)
}

fn spots(c: &Connection, sql: &str) -> Result<HashSet<(String, String)>> {
    let mut st = c.prepare(sql)?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?.to_lowercase())))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

struct Found {
    moves: Vec<Move>,
    /// Loose files the rules have no answer for.
    unknown: i64,
    /// Drives whose record cannot be relied on now, and why.
    left_out: Vec<String>,
}

fn find(c: &Connection, locs: &[Location], set: &TidySettings) -> Result<Found> {
    let rule = Keep::load(c)?;
    let mut left_out = Vec::new();
    let mut drives: HashMap<&str, bool> = HashMap::new();
    for l in locs.iter().filter(|l| (l.kind == roles::VAULT || l.kind == roles::CLOUD) && !l.retired_vault) {
        match suggest::doubt(c, l)? {
            None => {
                drives.insert(&l.id, l.kind == roles::VAULT);
            }
            Some(why) if l.kind == roles::VAULT => left_out.push(format!("{}: {why}", l.name)),
            Some(_) => {}
        }
    }
    // What another change is about, or will arrive, is left alone; so is a
    // damaged file.
    let busy = spots(
        c,
        "SELECT source_location_id, source_rel FROM actions WHERE status IN ('approved', 'scheduled') AND source_location_id <> ''
         UNION SELECT target_location_id, target_rel FROM actions WHERE status IN ('approved', 'scheduled')
         UNION SELECT location_id, rel_path FROM mismatches
         UNION SELECT f.location_id, f.rel FROM suggestion_files f JOIN suggestions s ON s.id = f.suggestion_id WHERE s.status = 'open'
         UNION SELECT f.other_location_id, f.other_rel FROM suggestion_files f JOIN suggestions s ON s.id = f.suggestion_id WHERE s.status = 'open'",
    )?;
    let no: HashSet<(String, String)> = c
        .prepare("SELECT f.rel, f.other_rel FROM suggestion_files f JOIN suggestions s ON s.id = f.suggestion_id WHERE s.status = 'declined' AND s.kind = 'move'")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?.to_lowercase(), r.get::<_, String>(1)?.to_lowercase())))?
        .collect::<rusqlite::Result<_>>()?;
    let mut spots = Spots::load(c)?;

    let mut by_path: BTreeMap<String, (String, Vec<(String, Seen)>)> = BTreeMap::new();
    let mut st = c.prepare("SELECT location_id, rel_path, size, mtime, hash FROM files WHERE location_id IN (SELECT id FROM locations WHERE kind IN ('vault', 'cloud')) ORDER BY rel_path")?;
    let mut rows = st.query([])?;
    let (mut with_parts, mut with_lists): (HashSet<String>, HashSet<String>) = Default::default();
    while let Some(r) = rows.next()? {
        let (id, rel): (String, String) = (r.get(0)?, r.get::<_, String>(1)?.replace('\\', "/"));
        if !drives.contains_key(id.as_str()) {
            continue;
        }
        let low = rel.to_lowercase();
        let dir = keep::parent(&low);
        match split(&low).1 {
            // A program, or an installer that needs the files beside it.
            "dll" | "sys" | "cab" => {
                with_parts.insert(dir.to_string());
                if matches!(dir.rsplit('/').next(), Some("bin" | "lib" | "libs" | "support" | "data" | "files" | "redist" | "x64" | "x86" | "win64" | "win32" | "drivers")) {
                    with_parts.insert(keep::parent(dir).to_string());
                }
            }
            // A list names the files it plays.
            "cue" | "m3u" | "m3u8" | "pls" | "wpl" => {
                with_lists.insert(dir.to_string());
            }
            _ => {}
        }
        by_path.entry(low).or_insert_with(|| (rel, Vec::new())).1.push((id, Seen { size: r.get(2)?, mtime: r.get(3)?, hash: r.get(4)? }));
    }
    let twins = db::twin_keys(c)?;
    let mut found = Found { moves: Vec::new(), unknown: 0, left_out };
    // Files that share a place and a name but for the type are one thing: a
    // photo with its film or its raw file, a film with its subtitles.
    let mut sets: BTreeMap<String, Set> = BTreeMap::new();
    for (low, (rel, on)) in by_path {
        let leaf = rel.rsplit('/').next().unwrap_or(&rel);
        if !loose(&rel) || leaf.starts_with('.') || leaf.starts_with("~$") {
            continue;
        }
        // Two versions at one path, one kept on purpose, or something under way.
        let one = on.iter().all(|(_, s)| s.same_as(&on[0].1));
        let held = on.iter().any(|(id, s)| {
            let copy = Copy { location_id: id.clone(), rel: rel.clone(), size: s.size, mtime: s.mtime, ..Default::default() };
            busy.contains(&(id.clone(), low.clone())) || twins.contains(&(id.clone(), crate::twins::key(&rel))) || rule.left(&copy) || rule.has_partner(&copy) || rule.held(&copy).is_some()
        });
        let vaulted = on.iter().any(|(id, _)| drives.get(id.as_str()) == Some(&true));
        let (own, ext) = split(&low);
        let set = sets.entry(own.to_string()).or_default();
        set.stays |= !one || held || !vaulted || keep::is_marked(leaf); // "photo (1)" is a copy, and looked at under duplicates
        if BESIDE.contains(&ext) { &mut set.beside } else { &mut set.main }.push(Loose { rel, on });
    }
    // Where the files with this path, less the type, go.
    let mut led: HashMap<String, (&'static str, String)> = HashMap::new();
    for (own, s) in &sets {
        if s.stays || s.main.is_empty() {
            continue;
        }
        let dir = keep::parent(own);
        let Some((lead, k)) = s.lead().filter(|(_, k)| !(k.key == "installers" && with_parts.contains(dir)) && !(matches!(k.key, "songs" | "audiobooks") && with_lists.contains(dir))) else {
            found.unknown += s.main.len() as i64;
            continue;
        };
        if set.off.iter().any(|o| o == k.key) {
            continue;
        }
        let Some(to) = target(&lead.rel, &k, lead.on[0].1.mtime, !set.names_off.iter().any(|o| o == k.key)) else { continue };
        let all: Vec<(&Loose, &str)> = s.main.iter().chain(&s.beside).map(|f| (f, split(f.rel.rsplit('/').next().unwrap_or(&f.rel)).1)).collect();
        let base = if split(lead.rel.rsplit('/').next().unwrap_or("")).1.is_empty() { to } else { to[..to.len() - split(&to).1.len() - 1].to_string() };
        if base.to_lowercase() == *own || all.iter().any(|(f, ext)| no.contains(&(f.rel.to_lowercase(), with_type(&base, ext).to_lowercase()))) {
            continue;
        }
        let Some(base) = spots.free(c, &base, &all)? else { continue };
        for (f, ext) in all {
            let to = with_type(&base, ext);
            spots.take(&to, &f.on);
            found.moves.push(Move { key: k.key, size: f.on[0].1.size, rel: f.rel.clone(), to, on: f.on.clone() });
        }
        led.insert(own.clone(), (k.key, base));
    }
    // "film.en.srt" goes with "film" too.
    for (own, s) in sets.iter().filter(|(_, s)| !s.stays && s.main.is_empty()) {
        let Some((first, lang)) = own.rsplit_once('.').filter(|(_, l)| l.len() <= 5) else { continue };
        let Some((key, base)) = led.get(first) else { continue };
        for f in &s.beside {
            let (stem, ext) = split(&f.rel);
            let Some(more) = stem.get(stem.len() - lang.len() - 1..) else { continue };
            let to = with_type(&format!("{base}{more}"), ext);
            if matches!(spots.at(c, &to, &f.on)?, Spot::Free) {
                spots.take(&to, &f.on);
                found.moves.push(Move { key: *key, size: f.on[0].1.size, rel: f.rel.clone(), to, on: f.on.clone() });
            }
        }
    }
    Ok(found)
}

fn with_type(base: &str, ext: &str) -> String {
    if ext.is_empty() { base.to_string() } else { format!("{base}.{ext}") }
}

struct Loose {
    rel: String,
    on: Vec<(String, Seen)>,
}

/// The loose files of one folder that share a name.
#[derive(Default)]
struct Set {
    main: Vec<Loose>,
    beside: Vec<Loose>,
    /// One of them is not to be touched, so none is.
    stays: bool,
}

impl Set {
    /// The one that says what all of them are. None when that is not known of
    /// each: an archive in parts, a program with its data.
    fn lead(&self) -> Option<(&Loose, Known)> {
        let what = |f: &Loose| by_name(&f.rel, f.on[0].1.size);
        if let [one] = self.main.as_slice() {
            return Some((one, what(one)?));
        }
        let families: HashSet<&str> = self.main.iter().map(|f| library::family(&f.rel)).collect();
        let together = families.iter().all(|f| matches!(*f, "photos" | "video")) || families == HashSet::from(["documents"]) || families == HashSet::from(["audio"]);
        if !together {
            return None;
        }
        let rank = |f: &Loose| match library::family(&f.rel) {
            "video" => 2,
            _ => i32::from(matches!(split(&f.rel).1.to_lowercase().as_str(), "cr2" | "cr3" | "nef" | "arw" | "dng" | "orf" | "rw2")),
        };
        let mut order: Vec<&Loose> = self.main.iter().collect();
        order.sort_by_key(|f| rank(f));
        order.into_iter().find_map(|f| Some((f, what(f)?)))
    }
}

enum Spot {
    /// Nothing is there, or the same file on other drives: it goes beside it.
    Free,
    /// This very file is there on a drive that has it here too: a duplicate.
    Twice,
    Taken,
}

/// What is, or will be, at a path, on any drive.
struct Spots {
    taken: HashSet<String>,
    coming: HashMap<String, Vec<(String, Seen)>>,
}

impl Spots {
    fn load(c: &Connection) -> Result<Spots> {
        let taken = c.prepare("SELECT rel_path FROM files UNION SELECT rel_path FROM twins UNION SELECT target_rel FROM actions WHERE status IN ('pending', 'approved', 'scheduled')")?.query_map([], |r| Ok(r.get::<_, String>(0)?.to_lowercase()))?.collect::<rusqlite::Result<_>>()?;
        let mut coming: HashMap<String, Vec<(String, Seen)>> = HashMap::new();
        let mut st = c.prepare(
            "SELECT a.target_rel, a.target_location_id, f.size, f.mtime, f.hash FROM actions a JOIN files f ON f.location_id = a.source_location_id AND f.rel_path = a.source_rel
             WHERE a.status IN ('pending', 'approved', 'scheduled') AND a.kind IN ('copy', 'replace', 'move', 'conflict')",
        )?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?.to_lowercase(), (r.get(1)?, Seen { size: r.get(2)?, mtime: r.get(3)?, hash: r.get(4)? }))))? {
            let (at, file) = row?;
            coming.entry(at).or_default().push(file);
        }
        Ok(Spots { taken, coming })
    }

    fn take(&mut self, to: &str, on: &[(String, Seen)]) {
        let low = to.to_lowercase();
        self.coming.entry(low.clone()).or_default().extend(on.iter().cloned());
        self.taken.insert(low);
    }

    fn at(&self, c: &Connection, to: &str, on: &[(String, Seen)]) -> Result<Spot> {
        let low = to.to_lowercase();
        if !self.taken.contains(&low) {
            return Ok(Spot::Free);
        }
        let mut st = c.prepare_cached("SELECT location_id, size, mtime, hash FROM files WHERE rel_path = ?1")?;
        let mut there: Vec<(String, Seen)> = st.query_map([to], |r| Ok((r.get(0)?, Seen { size: r.get(1)?, mtime: r.get(2)?, hash: r.get(3)? })))?.collect::<rusqlite::Result<_>>()?;
        there.extend(self.coming.get(&low).into_iter().flatten().cloned());
        if there.is_empty() || !there.iter().all(|(_, s)| s.same_as(&on[0].1)) {
            return Ok(Spot::Taken);
        }
        Ok(if there.iter().any(|(d, _)| on.iter().any(|(x, _)| x == d)) { Spot::Twice } else { Spot::Free })
    }

    /// This path for all of them, or the next one that is free: "-2", which
    /// no copy is called. None when one of them is there already.
    fn free(&self, c: &Connection, base: &str, all: &[(&Loose, &str)]) -> Result<Option<String>> {
        'next: for n in 1..200 {
            let base = if n == 1 { base.to_string() } else { format!("{base}-{n}") };
            for (f, ext) in all {
                match self.at(c, &with_type(&base, ext), &f.on)? {
                    Spot::Free => {}
                    Spot::Twice => return Ok(None),
                    Spot::Taken => continue 'next,
                }
            }
            return Ok(Some(base));
        }
        Ok(None)
    }
}

fn shown(m: &Move, locs: &[Location]) -> TidyFile {
    TidyFile { rel: m.rel.clone(), to: m.to.clone(), size: m.size, on: m.on.iter().filter_map(|(id, _)| locs.iter().find(|l| l.id == *id)).map(|l| l.name.clone()).collect() }
}

/// The page: each subfolder with what would go there.
pub fn view(c: &Connection, locs: &[Location]) -> Result<TidyView> {
    let set = settings(c)?;
    let mut out = TidyView { settings: set.clone(), sorts: sorts(), ..Default::default() };
    if !set.on {
        return Ok(out);
    }
    let found = find(c, locs, &set)?;
    out.unknown = found.unknown;
    out.left_out = found.left_out;
    let mut by: HashMap<&str, TidyGroup> = HashMap::new();
    for m in &found.moves {
        let g = by.entry(m.key).or_insert_with(|| TidyGroup { key: m.key.into(), ..Default::default() });
        g.files += 1;
        g.bytes += m.size;
        g.renamed += i64::from(!m.rel.rsplit('/').next().unwrap_or("").eq_ignore_ascii_case(m.to.rsplit('/').next().unwrap_or("")));
        for l in m.on.iter().filter_map(|(id, _)| locs.iter().find(|l| l.id == *id)) {
            if !l.online && !g.needs.contains(&l.name) {
                g.needs.push(l.name.clone());
            }
        }
    }
    out.groups = SORTS.iter().filter_map(|s| by.remove(s.key)).collect();
    Ok(out)
}

pub fn sorts() -> Vec<TidySort> {
    SORTS.iter().map(|s| TidySort { key: s.key.into(), folder: s.folder.into(), label: s.label.into(), from: s.from.into(), to: s.to.into() }).collect()
}

pub fn files(c: &Connection, locs: &[Location], key: &str, limit: usize) -> Result<Vec<TidyFile>> {
    Ok(find(c, locs, &settings(c)?)?.moves.iter().filter(|m| m.key == key).take(limit).map(|m| shown(m, locs)).collect())
}

/// The owner agrees to (or refuses) these files of a subfolder, each with the
/// new path they saw. What does not hold any more is left out and counted.
pub fn answer(c: &Connection, locs: &[Location], key: &str, picks: &[TidyPick], yes: bool) -> Result<(SuggestionTaken, Vec<Action>)> {
    let label = sort(key).map(|s| s.label).unwrap_or(key);
    let want: HashSet<(String, String)> = picks.iter().map(|p| (p.rel.to_lowercase(), p.to.to_lowercase())).collect();
    let found = find(c, locs, &settings(c)?)?;
    let moves: Vec<&Move> = found.moves.iter().filter(|m| m.key == key && want.contains(&(m.rel.to_lowercase(), m.to.to_lowercase()))).collect();
    if moves.is_empty() {
        bail!("These files changed since the list was made. Nothing was done; look at it again.");
    }
    let mut out = SuggestionTaken { left_out: want.len() as i64 - moves.len() as i64, ..Default::default() };
    // Every drive by itself: a doubt about one does not hold up the others.
    let mut by_drive: BTreeMap<&str, Vec<Item>> = BTreeMap::new();
    for m in &moves {
        for (id, seen) in &m.on {
            by_drive.entry(id).or_default().push(Item { at: (id.clone(), m.rel.clone()), seen: seen.clone(), other: (id.clone(), m.to.clone()), other_seen: None, proof: String::new() });
        }
    }
    let mut went: HashSet<String> = HashSet::new();
    let mut why = None;
    for (_, items) in by_drive {
        let rels: Vec<String> = items.iter().map(|i| i.at.1.to_lowercase()).collect();
        match suggest::decide(c, locs, Kind::Move, &format!("Tidy: {label}"), "Sorted by the app's own rules", items, yes) {
            Ok(_) => went.extend(rels),
            Err(e) => why = Some(e),
        }
    }
    if let (true, Some(e)) = (went.is_empty(), why) {
        return Err(e);
    }
    out.files = went.len() as i64;
    out.bytes = moves.iter().filter(|m| went.contains(&m.rel.to_lowercase())).map(|m| m.size).sum();
    let todo = if yes { approved(c, &moves)? } else { Vec::new() };
    Ok((out, todo))
}

/// The new places of files as Claude names them: each stays on its drive.
pub fn named(c: &Connection, id: &str, rel: &str, to: &str) -> Result<Option<Item>> {
    let to = suggest::clean_path(to)?;
    Ok(planned::file(c, id, &rel.replace('\\', "/"))?.map(|(rel, seen)| Item { at: (id.into(), rel), seen, other: (id.into(), to), other_seen: None, proof: String::new() }))
}

/// The approved changes that came of these.
fn approved(c: &Connection, moves: &[&Move]) -> Result<Vec<Action>> {
    let mut st = c.prepare("SELECT id FROM actions WHERE kind = 'move' AND status = 'approved' AND target_location_id = ?1 AND source_location_id = ?1 AND source_rel = ?2 COLLATE NOCASE AND target_rel = ?3 COLLATE NOCASE")?;
    let mut out = Vec::new();
    for m in moves {
        for (id, _) in &m.on {
            if let Some(a) = st.query_row(params![id, m.rel, m.to], |r| r.get::<_, i64>(0)).optional()?.map(|n| db::get_action(c, n)).transpose()?.flatten() {
                out.push(a);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "tidy_tests.rs"]
mod tests;
