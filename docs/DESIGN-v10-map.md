# Design v10: three pages, a map, and a tidy-up that remembers names

Asked for on 27 and 28 December 2026. The clickable mock-up is
`docs/mockup-v10.html` (invented data).

## 1. What was wrong

The same files were drawn in about five ways (Home, Back up, Browse, This
computer, Duplicates); seven sections, three of them with tabs; Home had 46
controls and no graph; the logical next step was behind another page.

## 2. The pages

| Page | What it answers |
|---|---|
| **Home** | How much is safe, what is the one next step, what else waits, what came in each week |
| **Files** | Everything about a file or folder: one list for all of them. A place (drive, this computer) is the same page, narrowed |
| **Plan** | From, what, to: a map that is changed by dragging |
| **Tidy** | Sorting into folders and names. Off until the owner switches it on; opened from Files |

Drives are in the sidebar, each with its panel. History and Settings sit at the
bottom. Titles are nouns of one or two words. Details are on hover.

After a step is done, the same card offers what logically comes next.

## 3. The map

A card is a routine (design v6): the order is the priority, the first match
wins, nothing about the engine changes. What is left out is always read first,
so those cards stand on top without a number; mere preferences come last. A
second copy shared by several cards, and the built-in one, is never rewritten
by editing one of them. Its panel holds the types, the
subfolders (below), where it goes, the second copy in the cloud, when, and "ask
me first". Wires show what the planner has waiting now, by weight. Files no
card matches go where the app chooses, as before: that is the last card.

The cards are carried out in their order too: what is higher is copied first.

Routines the map cannot show (erase, free space, a clock) are listed under it
and open in the full editor.

## 4. Kinds and subfolders

One classifier (`tidy::sort_of`), used by the map ("screenshots go to Vault
Two") and by Tidy. It reads the path, the name, the type, the size and the
date on record: no file is opened, no internet is needed, and it works for
drives that are away.

| Folder | Subfolders | Name |
|---|---|---|
| Pictures | Photos/year, Screenshots/year, Received/year, Wallpapers, Graphics | `2026-05-14 18.32.05` |
| Movies | Films, Series, Anime | `Title (Year)`, `Title S01E02` in `Title/Season 01` |
| Videos | Clips/year, Received/year, Screen recordings/year | as photos |
| Music | Songs, Albums, Audiobooks, Podcasts, Voice notes | `Artist - Title` |
| Documents | Finance, Contracts, Personal, Health, Studies, Work, Manuals, Books | `2026-05-14 Title` |
| Software | Installers, Phone apps, Disc images | unchanged |
| Others | Archives, 3D models | unchanged |

Where this comes from: films and series as media servers read them ("Season
01", not "S01"); documents with the date first, year-month-day, as university
libraries advise, so that names sort by time; music as artist, album, title.
For photos there is no standard; by year, with the time in the name.

**Rules that keep it harmless**

- Only loose files are proposed: directly in a standard folder, in Unprocessed,
  or in a folder nobody named (DCIM, Camera, New folder, Downloads, ...). A
  folder the owner made and named stays as it is, with everything in it.
- A name changes only when the new one follows from the old one. A date is
  never guessed: no date in the name, no date in the new name.
- What belongs together (subtitles, a photo and its film or raw file, sidecars)
  goes together under one name. A set the rules do not understand stays whole
  where it is: an archive in parts, a program with its data, an album with its
  cue sheet. Two episodes in one file, or a film in parts, keep their name.
- Never a name that is taken, nor one that looks like the mark of a copy
  (" (1)"); a clash gets "-2".
- Nothing is moved until the owner agrees. Then it is an approved move within
  one drive: a rename on the disk, which waits for a drive that is away, is in
  the change log and can be undone.
- A file that lies at the same path on several drives gets the same new path on
  each of them.

## 5. The record of names

Files are matched by path all over the app, so a rename would make the
device's copy look like a new file, and the old copy on another vault look like
a file with another name. The table `names` therefore keeps, for each file, the
paths it had (whoever renamed it: Tidy, Claude's suggestion, the file list, or
somebody in Explorer, which a scan recognises).

1. **Safe already.** A file on a device or in the cloud folder counts as backed
   up when a vault has a file that was called that before, and their contents
   are known to be the same, or the app did the renaming itself and size and
   date fit. A rename that a scan only worked out is a guess: the scan reads
   such a file once (up to 2 GB in all, the rest at the next deep scan) and
   compares it with what was read under the old name. An old name never makes the app *replace* anything: if the file
   changed, it is backed up as a file of its own.
2. **Duplicates.** Two files with the same content count as one name when the
   one that *stays* had the name of the one that goes. So the file with the new
   name stays; the other way round it needs a tick, as every file with another
   name does (v1.0.18). Both are still read in full before the erase.
3. A name goes with the file when it is copied to another drive, and is
   forgotten when another file takes its place.

## 6. Who suggests

Every suggestion says who made it:

- **App**: fixed rules in the program. No internet, the same answer each time.
- **Claude**: made in a conversation with Claude, which needs internet. It can
  put before the owner: files to erase, copy or move, new names and folders
  (`suggest_names`), and cards for the map (`suggest_card`). The app never
  waits for it, and nothing it suggests happens without a yes.

The app itself sends nothing anywhere.
