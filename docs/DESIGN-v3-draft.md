# Vault Backup v3 draft: manual control, overwrite, admin rights, drives, fast copy

Status: **decided 2026-12-20, built the same day; in the working tree,
nothing committed until the user gives the go-ahead.** Written after
milestones 1 to 4 (M4 trash browser is also in the working tree, uncommitted).
Section 7 says what was built and what was left out.

Decisions taken by the user on 2026-12-20:

| # | Question | Decision |
|---|---|---|
| 1 | Where overwriting works | **Everywhere, with a dialog**: Pending changes show conflicts with a "Replace with the device's copy" button; manual jobs get an on-conflict setting; the copy tool asks Replace / Skip / Keep both with "apply to all". Every replaced file goes to the drive's trash first. |
| 2 | Administrator rights | **Ask only when needed**: the app runs as the user; on "Access denied" it offers "Retry as administrator" and runs just that job in a small elevated worker, one UAC prompt per operation. |
| 3 | Drive management | **Label, check, convert, format**: volume label, check disk, FAT32 to NTFS in place, format to NTFS / exFAT / FAT32 with the drive's name typed to confirm; registered vaults and the Windows drive refused until retired or removed. No partitioning. |
| 4 | Copy engine | **Native copy + verify after**: Windows kernel copy, unbuffered over 1 GB, four small files in parallel, BLAKE3 check of both sides afterwards reusing deep-scan hashes. |

## 1. What the user asked for

1. Overwrite capability: the app must be able to replace a file that is in
   the way, including a newer one, when the user says so.
2. Administrative rights: some files or folders need admin rights to read,
   write or delete.
3. Drive management: format a drive, change its file system, from inside the
   app.
4. More manual control and settings.
5. A fast copy and paste system (a file manager inside the app), informed by
   how existing open-source tools do it.

## 2. What exists today and where it falls short

| Area | Today | Gap |
|---|---|---|
| Overwrite | The planner never proposes replacing a newer vault copy (it is a conflict, reported). Manual jobs leave a newer destination untouched. Apply replaces only when the source is newer. | No way to say "I know, replace it anyway". No skip / replace / keep both choice. |
| Admin rights | The app runs as the user. A file it cannot read or delete is counted as failed with the OS message. | No elevation path; the user has to fix permissions by hand. |
| Drives | Drives are detected and given roles. Nothing changes a drive itself. | No label, format, file-system conversion or check from the app. |
| Manual control | Manual jobs (copy / mirror between two registered locations), Pending changes with approve / reject, role changes, trash restore / purge (M4). | No free file browsing, no copy / move / rename / delete of arbitrary paths, no per-drive copy options. |
| Copy engine | One 4 MiB read / write loop per file in one thread, BLAKE3 while streaming, write to `.vbtmp` then rename, hash of the written copy afterwards when verifying. Safe, not tuned. | One file at a time; the hash costs CPU on the copy path; small files are latency bound. |

## 3. What other tools do (research, 2026-12-20)

- **FastCopy** reads and writes with asynchronous, bulk (large, unbuffered) I/O and a user-set buffer size; benchmarks show it beating Explorer and TeraCopy most on large files, while TeraCopy wins on many small files. Microsoft's own guidance: unbuffered copies suit large files you will not reopen; buffered copies suit small files.
- **Windows itself** (`CopyFileEx`, what Rust's `std::fs::copy` calls) copies in the kernel with no user-space buffer, reports progress through a callback, and is close to FastCopy on most hardware. **robocopy** adds multi-threading (`/MT`) for many small files.
- **Rust file managers on GitHub** (ZManager, File Labs, rustyfiles, Ferail): the ones that are fast call `CopyFileExW` and verify afterwards with a fast hash (File Labs uses xxHash3). None hashes while copying.
- **Conflict dialogs** (Explorer, Files, KDE, GNOME): Replace / Skip / Keep both, with "apply to all" and, in newer designs, a per-type rule such as "skip identical, replace different, newer wins".
- **Elevation**: Windows offers three routes: a manifest that makes the whole app always run elevated (UAC prompt at every start, and Windows refuses to auto-start an elevated app at login), a `runas` relaunch of the same app (one UAC prompt, the whole app then runs elevated), or a separate small elevated helper started on demand for the one operation that needs it (one prompt per operation, the main app stays unprivileged). Tauri has no built-in setting; the `elevated-command` and `privesc` crates wrap `runas`.
- **Formatting and conversion**: PowerShell `Format-Volume -FileSystem NTFS|exFAT|FAT32` and `Set-Volume -NewFileSystemLabel` do the work (admin required for format). `convert.exe X: /FS:NTFS` turns **FAT32 into NTFS in place without data loss**; **exFAT cannot be converted in place**, only reformatted after a backup (third-party "lossless" converters copy, wipe and restore behind the scenes).

Sources: FastCopy help (fastcopy.jp), Microsoft "Slow large file copy issues", Microsoft Q&A on copy speed ceilings, Softpedia and How-To Geek copier comparisons, ZManager and File Labs repositories, `elevated-command` and `privesc` crate docs, Microsoft "Running with administrator privileges", `Format-Volume` reference, Microsoft Tech Community threads on exFAT to NTFS.

## 4. Proposed design

### 4.1 Overwrite rules (one place, used everywhere)

A **conflict policy** chosen per operation, remembered per drive in Settings:

| Policy | Existing file is newer | Existing file is older or different | Identical |
|---|---|---|---|
| Ask (default for manual copies) | dialog | dialog | skip |
| Newer wins (default for backups, today's behaviour) | skip and report | replace | skip |
| Replace all | replace | replace | skip |
| Skip existing | skip | skip | skip |
| Keep both | rename the new one `name (2).ext` | rename | skip |

The dialog offers Replace / Skip / Keep both / Replace all / Skip all, shows
both sizes and dates, and whether the two are identical by checksum when
known. Every replacement still goes through the trash (the old file is moved
to `.vault-backup-trash/<stamp>/` first), so "overwrite" is always undoable
until the trash is purged.

In **Pending changes**, a conflict ("the vault copy is newer") becomes a
visible proposal with two buttons: *Keep the vault's* (default) and *Replace
with the device's*. In **Manual jobs**, a new "on conflict" setting uses the
same policy list.

### 4.2 Administrative rights

Recommended: **ask only when needed, elevate the one operation.** The main
app keeps running as the user (so autostart at login keeps working). When a
copy, delete, trash move or format fails with *Access denied*, the operation
pauses and offers "Retry with administrator rights". On yes, the app starts
`vault-backup.exe --worker <job file>` through UAC (`runas`); the elevated
worker performs just that queued operation, reports progress over a named
pipe, and exits. One UAC prompt per operation, never at startup.

Alternatives considered: always-elevated manifest (UAC at every start, breaks
start-with-Windows, larger attack surface); relaunch the whole app elevated
(simple, but then drag and drop from Explorer stops working and the tray
instance would be elevated for the rest of the session).

Folders that need admin rights to *read* (another user's profile, `System
Volume Information`) are reported in the scan as "needs administrator
rights", with a Rescan-as-administrator button that uses the same worker.

### 4.3 Drive management (new "Drive tools" section on a drive's card)

| Tool | How | Guard |
|---|---|---|
| Rename (volume label) | `Set-Volume -NewFileSystemLabel` | none |
| Check disk | `Repair-Volume -Scan` (read-only), `-SpotFix` on request | admin for fix |
| Convert FAT32 to NTFS | `convert.exe X: /FS:NTFS` (keeps data) | admin; refused while a scan or apply runs |
| Format (NTFS, exFAT, FAT32; label; quick or full) | `Format-Volume` | admin; type the drive's name to confirm; **refused for a registered vault, staging drive or cloud folder unless it is first retired or removed**; refused for the Windows drive |
| Eject | existing safe disconnect | |

The app recommends NTFS for vaults (journaling, long paths, files over 4 GB)
and exFAT only when a drive must also be read on a phone or TV. Formatting
a drive the catalog knows about also drops its records and marks it retired,
so the planner proposes re-copying what it held.

Partitioning (shrink, split, create volumes) is left out of the first version
unless asked: it is where mistakes destroy data on neighbouring partitions.

### 4.4 Manual control and Settings

- **Files page (new)**: a two-pane file browser over any drive or folder.
  Select, copy, move, rename, delete (to trash), new folder, open in
  Explorer, properties (size, dates, checksum on demand). Copy and move run
  through the same engine and queue as backups, with the conflict policy of
  4.1 and the admin fallback of 4.2. Drag and drop between the panes and from
  Explorer.
- **Queue page**: every running or waiting operation (scans, jobs, applies,
  manual copies) with pause, resume, cancel, priority, and a speed graph.
- **Settings additions**: default conflict policy, copy engine options
  (parallel files, verify on / off per drive type, large-file threshold for
  unbuffered mode), trash retention (manual, or auto-purge older than N
  days), excludes editor, notification options, catalog location and backup
  of the catalog, "pause automatic scans" switch, per-drive overrides.

### 4.5 Fast copy engine

Recommended: **native copy plus verification after the copy, files in
parallel.**

- Per file: `CopyFileExW` (kernel copy, progress callback, cancel) to a
  `.vbtmp` name, then rename over the destination (old file to trash first),
  preserving timestamps. Files above a threshold (default 1 GiB) use the
  unbuffered flag so they do not flush the system cache.
- Verification (when on): the source and the new copy are hashed after the
  copy, with BLAKE3 on several threads, from the catalog's cached source hash
  when the file is unchanged since its deep scan (saves one read).
- Parallelism: a pool of 4 workers for files under 64 MiB on the same pair of
  drives (small files are latency bound), one file at a time above it
  (rotating disks hate two large streams). A per-drive-pair setting.
- Progress: bytes per second over the last 5 s, time left, current file,
  and the per-drive queue.
- Interrupted copies: `.vbtmp` leftovers are removed on the next connection
  (M4, built), and a copy that was interrupted resumes from the start of that
  file only.

Expected effect on the user's drives (USB 3 external HDDs): large files at
the disk's own limit (about 100 to 200 MB/s), many small files 2 to 4 times
faster than today, verification cost cut by about half where deep-scan hashes
exist.

Alternatives: keep the streaming loop with a bigger buffer and unbuffered
reads (simplest, still single-threaded, keeps hashing on the copy path);
shell out to robocopy or FastCopy (fast, but no per-file verification or
trash integration, and a second program to ship).

## 5. Risks

| Risk | Answer |
|---|---|
| "Replace all" used by mistake | every replaced file goes to the trash first; the dialog shows how many are newer than the incoming copy |
| Formatting the wrong drive | the drive's name must be typed; registered vaults and the Windows drive are refused; a 5 second countdown |
| Elevated worker misused | it only executes a job file written by the same app in `%APPDATA%`, signed with a per-launch token, and exits when done |
| Parallel copies thrash a rotating disk | parallelism only for small files, one large stream at a time, both settable |
| Files page becomes an escape hatch around the backup rules | copies made there are catalogued like any other, and the planner still sees the result; the rules in PROJECT.md §5 still hold |

## 6. Order of work (proposal)

1. Copy engine and conflict policy (4.1, 4.5), used by jobs and apply.
2. Files page and queue (4.4), on top of the engine.
3. Admin worker (4.2).
4. Drive tools (4.3).
5. Settings additions (4.4), then the installer (M5).

## 7. What was built (2026-12-20)

Checks: `cargo test` 26 passed, 1 ignored; `cargo build` without warnings;
`tsc --noEmit` clean; the dev app starts with the new pages.

| Area | Built | Where |
|---|---|---|
| Copy engine | Native `CopyFileExW` with progress, cancel and pause; copy to `.vbtmp` then rename; optional BLAKE3 verify after; unbuffered over 1 GB; four small files at a time, big files one at a time; replaced files go to the drive's trash first; deep-scan hashes reused. | `src-tauri/src/engine.rs` |
| Conflict policy | `ask`, `newer_wins`, `replace_all`, `skip_existing`, `keep_both`; one resolver used by jobs, Pending changes and the Files page. The dialog asks Replace / Skip / Keep both / Stop with "apply to the remaining N". | `engine.rs`, `scan.rs` (`Sink::ask_conflict`), `components/Prompts.tsx` |
| Pending changes | The planner proposes a visible `conflict` action when the vault's copy is newer and different (devices, cloud folder, staging drive). It has "Keep vault's" / "Replace anyway"; "Approve all" never approves conflicts. | `plan.rs`, `db.rs`, `pages/Pending.tsx` |
| Manual jobs | Per-job "when a file is already at the destination" setting; Pause / Resume while running. | `pages/Jobs.tsx`, `sync.rs`, `ops.rs` |
| Files page | Two panes; drives and registered locations at the root; select with click / Ctrl / Shift; Copy → and Move → through the engine; New folder, Rename, To trash (drive's trash folder), Checksum, open in Explorer; drag from Explorer onto a pane copies into it, drag between panes copies (Shift moves); same-drive moves are renames; touched locations get a quick rescan. | `files.rs`, `pages/Files.tsx` |
| Activity page | Every scan, job, apply and file copy with Pause / Resume / Stop. | `pages/Activity.tsx`, `ops.rs` (`op_states`, `pause_op`) |
| Administrator rights | On "Access is denied" the failed copies are listed in a prompt with "Retry as administrator": the same exe runs as `vault-backup.exe --worker <job file>` through the `runas` verb (one UAC prompt), copies exactly those pairs, writes a result file, and the touched locations are rescanned. | `worker.rs`, `commands::retry_elevated`, `Prompts.tsx` |
| Drive tools | On Drives & vaults: rename (SetVolumeLabel), check (`chkdsk /scan`, or `/f /x` to repair), convert FAT32 → NTFS (`convert.exe`, label and dismount answered), format NTFS / exFAT / FAT32 (`Format-Volume`, quick or full) with the drive's name typed to confirm. All run through the administrator worker. Refused: the Windows drive, the drive the app runs from, and any registered vault, staging drive, cloud folder or device until retired or removed. | `drives.rs`, `components/DriveTools.tsx` |
| Settings | Verify copies; small files copied at the same time; cache bypass threshold; default policy for manual copies; delete trash batches after N days (checked on attach); pause automatic scans (attach and change-triggered rescans). | `pages/Settings.tsx`, `schedule.rs`, `ops.rs`, `watch.rs`, `trash.rs` |

Left out, on purpose, for now:

- No progress from the administrator worker while it runs (the prompt says
  "Waiting for Windows…" until it ends). A progress file would add it.
- "Rescan as administrator" is not offered: the worker has no database, and
  two processes on one SQLite catalog is a risk not worth it yet.
- Deleting to the trash from the Files page does not offer the administrator
  retry (only copies do).
- An elevated retry after "Apply approved" leaves the action marked failed
  until the next plan rebuild sees the file in place.
- A same-size, older device copy is still treated as covered by the vault
  (the candidate query compares size and date), so it raises no conflict.
