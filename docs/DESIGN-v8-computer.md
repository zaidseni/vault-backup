# Design v8: This computer

Status: agreed and built 2026-12-27.

## 1. Why

A device is backed up only through its `to Backup` folder. That is right for a
USB stick and wrong for the computer the app runs on: its files already have
their places (Downloads, Desktop, Documents, Pictures, Music, Videos,
OneDrive), and nobody wants to move them first. The owner wants to look
through those folders now and then and pick what goes to a vault.

## 2. What it does

- A page **This computer** shows the standard folders, as they are on the disk.
- Nothing in them is sorted, moved, copied or planned by the app on its own.
- The owner ticks folders or files, then **Back up** or **Leave it here**.
- What was decided is remembered: the page shows what is still open.
- What is picked becomes an ordinary approved copy, so it can be picked while
  the vault is away and goes through the usual checks, trash and undo.
- A file that is on a vault can be taken off the computer (**Free space**).
  That is an ordinary erase: the two are compared by their whole content, and
  the file goes to the trash.

## 3. A role of its own

`computer` is a new role. Every query that plans, looks for duplicates, runs a
routine or counts copies names the roles it is about, so a new role is outside
all of them. That is what keeps rule "nothing by itself" true, and it is
covered by a test.

| | device | computer |
|---|---|---|
| Looks at | `to Backup` | the chosen folders |
| Standard folders, sorting | yes | never |
| Marker file | yes | no: nothing is written into the user folder |
| Planned by itself | yes | never |
| A copy the app may rely on for an erase | no | no |

One location stands for the user folder; a folder elsewhere (another disk, or
a known folder that was moved there) is a location of its own. Which folders
are looked at is in `computer_folders`.

## 4. Looking

- Names, sizes and dates only. **No content is ever read by looking**, whatever
  kind of scan is asked for: reading a cloud-only file downloads it.
- Cloud-only files (OneDrive's "available when online") are recognised by
  their attributes and marked in the record.
- Folders of a registered vault, staging drive or device inside the user
  folder are skipped: they have a record already.
- A folder that is missing or unreadable makes the look incomplete, and then
  nothing is taken out of the record.
- No "Was that you?" here: people empty their Downloads, and no erase
  elsewhere relies on this record.

## 5. Where a file stands

| State | When |
|---|---|
| On a vault | a vault has a file with the same name, size and date, or the same checksum |
| Planned | a copy to a vault or the staging drive is approved or waits for an answer |
| Left here | the owner said so, for the file or a folder above it |
| Maybe | a vault has a file with the same name and size but another date, or (from 1 MB on) the same size and date but another name |
| New | none of these |

"On a vault" is what the record says, not proof. Only Free space needs proof,
and it gets it from the content of both files.

## 6. Back up

The owner chooses the vault and one of the seven folders. A folder keeps its
shape: `Downloads/Trip/a.jpg` picked as `Trip` goes to `<folder>/Trip/a.jpg`.
A picked folder that has the name of the chosen one is not repeated
(`Pictures` into `Pictures`). Only files that are new or "maybe" go along.
A different file already at the destination is never replaced without a click
of its own, as with any planned copy.

Cloud-only files are downloaded by Windows while they are copied. One is not
started when the system disk would be left with too little room, and after the
copy it is handed back to OneDrive as cloud-only, the way it was.

## 7. Free space

Offered only for files that are on a vault. The plan is an erase on the
computer with the vault's copy as the one that stays. Their checksums over the
whole content must match before anything goes. The vault's copy is read from
its disk for it, whatever is on record: a disk can lose bytes without a new
date. Two names of one file (a
link, a vault inside a chosen folder) are no two copies, and nothing goes. The file goes to the trash of the computer's own
location, so the room comes back when that trash is emptied. A file inside
OneDrive also disappears from the cloud: the page says so before the click.
Cloud-only files are never offered: they take no room.

## 8. Claude

Folders of the computer are hidden from Claude until the owner allows each one.
