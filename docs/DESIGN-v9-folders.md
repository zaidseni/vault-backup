# v9: folders first

The app started from drives: which one is connected, what waits for it. The
owner thinks in folders: is this one safe, where is it, what changed in it. So
the pages start from the folder, and a drive is only the answer to "where".

## 1. What a folder says

One state per file, worst first; a folder adds them up.

| State | Meaning | Next step |
|---|---|---|
| gone | A scan missed it and no other copy is on record | Look, or "That was me" |
| damaged | A vault's copy no longer matches its checksum | Look |
| new | On a device or the staging drive, on no vault | Back up |
| changed | A vault has an older version | Back up |
| older | The vault's version is newer than the device's | Look (never in bulk) |
| going | Approved; under way or waiting for a drive | none |
| here | Stays where it is because the owner said so | none |
| safe | On a vault | none |

"There twice" is counted beside it, by the rule and the list of the Duplicates
page. The states come from the same record and the same rule as the planner's
(`folders::load`), and "Back up" approves the planner's own changes for exactly
the files that were counted: no second way of copying.

## 2. What changed since last time

A scan always knew what is new, different and missing, and forgot it. It now
keeps it (`news`), per file:

- Not for the first complete scan of a drive: everything is new then.
- Not for this computer, and not for what the app copied, moved or erased
  itself (that is in the record before the scan looks).
- A file that is gone under one path and new under another is *moved*: same
  name, size and date, or same folder, size and date; only when exactly one
  file fits on either side.
- "Last time" is the previous connection. When a drive comes back, the list
  starts anew, except for files that are gone with no other copy: those stay
  until the owner says it was them.
- What the owner agreed to on the "is not on the drive any more" question is
  not told again.

Shown per folder, whatever drive it is on. The steps offered:

- new, changed: **Back up**, only those files.
- moved on a device, while a vault still has them in the old folder: **Move
  there too**, a rename on the vault instead of a second copy.
- gone from a device, still elsewhere: **Put back**.
- gone with no other copy: **That was me** takes it off the list. No file is
  touched.

## 3. The pages

- **Home** is the folder tree with these states and one button per folder;
  above it what changed; below it the drives as small labels.
- **Connecting** a device scans it without asking and shows what changed on
  Home. The question about approved work stays: that is about files.
- **Back up** starts with the folders that need a decision; the drives needed
  are one line. The five steps are gone.
- **Drives** stays for health, ejecting, formatting and roles.
- The same menu on every folder: back up, clean up, keep only here, find,
  history.

"Keep only here" is a Skip routine for that folder, so it is listed and can be
changed under Routines too.
