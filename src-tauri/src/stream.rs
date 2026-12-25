//! Large files, past Windows' cache: copied while their checksum is taken,
//! so the source is read once, and read back from the disk itself. The speed
//! seen is that of the drives, not of the memory in between.

use crate::scan::Cancelled;
use anyhow::{anyhow, Result};
use std::fs::{self, File, Metadata};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// One read or write.
const CHUNK: usize = 8 << 20;
/// Reads and writes past the cache start and end on a sector.
const SECTOR: usize = 4096;
/// Blocks on the way between the reading and the writing thread.
const ON_THE_WAY: usize = 3;

/// Memory that starts on a sector.
struct Block {
    raw: Vec<u8>,
    at: usize,
    len: usize,
}

impl Block {
    fn new(size: usize) -> Block {
        let raw = vec![0u8; size + SECTOR];
        let at = raw.as_ptr().align_offset(SECTOR);
        Block { raw, at, len: 0 }
    }
    fn room(&mut self) -> &mut [u8] {
        let end = self.raw.len() - SECTOR + self.at;
        &mut self.raw[self.at..end]
    }
    fn bytes(&self) -> &[u8] {
        &self.raw[self.at..self.at + self.len]
    }
    /// Up to the next full sector, the rest zeroes.
    fn full_sectors(&mut self) -> &[u8] {
        let end = self.len.next_multiple_of(SECTOR);
        self.raw[self.at + self.len..self.at + end].fill(0);
        &self.raw[self.at..self.at + end]
    }
}

fn stand_still(cancel: &AtomicBool, pause: &AtomicBool) -> Result<()> {
    while pause.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }
    Ok(())
}

#[cfg(windows)]
mod sys {
    use std::fs::{File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::*;

    /// Read past the cache where the file system allows it.
    pub fn open_uncached(path: &Path, share: u32) -> std::io::Result<File> {
        let open = |flags| OpenOptions::new().read(true).share_mode(share).custom_flags(flags).open(path);
        open(FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN).or_else(|e| if e.raw_os_error() == Some(87) { open(FILE_FLAG_SEQUENTIAL_SCAN) } else { Err(e) })
    }

    pub fn create_uncached(path: &Path) -> std::io::Result<File> {
        let open = |flags| OpenOptions::new().write(true).create_new(true).share_mode(FILE_SHARE_READ).custom_flags(flags).open(path);
        open(FILE_FLAG_NO_BUFFERING).or_else(|e| if e.raw_os_error() == Some(87) { open(0) } else { Err(e) })
    }

    /// Nobody may write to the file while it is read.
    pub const ALONE: u32 = FILE_SHARE_READ | FILE_SHARE_DELETE;
    pub const SHARED: u32 = ALONE | FILE_SHARE_WRITE;

    /// Does the file hold more than its plain content (a second data stream)?
    /// When Windows cannot say, yes.
    pub fn more_than_content(path: &Path) -> bool {
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_HANDLE_EOF, ERROR_INVALID_PARAMETER, INVALID_HANDLE_VALUE};
        let w = crate::engine::wide_verbatim(path);
        // SAFETY: a plain struct of numbers the call fills; the handle is
        // closed once, and only when it is valid.
        unsafe {
            let mut d: WIN32_FIND_STREAM_DATA = std::mem::zeroed();
            let h = FindFirstStreamW(w.as_ptr(), FindStreamInfoStandard, &mut d as *mut _ as _, 0);
            if h == INVALID_HANDLE_VALUE {
                let e = GetLastError();
                return e != ERROR_HANDLE_EOF && e != ERROR_INVALID_PARAMETER;
            }
            let more = FindNextStreamW(h, &mut d as *mut _ as _) != 0;
            FindClose(h);
            more
        }
    }

    /// Compressed, encrypted, sparse, a link or only in the cloud: Windows'
    /// own copy knows what to do with those.
    const SPECIAL: u32 = FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_ENCRYPTED | FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    const KEPT: u32 = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;

    pub fn is_special(md: &std::fs::Metadata) -> bool {
        use std::os::windows::fs::MetadataExt;
        md.file_attributes() & SPECIAL != 0
    }

    /// Hidden stays hidden. Read-only is put back by the caller, at the end.
    pub fn same_attributes(md: &std::fs::Metadata, to: &Path) -> std::io::Result<()> {
        use std::os::windows::fs::MetadataExt;
        let a = md.file_attributes() & KEPT;
        let w = crate::engine::wide_verbatim(to);
        // SAFETY: the string is NUL-terminated and lives for the call.
        if unsafe { SetFileAttributesW(w.as_ptr(), if a == 0 { FILE_ATTRIBUTE_NORMAL } else { a }) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod sys {
    use std::fs::File;
    use std::path::Path;
    pub const ALONE: u32 = 0;
    pub const SHARED: u32 = 0;
    pub fn open_uncached(path: &Path, _share: u32) -> std::io::Result<File> {
        File::open(path)
    }
    pub fn create_uncached(path: &Path) -> std::io::Result<File> {
        File::create_new(path)
    }
    pub fn more_than_content(_path: &Path) -> bool {
        false
    }
    pub fn is_special(_md: &std::fs::Metadata) -> bool {
        false
    }
    pub fn same_attributes(_md: &std::fs::Metadata, _to: &Path) -> std::io::Result<()> {
        Ok(())
    }
}

/// Only content, name, dates and simple attributes: `copy` keeps all of it.
pub fn is_plain(src: &Path, md: &Metadata) -> bool {
    !sys::is_special(md) && !sys::more_than_content(src)
}

fn fill(f: &mut File, b: &mut Block) -> std::io::Result<()> {
    b.len = 0;
    b.len = f.read(b.room())?;
    Ok(())
}

/// Copy `src` into the new file `tmp`. The checksum of what was read, or
/// `None` when another program had the file open for writing: then the
/// caller reads it again to be sure.
pub fn copy(src: &Path, tmp: &Path, md: &Metadata, cancel: &AtomicBool, pause: &AtomicBool, on: &mut dyn FnMut(i64)) -> Result<Option<String>> {
    let size = md.len();
    let (mut input, alone) = match sys::open_uncached(src, sys::ALONE) {
        Ok(f) => (f, true),
        // In use by another program.
        Err(e) if e.raw_os_error() == Some(32) => (sys::open_uncached(src, sys::SHARED)?, false),
        Err(e) => return Err(e.into()),
    };
    let mut out = sys::create_uncached(tmp)?;
    // The whole place at once: in one piece where the disk has it, and a
    // full disk is found out now.
    out.set_len(size)?;
    let (to_write, blocks) = mpsc::sync_channel::<Block>(ON_THE_WAY);
    let (give_back, empty) = mpsc::channel::<Block>();
    for _ in 0..ON_THE_WAY {
        let _ = give_back.send(Block::new(CHUNK));
    }
    let hash = std::thread::scope(|s| -> Result<String> {
        let reader = s.spawn(move || -> Result<(u64, String)> {
            let mut hasher = blake3::Hasher::new();
            let mut read = 0u64;
            // The writer is gone when it failed; its error is the one told.
            while let Ok(mut b) = empty.recv() {
                stand_still(cancel, pause)?;
                fill(&mut input, &mut b)?;
                if b.len == 0 {
                    break;
                }
                read += b.len as u64;
                if read > size {
                    break;
                }
                hasher.update_rayon(b.bytes());
                if to_write.send(b).is_err() {
                    break;
                }
            }
            Ok((read, hasher.finalize().to_hex().to_string()))
        });
        let mut written = 0u64;
        let mut wrote = Ok(());
        while let Ok(mut b) = blocks.recv() {
            wrote = stand_still(cancel, pause).and_then(|_| out.write_all(b.full_sectors()).map_err(Into::into));
            if wrote.is_err() {
                break;
            }
            written += b.len as u64;
            on(b.len as i64);
            let _ = give_back.send(b);
        }
        drop((blocks, give_back));
        let read = reader.join().map_err(|_| anyhow!("reading stopped"))?;
        wrote?;
        let (read, hash) = read?;
        if read != size || written != size {
            return Err(anyhow!("the file changed while it was being copied: {read} of {size} bytes read, {written} written"));
        }
        Ok(hash)
    })?;
    // The last sector was filled up.
    out.set_len(size)?;
    drop(out);
    let now = fs::metadata(src)?;
    if now.len() != size || now.modified().ok() != md.modified().ok() {
        return Err(anyhow!("the file changed while it was being copied"));
    }
    sys::same_attributes(md, tmp)?;
    Ok(alone.then_some(hash))
}

/// BLAKE3 of a whole file as it is on the disk.
pub fn hash_from_disk(path: &Path, cancel: &AtomicBool, pause: &AtomicBool, on: &mut dyn FnMut(i64)) -> Result<String> {
    let mut f = sys::open_uncached(path, sys::SHARED)?;
    let len = f.metadata()?.len() as usize;
    let mut hasher = blake3::Hasher::new();
    let mut b = Block::new((len + 1).next_multiple_of(SECTOR).min(CHUNK));
    loop {
        stand_still(cancel, pause)?;
        fill(&mut f, &mut b)?;
        if b.len == 0 {
            break;
        }
        hasher.update_rayon(b.bytes());
        on(b.len as i64);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_file_arrives_whole_with_its_checksum() {
        let dir = std::env::temp_dir().join(format!("vault-backup-stream-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let (no, src) = (AtomicBool::new(false), dir.join("a.bin"));
        // Ends of all kinds: empty, one byte, a full sector, a full block.
        for (i, size) in [0usize, 1, SECTOR, CHUNK, 2 * CHUNK + 1, 4 * CHUNK + 5000].into_iter().enumerate() {
            let data: Vec<u8> = (0..size).map(|i| (i * 31 + i / 977) as u8).collect();
            fs::write(&src, &data).unwrap();
            let md = fs::metadata(&src).unwrap();
            assert!(is_plain(&src, &md));
            let tmp = dir.join(format!("{i}.vbtmp"));
            let mut told = 0;
            let hash = copy(&src, &tmp, &md, &no, &no, &mut |n| told += n).unwrap().unwrap();
            assert_eq!((fs::read(&tmp).unwrap() == data, told), (true, size as i64), "{size}");
            assert_eq!(hash, blake3::hash(&data).to_hex().to_string());
            assert_eq!(hash_from_disk(&tmp, &no, &no, &mut |_| {}).unwrap(), hash);
        }
        let md = fs::metadata(&src).unwrap();
        assert!(copy(&src, &dir.join("x.vbtmp"), &md, &AtomicBool::new(true), &no, &mut |_| {}).unwrap_err().is::<Cancelled>());
        #[cfg(windows)]
        {
            // Open for writing elsewhere: copied, but not taken at its word.
            let writer = File::options().append(true).open(&src).unwrap();
            assert!(copy(&src, &dir.join("y.vbtmp"), &md, &no, &no, &mut |_| {}).unwrap().is_none());
            drop(writer);
            // A second stream is something only Windows' own copy keeps.
            fs::write(dir.join("a.bin:note"), b"x").unwrap();
            assert!(!is_plain(&src, &fs::metadata(&src).unwrap()));
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
