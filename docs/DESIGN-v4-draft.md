# Vault Backup v4: design draft (2026-12-20)

Status: decisions taken 2026-12-20 (section 11); **M6 built and committed
2026-12-20 (6925a72)**; **M7 built and committed 2026-12-20 (a0edd8e)**;
**M8 built and committed 2026-12-20 (3dd54ef)**; **M5 (installer) built
2026-12-20** (see "M5 built" below).
M6 delivered: icon-rail sidebar (`Ctrl+B`, remembered),
`?` popovers instead of page paragraphs, drive identity by volume serial and
hardware serial with "formatted drive" re-adoption, Drives & vaults as a table
with in-place panels and collapsed groups, the "Is my data safe?" Overview
(protection bars with three states: on a vault, also in the cloud, only on a
device / staging; the "unknown" state of section 3 was dropped), health lights
from Windows' flag plus the app's own evidence, SMART through the bundled smartctl
(`smartctl\smartctl.exe` beside the app; a smartmontools install in Program
Files also works). Section 12 gives the order.

M6 open items (smartctl bundled 2026-12-20, see "M5 built"):
periodic SMART re-read (every 30 min) is not wired because each read is a UAC
prompt.

M7 built 2026-12-20: `src-tauri/src/library.rs` and `src/pages/Library.tsx`
replace the Catalog and Duplicates pages (both deleted). **Browse**: one tree
merged across every drive by path (case-insensitive), lazy folder loading,
breadcrumbs, a search box over every drive, a metrics header per folder
(files, bytes, protection bar on a vault / also in the cloud / only on a
device or staging, size by extension family) and rows with name, size, files,
*where* (one chip per drive, dashed when offline, with the share of the
folder it holds), *protected*, checksum share, modified; a `×N` badge on
files with extra copies inside one of their drives or on another vault.
Folder actions: assign a standard folder's vault, "Duplicates here", open in
Explorer on a connected drive. **Space**: per vault and staging drive a bar by
standard folder over the drive's capacity, plus "would free space": extra
copies inside the drive, erases waiting in Pending, folders assigned to
another vault, the drive's trash (connected drives only). **Duplicates**:
vaults only (devices and staging are sources); scopes *inside one vault* and
*on two vaults*; the keep rule of section 7 (`library::keeper_rank`, now also
used by the planner's same-content pass so both agree); groups clustered as
(keeper folder, other folder) pairs with a sample of 12 files; tie-break
oldest/newest and a minimum size, remembered in localStorage; each "Erase"
creates pending `delete` actions with the keeper recorded (`seen_stamp =
'user'`, kept across plan rebuilds until the file leaves the catalog) and
nothing is erased until approved and applied, through the drive's trash.

M7 left out: the head-hash prefilter (the catalog's full BLAKE3 is the cache),
similar-photo matching, thumbnails, and "propose a move to another vault"
(belongs with M8's rules). The Overview's protection bars open the Library at
that folder.

M8 built 2026-12-20: `src-tauri/src/rules.rs`, a `rules` table and
`src/pages/Rules.tsx` ("Backup rules" replaces "Manual jobs" in the sidebar;
the jobs page lives on inside it as a collapsed "Manual jobs" group).
**Proposals**: every standard folder found on a device without a rule gets a
proposed rule with the vault from step 3 of the hierarchy (assigned vault,
then the vault already holding that folder, then the connected vault with
the most free space, then the one with the most free space last seen) and
the reason; proposals are refreshed whenever rules are listed and after each
device scan. Accept, edit (vault, exclusions, auto-run) or dismiss; dismissed
folders are left out of the plan and can be restored. **Planner**: device
files follow the rule's vault first, then the assignment, then the
neighbours, then free space (reasons say which); dismissed rules and their
exclusion patterns keep files out; and when the device and its vault are
both connected the copy goes straight to the vault whatever the staging
drive does (step 4), otherwise to the staging drive as before. **Run**: a
rule's "Copy now" (vault connected) or "Stage now" (vault away, staging
connected) approves the planner's copies for that device folder and starts
the apply; nothing but copies and updates is ever approved by a rule.
**Hierarchy prompt**: after a device scan the window gets a device report
(files not on a vault, per target what the planner lined up, folders
without a rule) and shows "PHONE scanned: Big vault is connected: 312 files
can go straight to it [Copy now]" / "Big vault is away. 312 files can wait
on the transit drive [Stage now]" / "2 folders have no backup rule yet".
**Auto-run** (D3): per rule, off by default; when on, the copies to a
connected vault are approved and applied right after the device scan and a
notice reports it. **History**: the drive panel's History now lists scans,
applied sessions, files received and sent per source or target, manual
jobs and role changes (one query over the existing tables; no
`drive_events` table was needed). The Overview's Next block counts folders
that need a rule.

M5 built 2026-12-20: version 1.0.0; NSIS installer only (`--bundles nsis`,
per-user install under `%LOCALAPPDATA%\Programs\Vault Backup`, no
administrator password, English, Start-menu folder, WebView2 bootstrapper
fetched silently when missing); a drawn app icon (the sidebar mark: purple
to blue gradient square with a V) regenerated at every size with
`tauri icon`; a *Release* GitHub Actions workflow that builds the installer
on a `v*` tag and attaches it to a draft release; the README rewritten
around installing, first steps and releasing. Unsigned: SmartScreen's
"More info → Run anyway" is documented. smartctl is bundled (D2, download
approved 2026-12-20): `src-tauri/resources/smartmontools/` holds the
unmodified 64-bit `smartctl.exe` and `drivedb.h` from smartmontools 7.5,
`COPYING.txt`, the source archive `smartmontools-7.5.tar.gz` and a
`NOTICE.txt` with origin, GPG and checksum verification; the bundle
installs the folder as `smartctl\` beside the exe, where health.rs looks
first.

Keep-awake (added 2026-12-20 after the "is it safe to sleep?" question):
`power.rs` holds a system-required power request (PowerCreateRequest, the
kind a download holds; visible in `powercfg /requests`) while any
operation is registered in `ops`, and clears it when the last one ends.
The screen may still turn off; only sleep is held back. Settings →
Background has the switch (`keep_awake`, on by default). Sleep or a lock
never damages a vault anyway: copies go through a `.vbtmp` file that is
flushed, verified and only then renamed, and a cut copy comes back as a
pending change.

Batch of 2026-12-22 (from the first days on the installed 1.0.0):

- **Disk-check flag.** A drive pulled without a safe eject carries Windows'
  dirty bit; Windows offers to scan it and the app used to carry on
  regardless. `health::volume_dirty` now reads it: first through the volume
  itself (works for administrators), then through the storage provider
  (`Get-Volume`'s OperationalStatus "Scan Needed", which standard users can
  read; `Win32_Volume` and `fsutil` cannot be used without elevation). The
  health light turns amber with the reason and a "Check the drive now"
  shortcut to Drive tools; `apply` writes nothing to a flagged drive and
  leaves every approved change waiting with the reason on it until chkdsk
  has cleared the flag. Reads, scans and the Library are unaffected.
- **Scan progress.** `ScanProgress.expected_files` carries the previous
  scan's count (or the number of candidates); the drive row, the drive
  panel, the Overview and Activity show a bar with a percentage, or a
  moving bar on a first scan, and the current path is clipped instead of
  stretching its box (`.ellipsis` needs a shrinkable parent: fixed in CSS
  for grids, flex rows and cards).
- **Scan speed.** The scanner compared and wrote the catalog one file at a
  time, and a deep scan committed (and so flushed to disk, with
  `synchronous=FULL`) before hashing every file: ~10 ms per file whatever
  its size. Now a scan loads the location's record into memory (one
  query), walks without touching the catalog, hashes only files that are
  new, changed or never hashed (four at a time, buffer sized to the file,
  memory-mapped multi-core BLAKE3 from 8 MB), then writes the differences
  in one transaction and forgets what is gone by set difference. The
  catalog runs WAL with `synchronous=NORMAL`. Benchmark, 15 757 files /
  485 MB on the SSD, debug build: rescan 2.5 s → 0.9 s (the walk itself),
  first deep scan 184 s → 2.6 s, deep rescan 2.2 s → 1.0 s. What is left
  is the directory walk; a parallel walker (the `ignore` crate's) is the
  next lever if USB drives still feel slow.
- **Long paths.** Checked, not changed: std opens paths past 260
  characters in their `\\?\` form and the raw copy does so explicitly; a
  new engine test copies to a 300+ character destination.
- Scans still run one drive at a time (a flat-out parallel read of several
  USB drives has reset the hub before); that stays.

M8 left out: the *mirror* mode (erasing from the vault what a device
dropped goes against the archive purpose, so rules only add and update;
the column exists for later), per-rule schedules (the Sunday rhythm stays
global), and health events in the history (health is not stored).

## 0. What prompted it

After using v3 the owner asked for:

- a collapsible sidebar; far less explanatory text on every page (hover or
  click for more);
- an Overview that reflects the purpose of the app (keeping files safe), not
  a list of counters;
- drives that take less room, hidden until expanded, and identified by
  something other than letter or label, since both may change;
- a way to see the health of the disks;
- a Catalog that works like a file manager over all vaults, with the figures
  per kind of content (Music, Videos, Documents…), how much of it has a
  second copy (cloud or another drive), a clickable tree, and space
  management;
- duplicates folded into one smarter, easier flow (the current page's two
  scopes appear to do nothing);
- backup jobs that are proposed by the app, editable, and follow the
  hierarchy (vault log, connected-drive log, best vault, offer the transit
  drive when it is the one connected).

What the current catalog shows (read-only check on 2026-12-20): one vault
scanned, 525 files under a single root folder `07022026` (not under the
standard folders), 512 with checksums, 13 duplicate groups inside that
drive and none across drives. That explains the Duplicates page: the
"Across drives" scope *includes* same-drive groups, so with no cross-drive
duplicates both buttons show the same 13 groups. It is a design flaw, not a
dead button; v4 removes the two scopes (section 7).

## 1. Shell and tone

- **Sidebar** collapses to an icon rail (click the brand mark or press
  `Ctrl+B`); the state is remembered. Collapsed, each icon has a tooltip and
  a badge for counts (pending changes, running operations).
- **Text budget**: every page gets a title and at most one line. Everything
  that is explanation today moves behind a small `?` next to the title (a
  popover) or into tooltips on the control it explains. Dialog bodies keep
  the one sentence that states the consequence.
- **Density**: tables and rows instead of cards wherever the content is a
  list; cards only for the few things that are "one each" (a drive's detail
  panel, a backup rule).

## 2. Drive identity (letter and label may change)

Today a drive is known by the **marker file** at its root (`.vault-backup.json`,
carrying the app's own id), with the bare path trusted only when a marker
could not be written. The letter is never used for identity; the label is
only shown. The weakness is in the display and in the "no marker" case:

- the name shown is whatever the owner typed at registration (for the 4 TB
  drive it is `G:`), which looks like a letter;
- after a **format** the marker is gone and the drive is a stranger.

v4:

- Every location stores, besides the marker id: the **volume serial number**
  (Windows assigns it at format, `GetVolumeInformationW`, already called),
  the **hardware serial / PNP id** of the physical disk (from
  `Win32_DiskDrive` and `MSFT_PhysicalDisk`, also what the health check
  uses), and the **volume label** as seen last.
- Recognition order: marker → volume serial → hardware serial. A hardware
  serial match with no marker and a different volume serial means "this is
  VERBATIM HD after a format": the app says so and offers to re-register it
  under the old record (the file records are reset; the identity, name,
  history and folder assignments survive).
- Display everywhere: **nickname** (what the owner calls it) in bold, role
  badge, then the current letter and label in muted text: `Big vault ·
  vault · now G: "G"`. The nickname is editable in the drive panel; the
  registration dialog suggests the label, not the letter.

## 3. Overview: "Is my data safe?"

Replace the counters with four blocks, top to bottom:

1. **Protection** (one wide bar per standard folder, across all vaults):
   how much is *on a vault* (safe), *with a second copy* (safer: cloud or a
   second vault, see decision D1), *only on a device or staging drive*
   (unprotected), *unknown* (never checksummed / stale record). Hover a
   segment for the count and size; click to open the Library on that folder
   filtered to that state.
2. **Next** : the next backup day and what to connect for it (today's
   recommendation), the approvals waiting (one number, one button), and any
   proposed backup rule not yet accepted (section 8).
3. **Drives**: one compact row per registered drive: health light, online
   dot, nickname, role, free bar, last scan. Click → the drive panel on
   Drives & vaults. Unregistered drives are not listed here.
4. **Attention**: health warnings, incomplete scans, drives not seen for
   more than N days (records getting stale), catalog warnings.

Recent sessions move to the Sessions page; manual-job status moves to
Backup rules.

## 4. Drives & vaults

- Default view: a **table** of registered drives (same row as the Overview
  strip plus file count and size). Click a row to expand its **panel**
  in place: identity (nickname, serials, marker state), health details,
  role and role history, folders assigned to it (vaults), trash, drive
  tools. One panel open at a time.
- **Other drives connected now** (unregistered, not ignored) are a
  collapsed group at the bottom: `2 other drives` → expand to register or
  ignore. Ignored drives sit under a second collapsed group.
- The role-change dialog keeps its warnings, shortened to one line each.

## 5. Disk health

(See the research notes appended in section 5.1 once in; the design below
assumes the findings there.)

- A **health light** per registered drive: green (SMART says OK, no
  warnings), amber (warning counters, high temperature, scan found
  problems, or SMART unreadable through this USB bridge), red (SMART
  predicts failure, reallocated or pending sectors growing, read errors
  during the last scan or copy), grey (not connected).
- Numbers shown in the drive panel: temperature, power-on hours,
  reallocated / pending / uncorrectable sectors, wear (SSD), last SMART
  self-test result, plus the app's own evidence: read errors seen while
  scanning or verifying, incomplete scans, copy failures.
- Polling: on connection and every 30 minutes while connected; a SMART
  short self-test can be started from the panel.
- The app's own evidence counts even when SMART is hidden by the bridge,
  which is common with cheap USB enclosures: a verify failure on an
  otherwise healthy copy chain turns the light amber and says why.

### 5.1 Research notes (disk health)

Checked 2026-12-20, on this PC where noted:

- **Windows built-in, no admin.** `MSFT_PhysicalDisk` (`Get-PhysicalDisk`)
  gives `HealthStatus` (Healthy / Warning / Unhealthy / Unknown),
  `OperationalStatus`, bus type (USB, NVMe) and media type; it works
  without elevation (verified here). For USB drives it is a coarse flag that
  stays "Healthy" until I/O is already failing.
  <https://learn.microsoft.com/en-us/windows-hardware/drivers/storage/msft-physicaldisk>
- **Windows built-in, admin.** `MSFT_StorageReliabilityCounter`
  (temperature, wear, power-on hours, read/write error totals) needs the
  USB bridge to forward SCSI log pages, which most do not, and failed here
  without elevation ("Access to a CIM resource was not available").
  `MSStorageDriver_FailurePredictStatus` in `root\WMI` normally has no
  instance for USB disks and was "Access denied" here. Windows' own
  Settings drive health covers NVMe only.
  <https://learn.microsoft.com/en-us/windows-hardware/drivers/storage/msft-storagereliabilitycounter>
- **smartmontools.** `smartctl -j -a /dev/pdN` reads SMART through most
  bridges (`-d sat`, plus JMicron, Sunplus, Cypress, Prolific, ASMedia and
  USB-NVMe types, chosen automatically from its USB id database). On
  Windows it needs administrator rights for SCSI pass-through, which the
  app's existing elevated worker already provides. License GPL-2.0-or-later:
  shipping an unmodified `smartctl.exe` beside this app and running it as a
  separate process is "mere aggregation"; the app stays MIT, and the
  installer must include the GPL text and the matching source archive (SSD
  Sentinel, a Rust + Tauri 2 app, does exactly this).
  <https://smartmontools.org/wiki/Supported_USB-Devices>,
  <https://www.smartmontools.org/ticket/1184>,
  <https://www.gnu.org/licenses/gpl-faq.html#MereAggregation>,
  <https://github.com/yuefdev/ssd-sentinel>
- **CrystalDiskInfo** (MIT) hand-rolls the same per-bridge pass-through
  probing in C++ and also requires elevation; it "partially supports USB
  drives". <https://github.com/hiyohiyo/CrystalDiskInfo>
- **Rust crates.** None mature for Windows SMART (`hdd` Windows TODO,
  `libatasmart` Linux only, `smartctl-rs` Linux only). Realistic: the `wmi`
  crate for `MSFT_PhysicalDisk`, and smartctl as a child process.
- **Thresholds with evidence** (Backblaze's five attributes): red when
  SMART overall status fails, reported-uncorrectable (187) > 0, current
  pending (197) or offline-uncorrectable (198) > 0, or Windows says
  Unhealthy; amber when reallocated sectors (5) > 0, temperature ≥ 50 °C,
  SSD wear ≥ 80 %, or SMART is unreadable; green otherwise.
  <https://www.backblaze.com/blog/what-smart-stats-indicate-hard-drive-failures/>
- **Polling**: on plug-in, before and after a backup session, otherwise
  every 30 minutes (smartd's default), with `-n standby` so a sleeping disk
  is not woken.

Applied to section 5: tier 0 is the Windows flag plus the app's own I/O
evidence, labelled "basic" and never shown green on its own; tier 1 (D2)
bundles smartctl and runs it through the elevated worker for the numbers;
when the enclosure hides SMART the panel says so and offers a retry with
`-d sat`.

## 6. Library (replaces Catalog)

A file manager over everything the app knows, in one tree.

- **Tree** on the left: the standard folders as roots, merged across all
  vaults (`Pictures` shows the union of every vault's `Pictures`). Below the
  standard folders, non-standard roots per vault (such as `07022026`) and
  the staging and cloud copies.
- **Rows** on the right: folders then files, with columns: name, size,
  files (folders), **where** (which vault holds it; several if duplicated),
  **second copy** (cloud / other vault / none), checksum state, modified.
  Sorting and a quick filter; search stays as a box at the top and shows
  results in the same table.
- **Metrics header** for the selected folder: size and count by extension
  family (photos, video, audio, documents, archives, other), share on a
  vault, share with a second copy, share only on devices.
- **Actions** on a selection are the planner's, never direct: assign this
  folder to a vault, propose a move to another vault (space management),
  propose a second copy (if D1 says yes), erase duplicates (section 7),
  open in Explorer, restore from trash.
- **Space** tab: per vault, a bar by standard folder; below it "what would
  free space": trash batches, released staging copies, duplicates inside
  the drive, folders assigned elsewhere; each with a button that creates
  the pending changes.

## 7. Duplicates, folded in

(See the research notes in 7.1 once in.)

- No separate page. The Library's **Space** tab has a *Duplicates* section,
  and duplicate marks appear inline in the tree (a `×2` badge on a file or
  folder that exists elsewhere).
- One list of groups with a chip filter: *inside one drive* (wasted space)
  and *on two drives* (either an intended second copy, see D1, or a leftover
  of an old copy). The current "within" / "across" scopes go away, and
  "across" means *at least two drives*, which fixes the no-op buttons.
- **Keep rule**, applied by default and shown on every group so it can be
  overridden: keep the copy under the folder's **assigned vault**; otherwise
  the copy *not* in `Unprocessed`; otherwise the one with the shortest path;
  otherwise the oldest (first) copy. Options: prefer newest instead of
  oldest; treat a chosen folder as reference (never removed); ignore groups
  under a size.
- **Folder pairs first**: when two folders are identical (or one contains
  the other) the list shows them as one row ("`Pictures/2024` on Big vault
  also under `Unprocessed/old phone`, 1 240 files, 8.1 GB") with one
  action, instead of 1 240 groups.
- **Previews** for images and video thumbnails in a group; similar (not
  identical) photos only if the research says it is cheap enough (7.1).
- Every action is a pending *erase* with the keeper recorded, as today, and
  lands in the drive's trash.

### 7.1 Research notes (duplicates)

What the established tools do, checked 2026-12-20:

- **Pipeline.** All of them group by size, hash a small head (czkawka also
  the tail) and only then the whole file; fclones never compares bytes and
  relies on 128-bit-plus hashes, jdupes insists on a final byte compare.
  Caches are keyed by path, size and mtime and dropped when any differs.
  Our catalog already stores BLAKE3 per file with size and mtime, so the
  app has the cache; what it lacks is the head-hash prefilter for new
  candidates (cheap to add in the "checksum candidates" step).
  Sources: fclones <https://github.com/pkolaczk/fclones>, czkawka core
  <https://github.com/qarmin/czkawka/blob/master/instructions/INSTRUCTION_CORE.md>,
  jdupes <https://codeberg.org/jbruchon/jdupes>, rmlint
  <https://rmlint.readthedocs.io/en/latest/rmlint.1.html>.
- **Keep rules.** rmlint ranks with a default of *first-named path, oldest,
  alphabetical* and lets paths after `//` be tagged originals that are
  never removed; dupeGuru has *reference folders* whose files can never be
  marked ("a security measure"); czkawka protects "Ref" folders and selects
  "all except one" by oldest / newest / biggest / shortest path; fclones
  orders by priority and keeps at least `n` replicas. digiKam's photo
  dedup picks the reference by "older or larger" or a preferred folder.
  Sources: <https://rmlint.readthedocs.io/en/latest/tutorial.html>,
  <https://dupeguru.voltaicideas.net/help/en/folders.html>,
  <https://docs.digikam.org/en/left_sidebar/similarity_view.html>.
- **Similar photos.** czkawka uses the `image_hasher` crate (16×16
  gradient hash, Hamming distance ≤ 10 by default, BK-tree lookup); video
  similarity needs ffmpeg and changed engines in its latest release.
  Verdict: images are worth it (one crate, hash cached in the catalog),
  video is not for now.
- **Safety patterns.** Dry run first, trash instead of delete, at least one
  copy per group by construction, whole-folder matches shown as one row,
  and a re-check of size and mtime right before anything is moved
  (czkawka refuses when a folder changed since the scan).

Applied to this app (what section 7 adopts): the keeper is the copy at its
canonical place (assigned vault, proper top-level folder rather than
`Unprocessed`, then oldest, then shortest path); `Unprocessed` is never the
keeper when a cataloged twin exists; the options are *assigned folders are
reference*, *tie-break oldest / newest / shortest*, *intended second copies
are not duplicates* (with D1) and *similar photos on/off with a strictness
slider*; groups are clustered by (keeper folder, other folder) pair with
one action per pair, thumbnails side by side for photos, and the existing
keeper re-check before every erase stays.

## 8. Backup rules (replaces Manual jobs)

A **rule** is "folder X of device D goes to vault V (through staging when
the vault is away), mode add-and-update or mirror". Rules are what the
planner already does implicitly through folder assignments; v4 makes them
visible, proposed, and editable.

- **Proposed rules** appear when the app sees a device folder with no rule:
  the Overview's *Next* block and the Backup rules page list them as cards
  with the proposed vault and the reason ("Pictures is assigned to Big
  vault"; "Documents also goes to the cloud folder"). Accept, edit (vault,
  mode, exclusions), or dismiss.
- **Hierarchy** when a device is connected (the algorithm the owner
  described):
  1. The vault's own log: what each vault holds (the catalog) and when it
     was last seen (fresh or stale record).
  2. The connected drive's log: what the device holds now (scan on
     connect), what of it is already on a vault, on staging, nowhere.
  3. Choose the target per folder: the rule's vault; else the vault that
     already holds that folder's neighbours; else the online vault with the
     most free space; else the vault with the most free space last seen.
  4. If the target vault is connected: propose the copies for approval
     (direct). If only the **staging / transit drive** is connected: ask
     *"Big vault is away. Stage these 312 files (2.1 GB) on the transit
     drive now?"*; yes creates the staged copies. If both are connected:
     the direct copy is proposed and the transit drive is left alone.
  5. The Sunday recommendation stays as the batching rhythm for vaults.
- **Auto-run** per rule (decision D3): *ask each time* (default) or *run
  when both ends are connected* with the result reported, never silently
  erasing anything.
- **Logs**: a per-drive history (scans, sessions, rule runs, health events)
  in the drive panel; Sessions keeps the global list.

## 9. Settings and small things

- Settings lose their paragraphs; each control gets a tooltip.
- Catalog maintenance stays where it is.
- Keyboard: `Ctrl+B` sidebar, `Ctrl+F` search in Library, `Esc` closes
  panels.

## 10. Data model changes

- `locations`: `nickname`, `volume_serial`, `hardware_serial`, `pnp_id`,
  `health_json`, `health_checked_at`.
- `rules`: id, device_location_id, folder, vault_location_id, mode,
  excludes, auto_run, status (proposed | active | dismissed), created_at.
- `second_copies` (only with D1): folder → location that holds the second
  copy.
- `drive_events`: location_id, at, kind (scan, session, rule_run, health,
  error), detail.
- `files`: an `ext_family` column is not needed; families are derived from
  the extension at query time with an index on `rel_path` suffix if slow.

## 11. Decisions (taken 2026-12-20)

- **D1 Second copies.** Today the rule is one copy per file across vaults
  (Documents also in the cloud). The owner wants to see "percentage with a
  copy on another drive, as safer". Options: (a) keep single-copy and show
  protection as *on a vault* / *also in the cloud* only; (b) allow a
  per-folder **second copy** on a chosen vault, kept in step like the cloud
  copy, excluded from duplicate proposals. (b) uses vault space and writes
  twice; it is what "safer" really means for Pictures.
  **Decided: (a), single copy.** Protection shows *on a vault* and *also
  in the cloud*; no `second_copies` table.
- **D2 Health source.** Windows built-in data only (free, no admin, but
  little more than a Healthy / Unhealthy flag for USB disks) or also ship
  `smartctl` (temperature, hours, sector counts through most enclosures;
  needs the elevated worker once per check; GPL text and source archive in
  the installer). See 5.1. **Decided: ship smartctl.** Note: every
  smartctl read goes through the elevated worker and so shows a UAC
  prompt; automatic checks use the Windows flag, SMART is read on demand
  (and optionally at each connection when the owner accepts the prompt).
- **D3 Auto-run of accepted rules.** Ask each time, or run when both ends
  are connected (copies only; never erases). **Decided: ask each time.**
- **D4 Order.** **Decided: M6 (shell, drives, overview) first**, then M7
  Library, then M8 Backup rules.

## 12. Milestones

- **M6 Shell and drives**: collapsible sidebar, text budget, drive table
  with panels, identity by serials with the "formatted drive" recovery,
  health light with Windows data (D2 may add smartctl), new Overview.
- **M7 Library**: tree, metrics, where / second copy columns, Space tab,
  duplicates folded in with the keep rule and folder pairs, the Duplicates
  page removed.
- **M8 Backup rules**: rules table, proposed rules, hierarchy prompts
  (transit drive), auto-run option, per-drive history.
- M5 (installer) stays after these, as agreed.
