# Vault Backup: project definition

Status: agreed on 2026-12-20 (decisions in section 14). Building starts from milestone 1.

## 1. Goal

A personal backup system for someone with many small devices (USB sticks, SD cards, phones, other computers, a OneDrive / SharePoint folder) and a few large hard drives called **vaults**. The vaults are where files finally live. The purpose is to **minimise the loss of crucial files**, with these constraints:

- The vaults have no RAID. Every write to a vault is a risk and wear on the drive, so **vault traffic is kept to a minimum**: few sessions, in batches, verified.
- Between vaults there are **no duplicate files**. A file lives on exactly one vault.
- Nothing is ever changed on a vault without the user's approval. The app proposes, records, and asks.
- The system must survive the user's habits: drives come and go, drive letters change, a vault may be away for months, a scan may be interrupted by pulling the cable.
- Roles can change over time: a vault can retire, a staging drive can be promoted, a device can become a staging drive.
- The end product is an installable Windows program (`.exe` installer).

## 2. Vocabulary

| Term | Meaning |
|---|---|
| **Drive** | Anything Windows mounts with a drive letter, plus the OneDrive / SharePoint sync folder. |
| **Role** | What the app does with a drive: **device**, **staging**, **vault**, or **ignored**. Roles are assigned by the user when a drive first appears and can be changed later. |
| **Device** | A source of files. Only its `to Backup` folder is looked at. |
| **Staging drive** | An intermediate drive (the spare 500 GB) that collects changes from devices so the vaults are written rarely and in batches. |
| **Vault** | Final storage. Standard folders at the drive root. One copy of every file across all vaults. |
| **Standard folders** | `Music`, `Documents`, `Pictures`, `Movies`, `Videos`, `Others`, `Unprocessed`. |
| **Record** | The app's catalog of a drive: every file's path, size, modified time and, after a deep scan, its checksum. Kept in a local SQLite database. |
| **Pending change** | One proposed operation on one drive (copy, replace, erase, move), with a reason, waiting for approval. |
| **Backup session** | One connection of a vault during which approved changes are applied, verified and the record refreshed, ending with a safe disconnect. |
| **Cloud copy** | The OneDrive / SharePoint sync folder. It is the second copy of `Documents` only; the app keeps `Documents` on the vault and in OneDrive in step. |
| **Marker** | A small hidden file (`.vault-backup.json`) written at a drive's root so the app recognises the drive again whatever letter Windows gives it. It carries the drive's id, name and role. |

## 3. Drive roles and their lifecycle

```
                 new drive appears
                        |
            "What is this drive?" prompt
        /        |          |         |         \
    device    staging     vault     cloud     ignored
        \        |          |         |
          role can be changed later in Drives & vaults
```

- **Device**: the app creates or finds `to Backup` at the drive root and the seven standard folders inside it. Everything else that is *inside* `to Backup` and is not one of the standard folders is moved into `to Backup\Unprocessed`. That happens when the drive connects and before every scan of it, so also for files put there later; copies planned for the old path are planned, and asked, anew. A device whose files were sorted is scanned by itself right after (also when an earlier sorting was never followed by a whole scan), unless automatic scans are paused. **Nothing outside `to Backup` is ever touched, read or catalogued.** When the device is connected, the app offers a scan of `to Backup`; while connected, changes inside `to Backup` are noticed and the record is refreshed. The device keeps its files; the app never deletes from a device.
- **Staging**: same seven folders at the drive root. Receives copies of device files that are not yet on a vault. Holds them until a backup session moves them to the vault and the vault copy is verified. After that the staging copy is released: it is moved to the staging drive's trash folder, so space is only reclaimed when the user purges it.
- **Vault**: seven folders at the root. Full scan on every connection; record refreshed before disconnect. Receives only approved, batched changes. Files are never deleted outright: an approved erase moves the file into `.vault-backup-trash\<date>\...` on the same vault, from where it can be restored or purged later.
- **Cloud**: the OneDrive / SharePoint sync folder. Only `Documents` is kept there, as the second copy. OneDrive itself does the uploading; the app only keeps the folder in step with the vault copy and catalogs it.
- **Ignored**: the app remembers the drive and never asks again.
- **Role change**: changing a role rewrites the marker and triggers a layout check and rescan. Retiring a vault (role → ignored or device) keeps its record as history so the app knows which files were on it and can propose moving them to another vault.

## 4. Where a file goes

The guiding principle: **vaults are connected to devices as rarely as possible.** New files always land on the staging drive first; vaults are written in batches, from staging, when the user decides.

```
device:\to Backup\Pictures\x.jpg
        |  (scan on connect; file not on any vault, not on staging)
        v
staging:\Pictures\x.jpg          <- copied as soon as device + staging are connected
        |  (Sunday recommendation: "connect vault B and the staging drive")
        v
vault B:\Pictures\x.jpg          <- copied in a backup session, verified by checksum
```

- The **relative path inside the standard folders is preserved** everywhere. `Pictures\2026\x.jpg` on the device becomes `Pictures\2026\x.jpg` on staging and on the vault.
- **Which vault:** the user assigns. When a batch on staging is ready, the app proposes a destination vault per standard folder (the last choice for that folder is remembered as the default) and the user confirms or changes it before anything is approved. The app never picks a vault silently.
- **Direct copies are allowed but not preferred.** If a device and a vault are connected and the staging drive is not, the app may propose the direct copy; it is listed as such so the user can decline and wait for staging.
- A file **already on a vault** and unchanged: nothing happens.
- A file on a vault but **newer on the device** (later modified time, different size or checksum): a *replace* is proposed, staged like a new file. The old vault copy goes to the vault's trash.
- The **same file on two vaults**: an *erase* of one copy is proposed. Which one stays is one rule for the planner and for Find → Duplicates (section 7).
- **Different files under one name on two vaults** are versions, not duplicates: they are only listed (Find → Duplicates → Different versions), and the user decides per folder.
- **`Documents` has a second copy in OneDrive.** Everything under `Documents` is kept both on its vault and in the OneDrive / SharePoint sync folder (a location with the role **cloud**). Differences between the two are proposed like any other change. All other folders are single-copy on one vault.

## 5. Rules the app never breaks

1. **Approval first.** No copy, replace, erase or move on a vault or staging drive without the user approving that change (individually or "approve all" for a listed set). *Clean up* on Find → Duplicates is such an approval, for the files on that card: they are compared and moved to the trash there and then, or when the drive is back.
2. **No silent deletion.** Erase = move to the drive's trash folder. The planner never deletes from a device; only a move the user plans by hand takes the original off it, into that drive's trash. A duplicate goes only after both copies were read in full and match, with both drives connected; both are read from their disks every time, whatever is on record about them, and one that reads differently is reported and costs nothing. *Clean up* covers exactly the files the card showed: if they changed since, it does nothing and shows them anew. An undo never puts the last copy of a file into the trash (a copy counts when its checksum matches or, where none is known, its size and date, and it is not known to be damaged), and before a trash is emptied the app says how many files in it have no other copy on record. A vault cannot be registered inside another, where a file would be its own copy.
3. **An approval is for the file as it was.** Size, date and checksum are kept with it. A file that changed since is asked about again; one that is gone is not acted on.
4. **Verify before trusting.** A copy is complete only when the destination's checksum matches the source. Until then the source copy is not released.
5. **Never prune on a bad scan.** A scan that finds nothing, or far fewer files than the record (less than half), is treated as a drive problem: the record is kept and the scan is flagged. If the files are gone because the owner moved or erased them, they say so on the drive's page, which shows what is gone, what is elsewhere and what has no other copy on record. That covers exactly the files shown: a new scan has to miss the same ones, with the drive's marker present, every folder read and none of the files answering by name (`gone.rs`).
6. **One job per hard disk, one full read at a time.** Copies, scans and checksums share one queue per physical disk (`lanes.rs`); parallel deep scans over USB have already caused Windows timeouts. A drive that connects gets the light scan only; full checksums are asked for or scheduled.
7. **Eject at once, safely.** Eject stops the app's own work on the drive and asks Windows until it lets go; it never forces. Updating the record first is a choice (Drives, right-click), since every connection starts with a scan anyway.
8. **Minimal vault traffic.** New files go to staging first; a vault is written in sessions, in batches, as rarely as the user chooses. Direct device-to-vault copies are the exception, never the default.
9. **The catalog is a cache.** If it is lost or damaged, drives are recognised again from their markers and rescanned. Nothing on any drive depends on the catalog. The one exception lasts as long as a format does: which file waits where is noted there (the files themselves lie in plain folders with a note beside them).
10. **No format while a file is only there.** A registered drive is wiped only when every file on it has a checked copy on another drive, looked at again right before (below).
11. **Claude suggests, the owner decides.** The connection for Claude (off until switched on) can read the record and store suggestions, nothing else. A suggestion becomes a change only when the owner agrees in the window, and is checked again then (`docs/DESIGN-v7-claude.md`).
12. **On this computer nothing happens by itself.** The owner's own folders are looked at by name, size and date only; nothing in them is sorted, planned, read or fetched from the cloud until the owner picks it (`docs/DESIGN-v8-computer.md`).

## 6. Schedule and recommendations

There is no automatic backup run. The app keeps the log and **recommends**.

- **On the 1st and 3rd Sunday of each month** the app produces a **backup recommendation**:
  - which devices have been connected since the last backup session and have files that are not yet on a vault (or newer than the vault copy), with counts and sizes;
  - which **vault** to connect (the one that holds, or will receive, those files) and which **device or staging drive** to connect with it;
  - what is already waiting on the staging drive and how much space the vault needs.
- The recommendation appears as a notification and on the Overview page, and stays until the session is done or dismissed. The app runs in the background from the system tray at login so the Sunday reminder appears even if the window is closed.
- Outside the schedule, the same information is always visible on the Overview page ("what would a backup session need right now").

## 7. Application logic

### Events the app reacts to

| Event | Reaction |
|---|---|
| Unknown drive appears | Prompt for role. |
| Device connects | Layout check inside `to Backup`; quick scan; *Home* shows by folder what changed since last time. |
| Change inside a connected device's `to Backup` | Rescan that folder after changes settle; recompute pending changes. |
| Staging drive connects | Layout check; scan; show what is waiting to go in and out. |
| Vault connects | Layout check; scan; recompute; then one notice (below). |
| User asks to eject | Stop or finish the app's work on every drive of that USB device, close the folder watches, eject; on request a quick rescan first. |
| Sunday (scheduled) | Build and show the recommendation. |
| Any drive disappears | Mark offline; pending changes stay. |

### The planner

Runs after every scan and whenever the user asks. Input: the records of all known drives (online or not). Output: the full list of pending changes, replacing earlier proposals but **keeping the user's decisions** (approved or rejected) when the same proposal reappears.

Proposal types:

- `copy` a file to staging or to a vault (new file);
- `replace` a vault or staging copy with a newer version;
- `erase` a duplicate from one vault (moves to trash);
- `release` a staging copy once the vault copy is verified;
- `move` a file from a retiring vault to another vault.

Copies and moves the user plans in the copier join the same list, already approved.

### Life of a pending change

```
proposed --approve--> approved --apply (both drives online, verified)--> done
   |                      |                                  \
   reject               waiting (a drive is offline)          failed (kept, with reason)
```

### Planning while drives are away

Every step except the last works from the record, so it needs no drive: deciding on proposals, asking for duplicates to be erased, and copying or moving in the copier, where drives that are away are listed from the last scan (`planned.rs`). The plan is kept in the catalog.

- **Checked when the drives come.** A drive with approved work is scanned first. Then every approved change is compared with what the scan found (`approvals.rs`): a file that *changed* goes back to waiting for a decision; one that is *gone* or turns out *not to be a copy* becomes "no longer valid"; one that *moved* is followed for a copy planned by hand, and asked about again.
- **One notice**, after the scan and never before it (`ready.rs`): what can be done now, what waits and for which drive, what no longer holds. *Do it now* / *Review* / *Later*.
- **Ready means every drive of the change is connected and was scanned since it was connected** (`fresh.rs`). An erase needs the drive of the copy that stays, too. The disk is compared with the approval once more when each file's turn comes, right before anything at the destination is touched; an approval withdrawn meanwhile counts.
- **One place to reconsider** (`scheduled.rs`, *Back up → Scheduled*): every decided change, by what it waits for, and those a scan took back with the reason. *Take off* touches no file: what the owner asked for is forgotten, what the app had proposed is a proposal again, what a routine would do by itself is not done for these files. It also counts while a run is under way, for the files whose turn has not come. *Undo* restores the decision with the size, date and checksum it was given for, unless the opposite was decided since.
- **Nothing starts by itself**: an approval, given on whatever day, still waits for *Do it now*. Routines set to act without asking are the only exception.

### Which copy stays

For two copies of the same file, the first of these that decides (`keep.rs`):

1. what the user chose under *Keep on* for these files, then for those two folders;
2. an erase already approved (new counts or free space never turn it around);
3. the vault the folder is assigned to;
4. the user's *Keep on* order of vaults;
5. the copy outside `Unprocessed`;
6. the fuller folder, so that folders stay together;
7. the fuller vault that still has 15% free, so that one is filled before the next; when none has, the one with more left;
8. the shortest path, then the oldest or the newest.

From 3 on it is the app's recommendation, the default of the *Keep on* menu.

**The same content under different names is no duplicate to clean up.** With the file its name would be lost, and the name may be the point (a form saved for the next one, a scan that was given its title). Names count as one when they differ only in capitals, or when one is the other plus the mark of a copy, " (1)" to " (9)" or " - Copy" (`keep::same_name`); "x (1)" and "x (2)" without an "x" are two names. Everything else is listed apart in Find, and only once both were read in full; one that merely looks alike is not listed. Such a file goes only when the owner ticks it: no plan, bulk step, routine, suggestion or *Free* on the computer takes it.

Two copies the owner keeps both of, by folder or by file, stay whichever of them the rule would keep, and neither goes for the sake of a third copy. A folder that is left alone stays out of all of this, of routines too, and a copy on its way that would have led to an erase there is called off.

Changing a choice withdraws open erases the other way round, so the two sides never erase each other's copy. What is known of two copies is always shown: **identical** (checksums match), **likely the same** (size, start and end match; read in full before an erase) or **different versions** (never proposed, never part of "approve all"). A file that turns up where a planned copy should go takes its own click too.

**Keep on a drive that has no copy yet** (`keep_on.rs`): the files are copied there first, to the same path, if they fit by the space on record less what is already planned to go there. What goes to a trash frees nothing until the trash is emptied, so it does not count. Until the new copy has arrived and was read back, no erase of the old ones exists. Then the approval of the copy covers them: on drives that are here and scanned they go at once, elsewhere they wait, approved. Each is still compared in full first. A place taken by another file is never touched; those files stay as they were. If the file got there some other way, the erases are asked about.

### How the drives are shared, and how a file is copied

- **A queue per physical disk** (`lanes.rs`). A spinning or unknown disk does one job at a time, flash three. Copies come before listing a drive, listing before checksums; a checksum pass steps aside between two files. A job asks for all its disks at once, and gives them back while it is paused.
- **From 64 MB on, a file is hashed while it is copied**, past Windows' cache (`stream.rs`), then read back from the destination, also past the cache; the original is read once. Smaller files, and those with extra streams or special attributes, go through Windows' own copy and are read for their checksum. When a checksum is on record, what was read must match it.
- **A drive that goes away** holds the copy at the file it was at. When the same volume is back (its serial number is compared, not the letter), it goes on; after 30 minutes it gives up, and approved changes stay approved. An error of the drive gets two more tries, and a file during which the drive goes away four times is given up.
- **The drives and files a run was decided for** (`Places`, `as_decided`, `landed` in `engine.rs`). Work waits in line or for an answer, so before each file, and again right before anything is replaced or erased, the volumes must be the same ones and the destination what it was. The original of a move goes only when its copy is there, whole and written out. A mirror job that lost a drive clears nothing up.
- **One kind of progress** (`meter.rs`): speed over 4 seconds, time left over a minute, what is read and written, and why nothing moves.

### Name, type and format of a registered drive

- **One name.** Renaming a whole drive also changes its label in Windows (cut to 32 characters on NTFS, 11 on exFAT and FAT32, without the characters Windows refuses); Windows may ask for an administrator. If it says no, the app's name stays and the drive's tools offer it again.
- **Types**: NTFS, exFAT and, up to 32 GB, FAT32. Windows cannot make ext4 and could not show it; the owner chose to leave it out (2026-12-25).
- **Keep my files** (`reformat.rs`): every file on the drive, also the app's trash there, is copied to `.vault-backup-held` on another connected vault and read back; the owner types the drive's name; the drive is formatted; the files are copied back, compared with their checksums and dates, and the copies go to the other drive's trash, purged by hand only.
- **Start empty**: only files that another connected and scanned vault holds with the same content may go; that copy is read in full for it, whatever the record says, and one found damaged does not count. The others are counted, and can be copied to a vault first (`From <name>`). Until then the format is refused.
- **Refused from the start**: anything unreadable, links, names that differ only in capitals or end in a dot or a space, a file too large, too old (before 1980) or encrypted for the new type, files that would not fit back, folders and drives that share the volume with another registered place, the Windows drive and the app's own.
- **Right before the format** nothing else may work on the drives concerned (`ops::alone`). Then the drive is walked again and compared with the list, every copy is looked at, and the administrator process does all of that once more by itself, from the catalog, for this volume serial number only. A drive without a file system is formatted only when that process noted that it had begun, and it is the same partition.
- **States** are in the catalog, written through to the disk: `saving`, `short` (files with nowhere to go yet), `ready` (waits for the name), `formatting`, `back`, `done`. After a crash in `formatting` the drive says what happened: the old serial number means nothing was done, a new volume on the same partition (or an empty one on the same disk) means the files go back. While they are away, scans, changes, layout checks and file commands leave the drive alone, so its record is not emptied.
- **Calling it off** before the format sends the copies to the trash; after it, or when the drive is gone, they become a visible folder on the drive they are on. If the drive with the copies is away, the job can still be ended, and that is done when it comes back; so it is with files that a lost catalog no longer knows of.
- **What is not kept**: Windows' Recycle Bin of the drive, dates and attributes of folders, and, when either drive is exFAT or FAT32, permissions and extra file streams.
- A drive that is not registered is formatted with its typed name alone, as before.

### A backup session (vault connected)

1. Full scan of the vault, record refreshed.
2. Planner recomputes; the vault's pending list is shown.
3. User approves (all or some).
4. Apply: copies from staging / device first, then replaces, then erases to trash. Each copy verified by checksum. Progress and a stop button.
5. Quick rescan, record saved, safe disconnect. The session is logged (date, vault, counts, bytes, failures) and becomes "the last backup" for the schedule.

## 8. Backend (Rust, Tauri 2)

| Module | Responsibility |
|---|---|
| `watch` | Detects drives appearing / disappearing, watches connected `to Backup` folders, runs the periodic catalog health check. |
| `locations` | Drive identity: markers, drive letter resolution, eject. |
| `layout` | Standard folders; sweep inside `to Backup`; untouchable system files. |
| `scan` | Walks a drive, records files, looks for likely duplicates by size and both ends, checksums on deep scans. Never prunes on a suspicious result. |
| `plan` | The planner above. Pure function of the catalog, fully unit-tested. |
| `keep`, `keep_on`, `library` | Which copy stays; the *Keep on* choice, with a copy to another drive first; duplicates and versions for Find. |
| `planned`, `approvals`, `ready`, `fresh` | Copies planned by hand; what an approval was given for; what can be done now and the notice; which drives were scanned since they were connected. |
| `apply` | Executes approved changes with temp-file copy, checksum verification and trash moves. |
| `engine`, `stream`, `lanes`, `meter` | The one copy engine for changes, manual jobs and the copier; copying a large file while hashing it; the queue per disk; speed and time left. |
| `drives`, `reformat`, `worker` | Label, check, convert and format; bringing a drive's files to safety and back around a format; the administrator process, which asks every guard again. |
| `claude`, `suggest` | The connection for Claude: a helper, a private pipe and a closed list of requests; what it suggests, checked when made and when agreed to. |
| `folders`, `news` | One tree over all drives with one state per file, by the planner's own record and rule; what changed between two connections; the steps offered for a folder, which approve the planner's changes for the files that were counted. |
| `computer` | The computer's own folders: which are looked at, where each file stands, what was picked, left or freed. |
| `schedule` (new) | Computes the next recommendation date, builds the recommendation, raises notifications. |
| `sessions` (new) | Backup session log. |
| `db` | SQLite catalog, schema migrations, integrity check and quarantine. |
| `commands` | The interface the front end calls. |

Why Rust + Tauri: file hashing and walking millions of files need native speed and low memory; Tauri gives a small installer (tens of MB) with a web front end.

## 9. Front end (React + TypeScript)

| Page | Purpose |
|---|---|
| **Home** | *Your files*: what changed since last time, then the tree of folders with state, where each is kept and one next step; a search box; the drives as chips below. The same menu on every folder on every page. |
| **Drives & vaults** | Every known drive with role, online status, free space, last scan, last session; change role; scan; check folders; name, check, type and format; safe disconnect. |
| **Back up** | What Claude suggests, what is ready or running, the folders that need something, where new files go. Folded below, *Every change*: one list for all drives, one row per folder with every drive it is on. *Keep on* picks the drive that keeps it (the recommended one by default, another vault with what it would leave free, or all of them); approve / reject / undo; apply with progress. |
| **Scheduled** (a tab of Back up) | What was decided and is not done yet, by what it waits for: take off a list, a folder or a file; start what can start; look again at what changed since. |
| **This computer** | Downloads, Desktop, Documents and the other chosen folders, with what of them is not on a vault; tick, then *Back up*, *Leave it here* or *Free*. |
| **Sessions** (new) | History of backup sessions and the Sunday recommendations. |
| **Catalog** | Search across all records, online or not: "where is this file?" |
| **Duplicates** | Files that are there twice, a card for each two folders: what stays (green), what goes to the trash (red). *Clean up* does it on the spot, *Swap* keeps the other one, *Keep both* is remembered and can be said for a whole folder; *Undo* right after it, and the trash can be emptied there. Small ones are drawn together. Filters, which copy stays, cleaning up everything shown and the folders left alone are behind *More options*; a clean up never covers a file the filters hide. Files with the same content and another name are in a list of their own at the end, nothing ticked. |
| **Settings** (new) | Schedule, start with Windows, trash retention, exclusions. |

**What runs** is shown the same way everywhere (`components/Work.tsx`): a strip under every page with speed, time left, the file at hand, pause and stop, and what waits and for which drive. It stays in view under the copier and is left out only on *Running now*, which shows the same cards.

**The copier** (`pages/Files.tsx`) shows two trees: folders open in place with their number of files and size (from the last scan), the drive's kind and what it would have free after the copy, and what is arriving. *Copy* and *Move* stand in the middle and point away from the side with the selection; the rest is on the right-click menu.

Prompts (modal, one at a time): new drive role, scan now, what the connected drives allow, record updated / eject failed, catalog reset.

## 10. Data model (SQLite)

- `locations`: id, name, role, root path, online, free space, last seen, created. Plus `role_history` (new): location, old role, new role, date.
- `files`: location, relative path, size, modified time, checksum (optional), fingerprint of both ends (optional), first seen, last seen.
- `scans`: location, started, finished, files, bytes, deep, status, error.
- `actions` (pending changes): kind, target location, target path, source location, source path, reason, status, decided at, result, error, what is known of the two files, and the size, date and checksum of both when it was approved.
- `keep_pairs`: two folders and the one that keeps its copies.
- `keep_both`: two folders whose copies both stay, or one folder that is left alone altogether.
- `keep_files`: the same file by file; `fetch` is 1 while the copy that stays has yet to be made, 2 when both stay.
- `news`: what the last scan found new, changed, moved or gone, until it is seen or the next connection.
- `trashed_sums`: the checksum of what went to a trash, to tell what emptying it would lose.
- `suggestions`, `suggestion_files`: what Claude suggests, with both files of each pair as they were; and the answer.
- `computer_folders`, `computer_left`, `cloud_only`: the folders of this computer that are looked at and whether Claude may see them; what stays here; which files are only in the cloud.
- `reformats`, `reformat_files`: a format that is not over: the drive, its old and new serial number, where its files wait and how far it is; one row per file with size, date, checksum and place. The rows of files go when it is over.
- `sessions` (new): vault, started, finished, copied, replaced, erased, bytes, failures.
- `schedule` (new): rule (1st and 3rd Sunday), last recommendation, last dismissed.
- `folder_vaults` (new): standard folder → assigned vault (the remembered default per folder).

## 11. Risks and how they are handled

| Risk | Handling |
|---|---|
| USB drive stops answering mid-scan (seen as Windows error 121) | One full read at a time, and one job per hard disk; the record is never pruned on a suspicious result; the scan is marked failed or incomplete with the reason. |
| Pulling a drive during a copy | Copies go to a temporary file and are renamed only after verification; a half copy is deleted on the next connection. The copy waits for the same volume to come back instead of failing file after file. |
| Wrong "newest" decision because two devices' clocks differ, or FAT's 2-second timestamps | 2-second tolerance; when size and checksum are equal nothing is proposed; the user sees both dates before approving. An older file on another vault is never proposed for erasing. |
| Same file name, different content | Checksums decide, not names. |
| A vault dies (no RAID, one copy per file) | Accepted for everything except `Documents`, which has its second copy in OneDrive. Staging keeps its copy until the vault copy is verified; devices keep their files. |
| A format goes wrong half-way (power, cable, refused prompt, a drive that dies) | Every file is on the other drive, checked, before the format, and stays there until it is back and checked. The job goes on where it was, on every page; the files can also be left where they are. |
| Accidental erase approval | Erase is a move to the vault's trash; trash is listed and restorable; purge is a separate explicit action. |
| Catalog damaged or lost | Integrity check at startup; damaged file moved aside; drives re-adopted from markers; everything rescannable. |
| Drive letters change | Markers identify drives, not letters: a drive is looked for on every letter, also when its old one is gone. If the marker or the whole `to Backup` folder was erased, the volume's serial number tells which drive it is; two volumes with the same number are asked about. A drive that seems new gets a second look before the question what it is; a run also holds on to the volume serial numbers it started with, so a drive that takes a letter meanwhile is never written to. |
| Long paths, reserved names, case differences | Long-path aware APIs; case-insensitive comparison on Windows; names that cannot exist on the destination are reported, not silently renamed. |
| Two files in one folder whose names differ only in capitals | Paths compare without case, so one record cannot stand for both. A scan lists them apart; nothing is copied, replaced or erased under either name until one is renamed (`twins.rs`). |
| A slow, sleeping or busy drive freezes the window | No command runs on the window's own thread (a test holds this); the question which disk is behind which letter, seconds long, is answered from the last answer and renewed in the background; long lists draw only the rows in view; a part that cannot be drawn says so instead of blanking the window. |
| App not running on Sunday | Starts with Windows, lives in the tray; a missed Sunday is shown at next start. |
| Unsigned installer | Windows SmartScreen will warn on first run. Code signing is a later decision (costs money). |

## 12. Delivery

- `cargo tauri build` produces an NSIS `.exe` installer and an MSI. The installer carries the WebView2 bootstrapper.
- Versioned releases on GitHub (tag → installer attached). Automatic update checks can be added later with Tauri's updater.
- Installed data lives in `%APPDATA%\com.zaidseni.vaultbackup` (catalog, settings, logs).

## 13. Milestones

| # | Milestone | Contents |
|---|---|---|
| 0 | **Sign-off** | This document agreed, decisions recorded (done 2026-12-20). |
| 1 | **Roles and layout** (done 2026-12-20) | Staging and cloud roles; persistent ignore; role change with history; retire a vault; sweep confirmed inside `to Backup` only. Planner already treats the staging drive and retired vaults as sources. |
| 2 | **Staging flow** (done 2026-12-20) | Device → staging copies; staging → vault batches with the per-folder vault assignment; direct copy only as the marked exception; `Documents` ↔ OneDrive; staged copies released to the staging trash once the vault copy is in place; session log on the Overview page. |
| 3 | **Schedule** (done 2026-12-20) | Backup days on chosen Sundays (1st and 3rd by default) with a reminder that pairs each vault with the drives holding its waiting files; tray icon, close to tray, start with Windows; Windows notifications; Settings and Sessions pages. |
| 4 | **Hardening** (done 2026-12-20) | Trash browser and purge; interrupted-copy cleanup (`.vbtmp` temp files); retention setting. |
| v3 | **Control** (done 2026-12-20) | Fast native copy engine with verify, pause and stop; overwrite with conflict dialog everywhere; Files page (two-pane copy/move); Activity page; run as administrator only when needed; drive tools (label, check, convert, format); copy, trash and scan settings. See `docs/DESIGN-v3-draft.md`. |
| 5 | **Installer** (done 2026-12-20) | Unsigned NSIS `.exe` (per-user install), *Release* workflow attaching it to a draft GitHub release on a `v*` tag, README for installation. Code signing stays a later decision. |

## 14. Decisions (2026-12-20)

| # | Question | Decision |
|---|---|---|
| 1 | Which Sundays | **1st and 3rd Sunday** of each month. |
| 2 | Which vault receives a new file | **New files go to the staging drive first.** The user assigns the vault (per standard folder, remembered as the default) when a batch is ready. The aim is to connect vaults to devices as rarely as possible. |
| 3 | Is staging mandatory | **Preferred, direct allowed.** Staging when connected; a direct device → vault copy may be proposed when staging is away, clearly marked. |
| 4 | Second copy | **`Documents` get their second copy in OneDrive** (cloud role). Everything else is single-copy on one vault. |
| 5 | Vault root tidiness | Default kept: non-standard items at a vault root are **left alone and reported**, not moved. |
| 6 | Trash retention on vaults | **Kept until purged by hand** by default; an optional "delete trash after N days" setting purges on attach (v3). |

## 15. What exists today and what changes

Built and on GitHub (branch `main`): drive detection with the role prompt (device / vault / ignore), standard folders, sweep inside `to Backup`, scans with records, the planner for device → vault and vault duplicates, the Pending changes page, apply with verification and trash, safe disconnect, catalog integrity protection, 16 backend tests.

Changes this document introduces: the staging and cloud roles and the device → staging → vault flow with per-folder vault assignment, `Documents` mirrored to OneDrive, role changes with history, the 1st-and-3rd-Sunday recommendation with tray and start-up, the session log, Settings, the trash browser, and the installer.
