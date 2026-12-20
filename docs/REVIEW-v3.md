# Vault Backup — code review after v3 (2026-12-20)

Reviewed at commit `22d03ab` (Milestone 4 + v3). Three independent read-throughs
(copy engine / Files / worker / drives; planner / catalog / schedule; React UI)
plus spot checks and two probes on Windows. Tests: 26 Rust pass, `tsc` clean,
`cargo clippy` only style nits.

**Status 2026-12-20 (hotfix batch, `679dc98`):** fixed #1–#14 plus #15, #17 (partly), #23, #24 (partly), #25, #26 and the
mirror pass's case-sensitive comparison; added free-space pre-checks, a flush to disk and a size check before any file is replaced,
planner-erase batches that the retention purge never touches, and a keeper re-check before every erase or release.

**Status 2026-12-20 (S3 batch, in the working tree):** fixed the rest of S3 — #17 (folders of a selected folder are created at the
destination, so empty ones survive a copy or cross-drive move), #18 (into-itself, onto-itself and same-drive checks compare paths
without regard to case), #19 (drive tools refuse a drive any scan, copy, backup or disconnect is using; shown as a blocker), #20
(apply compares the live destination with the catalog record and fails with "changed since this was planned" instead of replacing
an edited vault file), #21 (the folder watcher lets go of a watched root before the eject and takes it back if the eject fails),
#22 (list_locations, add/remove_location, delete_to_trash, file_checksum, trash list/restore/purge and catalog_health run off the
main thread), #24 (a `pending_questions` command re-asks open conflicts on load and on window focus; Activity shows "waiting for your
answer"), #27 (rejected proposals stay rejected: the planner leaves rejected files out of its queries, rejected rows survive a rebuild
while their file is known, and the 50 000 cap is shared across kinds), #28 (tool output decoded from the OEM code page; chkdsk exit
codes 1/2/3 and "in use" reported for what they are), #29 (keyed fragments; Pause/Resume on every page reads the backend state),
#30 (an unlabeled drive needs the word FORMAT). Also #16 from S2: trash from the Files page goes to the nearest registered root, so
the trash browser on Drives & vaults lists it (an unregistered drive still uses its drive-root trash folder). Still open: the S4
list and the "suspected" list.

Severity: **S1** can lose or corrupt user data, or is a security hole · **S2**
breaks a feature or blocks the app · **S3** wrong but recoverable · **S4** polish.
"Confirmed" = read at the cited line (and probed where noted). "Suspected" =
needs a test on real hardware.

---

## 1. Bugs to fix

### S1 — data safety and security

| # | Where | What goes wrong | Fix |
|---|---|---|---|
| 1 | `engine.rs:198-205`, `:245` | **Read-only source files cannot be copied.** `CopyFileExW` copies the READONLY attribute onto the `.vbtmp`; `set_mtime` then opens it for write → "Access is denied" (probed). Every `.git/objects/*`, many camera dumps and DVD rips fail, and `is_access_denied` sends them to the UAC "retry as administrator" prompt, which fails the same way. | Set the timestamp through a `FILE_WRITE_ATTRIBUTES` handle, or clear READONLY on the tmp before `set_mtime` and restore it after the rename. Add a test with a read-only source. |
| 2 | `worker.rs:60-66`, `drives.rs:400` | **The elevated worker runs any job it is handed.** Guards (Windows drive, registered vault, typed confirmation) run only in the app; the job file sits in user-writable `%LOCALAPPDATA%`. Any user-level process can write `{"kind":"drive","op":{"op":"format","letter":"C"…}}` and launch `vault-backup.exe --worker`, or swap the file between write and the elevated read; the user approves a prompt they were expecting. | Re-run the system-drive / exe-drive / file-system checks inside `drives::run`; pass a BLAKE3 of the job bytes on the command line and verify it in `worker_main`; refuse `Format`/`Convert` without that hash. |
| 3 | `locations.rs:93-97` | **A stranger's drive on a vault's old letter is treated as the vault.** Without a marker, `online = root.is_dir()`; vault roots are bare letters (`E:\`), so an unregistered stick that gets `E:` is "the vault": folders are created on it, `.vbtmp` cleaned, trash purged, a deep scan runs (and can prune the real vault's records), and Apply would write to it. The unknown-drive prompt is suppressed. | Record at registration whether the location had a marker (and the volume serial); trust a bare path only for marker-less registrations. |
| 4 | `plan.rs:350-395`, `apply.rs:102-104`, `ops.rs` trash purge | **Planner deletes/releases trust a stale offline catalog, and the retention setting makes them permanent.** A `delete` on vault A because the catalog says vault B holds the file is applied by moving to trash without re-checking anything; B may have been offline for months. With `trash_keep_days` set, the trashed file is purged on the next attach. | Only propose `delete`/`release` when the keeper's last scan is newer than the catalog row the action relies on; never auto-purge batches produced by planner deletes; keep non-identical deletes out of "Approve all". |
| 5 | `scan.rs:234`, `scan.rs:358`, `sync.rs:283-318` | **Prune after a partial walk.** Unreadable subfolders (USB hiccup, permission) are skipped silently; if fewer than half the files vanish, `prune_files` deletes their records, the planner re-copies them and trashes the good vault copies on arrival. Mirror mode has the same root cause and can trash large parts of a destination. | Count walk errors; any error → scan "incomplete", no prune, no mirror. |
| 6 | `db.rs:47`, `plan.rs:152,254,299,353` | **Case-sensitive path keys on case-insensitive drives.** `IMG_1.JPG` vs `img_1.jpg` are "different files": the vault copy is trashed and rewritten every session, then the next scan records the other case and the cycle repeats. | Add a lowercased `rel_key` column, make the UNIQUE index and joins use it (needs a versioned migration). |
| 7 | `engine.rs:225-228` | **Silent permanent delete fallback.** If `dst.strip_prefix(root)` fails (case difference, bad `trash_root` from the UI), the existing file is removed, not trashed. A file copied over a same-named *folder* also moves the folder to trash. | Return an error instead of removing; refuse file-over-directory at plan time; canonicalise paths before comparing. |

### S2 — broken features and blockers

| # | Where | What goes wrong | Fix |
|---|---|---|---|
| 8 | `sync.rs:143-232`, `:238-271` | **Write transaction held for the whole copy phase and while waiting on the user.** `BEGIN` … `ask_conflict` (blocks until the user answers) … `COMMIT`; then `BEGIN` … `run_copies` (hours) … `COMMIT`. Every other writer (scans, approving actions, settings, the watcher) hits the 30 s busy timeout → "database is locked". `scan.rs:319-335` likewise holds the lock while hashing multi-GB files. | No transaction around I/O: collect catalog rows in memory and commit in short bursts. |
| 9 | `watch.rs:117-118` | One DB error (`?` inside the loop, likely given #8) **kills the watcher thread**: no drive detection, schedule or auto-scans for the rest of the session. | Log and `continue`. |
| 10 | `ops.rs:229-245`, `roles.rs:189` | **Apply and scan of the same location can run together**; apply's rows are pruned by the scan, done copies are re-proposed and re-copied with the vault file trashed. Same race on the cloud folder (watched and an apply target). | Refuse apply while `scan:<id>` runs; defer watcher rescans while `apply:<id>` runs. |
| 11 | `db.rs:130-155` | **Catalog quarantined on any open error**, not only corruption (a locked file or an I/O blip renames the catalog aside, losing approvals, folder assignments and retired-vault records). | Quarantine only on `SQLITE_CORRUPT` / `NOTADB`. |
| 12 | `Locations.tsx:409` | **"Give it a role" dialog can never be applied**: it renders only while `editing.kind === "ignored"`, so choosing a role unmounts it. | Gate on the stored location's kind. |
| 13 | `Jobs.tsx:200-205` | **Exclude textarea eats Enter**: the value is re-split and filtered on every keystroke, so a second line cannot be typed. | Keep a raw string while editing; split on save. |
| 14 | `Files.tsx:54-75` | **Explorer drop lands in the wrong pane on scaled displays and ignores the policy dropdown.** `position` is physical pixels compared with CSS `innerWidth` (at 150 % anything past ~⅓ counts as right; the 230 px sidebar is ignored); the effect closes over the first render's `policy`. | Divide by `devicePixelRatio` and hit-test the pane rects; read policy through a ref. |
| 15 | `files.rs:296,302,382` | **Two sources with the same name map to one destination** (`A\report.pdf` + `B\report.pdf` → one `report.pdf`): sharing violation in parallel, silent replace in sequence; KeepBoth computes `unique_name` at plan time so both get `(2)`. | Dedupe destinations at plan time; treat duplicates as conflicts or assign names incrementally. |
| 16 | `files.rs:160,256` vs `commands.rs:322` | **Trash from the Files page is unreachable in the UI**: it goes to the *drive root* trash, but the trash browser is per registered location and walks down from its root. | A per-drive trash listing on the Files page, or trash under the nearest registered root. |

### S3 — wrong but recoverable

| # | Where | What goes wrong | Fix |
|---|---|---|---|
| 17 | `files.rs:290-299`, `:462-468` | Cross-drive move drops empty folders; a no-op move (`E:\A\B` into `E:\A`) still deletes B's empty subfolders. | Enumerate dirs too; skip phase 3 when nothing moved. |
| 18 | `files.rs:216,328` | Folder-into-itself and self-copy checks are case-sensitive on folder names (`e:\photos\2024` vs `E:\Photos`) → files land at `Photos\2024\Photos\…`. | Canonicalise both sides. |
| 19 | `drives.rs:374-397` | Drive tools can format / `chkdsk /f /x` / `convert /X` a drive a Files transfer is writing to. | Refuse while any op touches that letter. |
| 20 | `apply.rs:114-134` | Apply never re-checks the live destination: a Document edited on the vault on Saturday is replaced by Sunday's staged older version. | `engine::compare` against the destination; fail with "changed since planned". |
| 21 | `ops.rs:262-300`, `watch.rs:159` | Eject fails for watched roles: the watcher still holds a handle on `to Backup`. | Unwatch before eject. |
| 22 | `commands.rs` (sync commands) | `file_checksum`, trash list/purge/restore, `list_locations`, `catalog_health`, and `rebuild_plan` inside add/remove location run on the main thread and freeze the window. | `#[tauri::command(async)]` + `spawn_blocking`. |
| 23 | `App.tsx:116-239`, `Files.tsx:54-75`, `Settings.tsx:18`, `Sessions.tsx:164` | Listeners registered after StrictMode cleanup are never removed (dev doubling); `store` is a new object each render so Settings/Sessions refetch on every progress event and can overwrite an in-flight save. | `cancelled` flag in `.then`; depend on `[]`/`[refreshKey]` or memoise `store`. |
| 24 | `Prompts.tsx:23`, `scan.rs:46-70` | A conflict question queues behind other prompts (backup-day, unknown drive) and the engine thread waits with no hint; no command lists pending questions, so a window reopened from the tray never sees it. | Conflicts and denied prompts jump the queue; `pending_questions` command re-emitted on window show; Activity row says "waiting for your answer". |
| 25 | `engine.rs:178` | `move_to_trash` renames over an existing trash entry: delete, recreate, delete within one second loses the first version. | `unique_name` the trash target. |
| 26 | `engine.rs:207-212` | Verify hashes are not cancellable or pausable (two full reads of a 50 GB file during which Stop does nothing). | Own hashing loop that checks `cancel`. |
| 27 | `plan.rs:154,256,111` | Candidate queries `LIMIT 50_000` ordered by `rel_path`; rejected rows stay "desired", so a big rejected folder starves everything after it alphabetically; `truncate(MAX_ACTIONS)` drops `vault_to_cloud` first. | Exclude rejected keys in the query; cap per kind. |
| 28 | `drives.rs:467,473` | Tool output decoded as UTF-8 (it is OEM code page → mojibake on non-English Windows); `chkdsk` exit 3 reported as success; "scheduled at next restart" shown as green. | Decode with the OEM code page; map chkdsk exit codes. |
| 29 | `Jobs.tsx:378`, `Jobs.tsx:74`, `Pending.tsx:131`, `Files.tsx:303` | Fragment without key in run history; Pause state kept locally per page, so pausing from Activity shows "Pause" elsewhere and needs two clicks to resume. | `<Fragment key>`; read pause state from `opStates`. |
| 30 | `DriveTools.tsx:71,136`, `drives.rs:387` | Format confirmation on an unlabeled drive is just the letter ("e"). | Require `FORMAT E: <size>` or the word FORMAT. |

### S4 — polish

- `files.rs:290` Files-page copies have no excludes: a location root drags `.vault-backup-trash`, `System Volume Information`, `Thumbs.db` and other transfers' `.vbtmp` along.
- `worker.rs` mapped network drives are not visible to the elevated token (`Z:` → "not found"); resolve to UNC first.
- `trash::purge` purges every batch when only one of `base`/`stamp` is given; `delete_location` leaves orphan `actions`; `clean_temp` walks the whole drive on every attach.
- `apply.rs` per-row autocommit with `synchronous=FULL` = 3 fsyncs per file.
- Naming drift: "Manual jobs" / "Backup jobs"; "location" everywhere on Drives & vaults; raw `kind` in Jobs; raw ISO date in Settings; `TrashReport.purged` doubling as "moved".
- No `@media` rules, no `:focus-visible`, modals without `role="dialog"`/focus trap/Escape; file rows not focusable (no arrows, Enter, Del, F2); `.check span !important` fights `.small`; `.card-off` pushes muted text below AA contrast.
- `window.prompt` for New folder / Rename (WebView2 support varies; the rest of the app uses the dialog plugin).

### Suspected — needs a test on real drives

- **FAT32 DST shift**: Windows reports FAT local-time stamps through the current DST bias, so after a clock change every file on a FAT32 device appears ±3600 s vs its NTFS vault copy; with `MTIME_TOLERANCE = 2` that is a full device → staging → vault rewrite twice a year. Treat equal size and |Δ| ∈ {3600, 7200} ± 2 as same, or compare hashes.
- OneDrive Files-On-Demand: deep scan / `hash_candidates` hydrates every placeholder (full download).
- Junction or symlink chosen as a Files-page source: `is_dir()` follows it but `WalkDir::follow_links(false)` does not descend the root link → "0 files", and a move then removes the junction.
- Names with trailing spaces or dots: `fs::rename(tmp, dst)` with a non-verbatim `dst` is normalised by Win32.
- `convert` stdin when the volume has no label (first answer is an empty line).
- Two concurrent `rebuild_plan` (watcher + scan thread) with different `seen_stamp`s may briefly delete each other's rows.

---

## 2. Opportunities for improvement

**Data safety**
1. Back up the catalog itself (`VACUUM INTO <vault>\.vault-backup\catalog.sqlite` on safe-disconnect). Approvals, folder assignments and retired-vault records live only in the catalog today.
2. Hash-based equality in the planner when both sides are hashed; skip mtime-only "replace" of identical content (phones re-export photos with new dates).
3. Periodic vault verification: re-hash a sample of vault files and report bit-rot.
4. Record which scan a `delete` relies on and show "B last verified on <date>" on the row.
5. "Accept this scan" when the prune guard fires, instead of only "reset records".
6. Deletion policy for Documents ↔ OneDrive (today a file deleted in OneDrive is always restored from the vault).

**Engine**
7. Free-space pre-check against `bytes_total` before starting.
8. Own read/hash/write loop for verified copies: one source read instead of copy + hash(tmp) + hash(src); pausable, cancellable, `FlushFileBuffers` before rename on removable media.
9. Size-sorted queue or a dedicated big-file worker, so small files keep flowing while a big one copies.
10. Retry on `ERROR_SHARING_VIOLATION` (Outlook, OneDrive) or a VSS snapshot of the source.
11. Preserve creation time; keep HIDDEN/SYSTEM but never READONLY on the tmp.
12. Elevated worker: progress file the app polls, and cancel.
13. Throughput and ETA in `JobProgress`; count the folder-rename fast path in totals.

**Catalog**
14. `PRAGMA user_version` migrations (needed for the case-insensitive key).
15. Prune `done` actions and old `scans` rows; `PRAGMA optimize` on exit.
16. A rebuild mutex so only one plan rebuild runs at a time.
17. Implement "devices connected since the last backup" in the recommendation (`db::last_sessions` is dead code).

**UI and product**
18. Collapse the nav: Overview · Pending · Drives & vaults · Files · More (Catalog, Duplicates, Jobs, Sessions, Activity, Settings). Activity could be a status strip in the sidebar.
19. Pending: bulk selection (checkboxes, Shift-click, approve selected) and a per-kind filter so erases get their own look.
20. Pre-emptive conflict summary: count conflicts before an Ask-policy transfer and offer Replace all / Skip all / Ask each once.
21. Persistent "Issues" panel (last N errors with op and time) instead of 9-second toasts.
22. Files pane: breadcrumb, sortable columns, keyboard model (Tab, arrows, Enter, Backspace, Del, F2, F5), right-click menu, destination shown on Copy/Move buttons, and a Trash entry per drive.
23. Show the effective default in the policy dropdown: "Use the setting (Newer wins)".
24. Overview leads with "what a backup session needs now" and last session per vault; demote catalog stats.
25. Trash browser as its own view with per-file listing and search (it is the only undo for erases).
26. Light theme / `prefers-color-scheme`, `:focus-visible`, `@media (max-width: 900px)`.
27. One confirmation pattern: in-app modal with typed confirmation for format and purge; native confirm for the rest.

---

## 3. Suggested order

1. **Hotfix batch (before any installer):** #1 read-only sources, #2 worker guards, #3 marker trust, #5 partial-walk prune, #7 silent delete fallback, #8/#9 transactions and watcher death, #11 quarantine rule, #12/#13/#14 UI blockers.
2. **Catalog correctness:** #6 case-insensitive key with a migration, #4 stale-delete rule, #10 apply/scan exclusion, #20 live destination check, FAT32 DST tolerance.
3. **Files page and tools:** #15–#19, #25–#30, excludes, per-drive trash.
4. **Then** the improvements, starting with catalog backup (1), free-space check (7) and the nav/Pending changes (18, 19).
