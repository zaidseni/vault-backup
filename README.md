# Vault Backup

A Windows desktop app that keeps many small devices (phones, USB sticks, SD
cards, laptops) backed up on a few big "vault" hard drives, through a staging
drive when a vault is in the drawer, with `Documents` mirrored to a OneDrive
folder as well.

Built with [Tauri 2](https://tauri.app) (Rust) and React + TypeScript.

## Install

1. Download `Vault.Backup_<version>_x64-setup.exe` from the latest entry on the
   [Releases](https://github.com/zaidseni/vault-backup/releases) page.
2. Run it. The installer is not code-signed, so SmartScreen shows
   *Windows protected your PC*: click **More info**, then **Run anyway**.
3. The app installs for the current user only (no administrator password) under
   `%LOCALAPPDATA%\Programs\Vault Backup`, with a Start-menu entry. WebView2 is
   part of Windows 11; on an older Windows the installer fetches it.

Updating: the app looks for a newer release once a day and when you ask
under **Settings → Updates**; choose **Install and restart** and it downloads
the installer, checks its signature and restarts into the new version. The
same installer run by hand over the old version also works. Uninstall from
*Settings → Apps*; the uninstaller asks whether to delete the app's data too.

Your data lives in `%APPDATA%\com.zaidseni.vaultbackup` (the catalog
`vault-backup.sqlite` and the settings). Nothing on your drives is touched
apart from one small marker file, `.vault-backup.json`, at the root of each
registered drive, the standard folders, and the `.vault-backup-trash` folder
where erased and released files wait.

## First steps

1. **Drives & vaults**: plug in a vault drive and add it with the role *Vault*.
   Do the same for the staging drive (*Staging*) and the OneDrive folder
   (*Cloud*). Scan each one once; the scan fills the catalog.
2. **Devices**: plug in a phone, stick or card and add it as *Device*. The app
   watches a `to Backup` folder on it. When it comes back, *Home* shows folder
   by folder what is new, changed, moved or gone since last time.
3. **Routines**: the app suggests one per folder it found, read as a
   sentence (*Keep everything in Pictures on PHONE on Big vault, when
   connected, asking first*). Accept, edit, or leave the folder out. A
   routine can also skip files, prefer a vault, add a cloud copy, or erase
   old files after a delay; *Run now* runs one straight away.
4. **Backup day**: the 1st and 3rd Sunday by default. The app lives in the
   tray, starts with Windows if you let it (Settings), and tells you which
   drives to plug in. Review the pending changes, approve, done.

## What it does

- **Folders first.** *Home* is the tree of your folders over all drives. Each
  one says how it stands (safe, not backed up, changed, gone), where it is kept,
  and the next step as one button. A drive is named when it has to be connected.
- **Hierarchy**: device → staging drive → vault → cloud. A file goes straight
  to its vault when both are connected; otherwise it waits on the staging drive
  and moves on at the next backup day. One copy per file on the vaults.
- **Plan ahead**: decide, erase duplicates, copy or move files between drives
  that are in the drawer. When the right drives are connected the app scans
  them, checks every planned file, and tells you once what can be done now,
  what waits for which drive, and what no longer holds. **Back up, Scheduled**
  lists every decision that is not carried out yet, by what it waits for;
  take any of it off again, a folder or a single file.
- **This computer**: see what in Downloads, Desktop, Documents, Pictures and
  OneDrive is not on a vault yet, and pick over time what to back up or leave.
  Nothing there is touched until you pick it. Files that a vault has can be
  taken off the computer, after both copies were compared.
- **Library**: browse every file the app has ever seen, even on a drive in the
  drawer; see what each vault holds. **Duplicates** shows what stays and what
  goes for each two folders: clean up, swap, or keep both. Different versions
  of a file are listed apart and never treated as duplicates; so are files
  with the same content but another name, of which only what you tick goes.
- **Safety**: the computer is kept awake while a backup runs (the screen may
  still turn off). Nothing is ever deleted outright. Erases go to the drive's trash,
  listed and restorable. Copies are verified with BLAKE3 checksums, and a
  duplicate is erased only when both copies match byte for byte. Files
  changed on a vault after the source are reported, never overwritten silently.
- **Drive identity and health**: drives are recognised by their marker, not the
  letter; the health light uses Windows' own reliability data plus SMART
  (temperature, hours, reallocated sectors) read with the bundled `smartctl`
  from [smartmontools](https://www.smartmontools.org) (GPL; licence, notice
  and source archive are installed next to it in the `smartctl` folder).

## Development

Prerequisites: Node.js 20+, Rust stable, Visual Studio Build Tools with the C++
workload, WebView2 (part of Windows 11).

```powershell
npm install
npm run tauri dev        # run with hot reload
npm run tauri build      # installer under src-tauri\target\release\bundle\nsis
cd src-tauri; cargo test # backend unit tests
```

The first `tauri build` downloads the NSIS toolkit (a few MB) into
`%LOCALAPPDATA%\tauri`.

### Releasing

Bump the version in `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml` and
`package.json`, commit, then tag and push:

```powershell
git tag v1.0.2
git push origin v1.0.2
```

The *Release* workflow builds the installer on GitHub, signs it with the
app's updater key and publishes the release with `latest.json`. Installed
apps see it under *Settings → Updates* within a day, or on *Check now*.

The updater key pair lives outside the repository, in `~/.tauri/vault-backup.key`
(private, with its password in `vault-backup.key.password`) and
`vault-backup.key.pub` (public, copied into `tauri.conf.json`). The private key
and password are the repository secrets `TAURI_SIGNING_PRIVATE_KEY` and
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. A local `npm run tauri build` needs the
same two as environment variables, or the signed updater artifact is not made:

```powershell
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content ~/.tauri/vault-backup.key -Raw
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = Get-Content ~/.tauri/vault-backup.key.password -Raw
npm run tauri build
```

Losing the private key means installed apps can no longer verify updates;
a new key then needs one manual install of a build carrying the new public key.

## Layout

```
src/                React UI (pages/, components/, api.ts bindings)
src-tauri/src/
  commands.rs       Tauri commands called from the UI
  db.rs             SQLite schema and queries
  locations.rs      Disk discovery, marker files, drive-letter changes
  scan.rs           Walking folders, exclusions, hashing, catalog scans
  plan.rs           The planner: what goes where, proposed as pending changes
  routines.rs       Routines: storage, matcher, suggestions, preview
  eject.rs         Safe eject: the USB device behind a drive, and who blocks it
  triggers.rs       When routines act: backup days, a time, scans, low space
  rules.rs          The device report and unattended routine runs
  keep.rs           Which copy of a duplicate stays: one rule for all
  planned.rs        Copies and moves planned while drives are away
  approvals.rs      What an approval was given for, checked after every scan
  ready.rs          What can be done now, and the notice about it
  scheduled.rs      Everything decided and not done yet; taking it back
  finish.rs         When everything is done: sleep, hibernate or shut down
  fresh.rs          Which drives were scanned since they were connected
  gone.rs           Most of a record is missing: what is gone, and the owner saying so
  claude.rs         Claude asks and suggests through a private pipe; it cannot approve
  suggest.rs        What Claude suggests, checked when made and when agreed to
  folders.rs        One tree over all drives: how each folder stands, and its next step
  news.rs           What a scan found new, changed, moved or gone since last time
  computer.rs       The computer's own folders: what is not on a vault, picks, freeing space
  twins.rs          Files whose names differ only in capitals: listed, never touched
  library.rs        Library browsing, space and duplicate folders
  engine.rs         Native copy engine with verify, pause and stop
  health.rs         Drive health (Windows reliability data, smartctl)
  worker.rs         Elevated helper for the few operations that need it
```

## Project definition

The goal, rules, architecture, risks and agreed decisions are in
[docs/PROJECT.md](docs/PROJECT.md); the current design is
[docs/DESIGN-v4-draft.md](docs/DESIGN-v4-draft.md). Read them before changing
the workflow.
