# Vault Backup

A Windows desktop app for managing backups across many small devices and a
few big "vault" drives, plus a synced OneDrive / SharePoint folder.

Built with [Tauri 2](https://tauri.app) (Rust backend) and React + TypeScript.

## What it does

- **Drives & vaults** – register every drive, USB stick, SD card, phone folder,
  network share or OneDrive folder. Each gets a small marker file so the app
  recognises it again even when Windows gives it a different drive letter.
  Online / offline state and free space are shown live.
- **Backup jobs** – "copy this folder to that vault". Two modes:
  *Add & update* never removes anything; *Mirror* makes the vault an exact copy
  and moves files deleted at the source into a dated `.vault-backup-trash`
  folder on the vault instead of deleting them. Optional checksum
  verification (BLAKE3) of every copy.
- **Check changes** – compare source and vault without copying. Highlights
  files that were altered *on the vault* after the source; a run never
  overwrites those silently, it reports them as conflicts.
- **Catalog** – every scanned file (name, size, date, optional checksum) is
  stored in a local SQLite database, so you can search for a file even when
  the drive that holds it is in a drawer.
- **Duplicates** – identical files by checksum, within a drive (wasted space)
  or across drives (your backup copies).

## Development

Prerequisites: Node.js 20+, Rust stable, Visual Studio Build Tools with the
C++ workload, WebView2 (ships with Windows 11).

```powershell
npm install
npm run tauri dev        # run with hot reload
npm run tauri build      # produce an installer under src-tauri/target/release/bundle
cd src-tauri; cargo test # backend unit tests
```

The catalog lives in `%APPDATA%\com.zaidseni.vaultbackup\vault-backup.sqlite`.

## Layout

```
src/                React UI (pages/, components/, api.ts bindings)
src-tauri/src/
  commands.rs       Tauri commands called from the UI
  db.rs             SQLite schema and queries
  locations.rs      Disk discovery, marker files, drive-letter changes
  scan.rs           Walking folders, exclusions, hashing, catalog scans
  sync.rs           Backup engine: copy, verify, mirror to trash
  compare.rs        Source vs vault comparison
```

## Roadmap

- Scheduled runs and a tray icon
- Direct Microsoft Graph access to SharePoint libraries that are not synced locally
- Phone import over MTP without mounting as a drive
- Restore wizard (pick a file in the catalog, copy it back)

## Project definition

The goal, rules, architecture, risks and agreed decisions are in [docs/PROJECT.md](docs/PROJECT.md). Read it before changing the workflow.
