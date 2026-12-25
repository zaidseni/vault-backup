# Vault Backup v5: design draft (2026-12-22)

Status: decision 1 taken 2026-12-22 (three jobs at the top level: Home,
Back up, Find, then Drives, History, Settings). Decisions 2 to 4 taken the same
day: the app lights the step rail, Files becomes a "Copy to…" tool inside
Find and Drives, Home has five headline states. **M10 built 2026-12-22**: sidebar of six
(Home, Back up with Changes / Rules tabs (backup days stay in Settings until M11), Find with Library /
Copy files tabs, Drives, History, Settings); Home with the five-word
headline, the next step as its one button, the smaller notes under it,
protection bars with the percentage first, drives as chips; History =
running now + sessions (Activity and Sessions pages removed); old page
names replaced in every text and in the tray. **M11 built 2026-12-23**: the
Back up page is the five-step rail (Connect → Scan → Decide → Copy → Eject)
lit from the app's own state, each step also a section below it, the
current one open; Decide is one sentence per drive ("312 files to copy
(4.1 GB), 2 to replace, 7 to erase") with Approve all / Reject all / Review,
backed by new per-kind counts in the plan summary; Rules tab carries the
backup days (gone from Settings); Rebuild plan sits in Drive tools; the
tray item reads "Back up". **M12 built 2026-12-23**: Find opens on a
search box across every drive with drive chips (solid connected, dashed
not) to narrow, results with folder, size, date, where and protection,
checkboxes and a "Copy to…" that opens the two-pane copier as a sheet,
prefilled; Browse, Space and Duplicates are the other tabs; the copier is
also "Copy files…" on Find and in each connected drive's panel, and the
Copy files tab is gone. **M13 built 2026-12-23**: each drive's panel is
three bands: State (light and reasons, disk-check callout, connected or
last seen, space, last scan, SMART facts; Scan now and Safe disconnect
only), Record (identity facts, trash with restore and empty, history on
the drive), Tools folded (health re-check, SMART, deep scan, folders,
copier, disk tools with rebuild plan, nickname and role, remove).
Settings is four groups: Backing up, Drives, App, Data (plus Reset).
Changes read copy / replace / erase / release everywhere; the tray gained
"What's running". M14 built 2026-12-23: every SMART read joins a
`smart_readings` table and the State band draws the five Backblaze
counters plus temperature as sparklines (amber when one rose); a third scan
mode, Verify, reads every unchanged file back and compares it with its
stored checksum, keeps the differing ones in a `mismatches` table (the
stored checksum stays: it is the content to restore to), reports "N read
back, M mismatches" in the scan toast, the drive history and a red reason,
and lists them in a callout with "restore from another copy"; Settings →
Drives has "Verify each vault every 3/6/12 months or never" (default 6),
an overdue vault shows amber with Verify now and gets the verify instead
of its deep scan when connected; Tools has Verify now, Extended self-test
and Short self-test (smartctl -t through the elevated worker; the message
quotes the drive's expected duration; the result shows on the next Read
SMART); shelf time is now 60 days for SSD/NVMe and 180 for HDD (health
reason and Home note, "plug it in and let it verify"), the disk's media
type is remembered on the location for that, an SSD vault under 20% free
is amber, and the scanner's hashing pool is sized by media (2 threads HDD,
6 SSD/NVMe, 4 unknown). M15 built 2026-12-23: an append-only `changes`
table written by the apply engine (one row per copy, replace, erase or
release, with the session, the source, the reason and the trash stamp that
holds what it displaced); History gained a third tab, Change log, with
filters by drive, kind, session and "still undoable", and an undo state
per row worked out on disk (Undo / Connect X to undo / Gone / Undone);
Undo of a copy moves the new file to the trash, of a replace swaps the
old file back, of an erase or release restores from the trash, and each
undo is logged as a change of its own, undoable in turn; Sessions gained
"Changes" and "Undo…", which shows the dry sentence ("Undo will put back 2
files and remove 312 copied files; 7 cannot be undone (trash emptied)")
before doing it newest first; the Settings line reads "Changes can be
undone for N days"; Empty trash says how many changes it makes final;
verification mismatches appear in the log as "Changed on the drive" with
"restore from another copy". Not logged yet: renames and moves made with
the Copy to… tool, and changes made by mirror rules. None of M10 to M15
has been viewed live yet.

## 0. What prompted it

After a few days on the installed 1.0.0: "the front end design and menu is
very generic and basic. The style and options are not laid down to help the
user do what they want with this app, which is to take care of their backup,
ensure their files are safe, and potentially use it to check what files they
have across their devices. Home screen, options and submenus should be laid
out in sequence; that is why it is called design, not just to make it
pretty."

That names three jobs, in order of how often they come up:

1. **Keep the backup going.** Plug in, let the app work, decide what it
   asks, unplug. Weekly or so.
2. **Know the files are safe.** A glance that answers "is everything on a
   vault, and are the vaults healthy?" Any time the app is open.
3. **Find a file across drives.** "Which drive has my 2019 photos, and is it
   plugged in?" Occasionally, and then it matters a lot.

Everything else in the app (drive tools, trash, sessions, rules, settings)
serves one of those three or is maintenance.

## 1. What the good ones do, and why

Research notes; sources at the end of each point.

- **Time Machine: one question, one answer, invisible otherwise.** Apple's
  stated aim was a backup that needs little or no configuration and runs
  automatically and invisibly; the 2006 talk framed existing tools as
  intimidating because they have a lot of options. The menu shows the last
  backup time and one action. Everything else is the restore browser,
  which is time-based navigation rather than "find the backup set, load its
  catalog, search". Lesson for us: the home screen answers one question
  ("is my data safe?") and offers one action; depth lives behind that.
  ([Computerworld on Leopard's Time Machine](https://www.computerworld.com/article/1567126/inside-leopard-s-time-machine-backups-for-the-rest-of-us.html),
  [WWDC 2006 session 135](https://nonstrict.eu/wwdcindex/wwdc2006/135/),
  [Eclectic Light: a brief history](https://eclecticlight.co/2024/09/07/a-brief-history-of-time-machine/))
- **Backblaze: three buttons.** Reviewers describe the desktop client as a
  single pane with Backup Now, Restore and Settings; the company's own
  rationale is that it is a fine line between adding features and an
  overwhelming interface, and that platform-standard interfaces minimise
  surprises. It gets away with three buttons because it backs up
  everything and decides nothing with the user. We *do* ask the user to
  decide (which vault, what to erase), so we cannot be that sparse, but we
  can be that clear about what the primary action is.
  ([Backblaze: why consumer design is good for business](https://www.backblaze.com/blog/why-consumer-design-is-good-for-business/),
  [Backblaze: native code](https://www.backblaze.com/blog/why-we-use-native-code-in-backblaze-computer-backup/),
  [Comparitech review](https://dev.comparitech.com/online-backup/reviews/backblaze-review/))
- **Carbon Copy Cloner: a task reads left to right.** Source on the left,
  destination on the right, schedule after; Simple Mode strips the window
  to Source, Destination, Clone. The layout *is* the sentence "copy this to
  that, when". Lesson: a backup task has a natural order (connect, scan,
  decide, copy, eject) and the screen should be laid out in that order,
  not as a table of everything the engine can do.
  ([Bombich: Simple Mode](https://bombich.com/kb/ccc5/simple-mode),
  [Bombich: set up a scheduled backup](https://bombich.com/kb/ccc6/how-set-up-scheduled-backup),
  [TechRadar guide](https://www.techradar.com/news/computing/apple/back-up-your-mac-the-complete-guide-1016016/2))
- **Synology Active Backup: a status vocabulary.** Every device shows one
  of a handful of states (Completed, Backing up, No backups, Partial
  success) with last and next backup time under it, and one dashboard
  collects them. Lesson: a small, fixed set of state words used the same
  way everywhere, with a time next to each.
  ([Synology ABB agent help](https://kb.synology.com/da-dk/DSM/help/BackupRestoreManager/BRManager_desc?version=7),
  [Synology ABB overview](https://www.synology.com/dsm/feature/active-backup-business))
- **Offline drive catalogs (NeoFinder, WinCatalog, Offline Drive Catalog,
  Drive Atlas): search first, name the drive in every row.** All of them
  are built around a drive that is *not* plugged in: one search box across
  every catalog, each hit labelled with its drive and folder so you plug in
  the right one. Lesson for job 3: the Library should open on a search box,
  and every result says which drive and whether it is connected now.
  ([Offline Drive Catalog](https://flaviocopes.com/apps/offline-drive-catalog/),
  [NeoFinder on MacUpdate](https://www.macupdate.com/app/mac/960/neofinder),
  [Drive Atlas](https://alternativeto.net/software/drive-atlas/about/),
  [WinCatalog / DiskCat coverage](https://www.ghacks.net/2015/11/13/catalog-drives-or-optical-media-with-diskcat-for-windows/))
- **Design method: group by task, stage the first run, never hide what is
  critical.** Microsoft's desktop guidance says group features by the task
  rather than by how they are implemented and do not expose advanced
  settings before core actions. NN/g's progressive disclosure puts the few
  important options first and the rest behind a step. The Dynatrace
  pattern adds the guard rail: critical information (health, errors) is
  never behind disclosure. Staged disclosure (a wizard) fits a first run
  only, where every user takes the same steps once.
  ([Microsoft: how to design a desktop UX](https://learn.microsoft.com/en-ie/Windows/Win32/uxguide/how-to-design-desktop-ux),
  [NN/g: progressive disclosure](https://www.nngroup.com/articles/progressive-disclosure/),
  [NN/g: task analysis](https://www.nngroup.com/articles/task-analysis/),
  [Dynatrace: guided interaction](https://developer.dynatrace.com/ui-design/guided-interaction/components-pattern/),
  [JTBD and top tasks for IA](https://jobstobedone.substack.com/p/how-to-use-jtbd-and-top-tasks-to))

## 2. Where v4 falls short of that

The nine sidebar entries today: Overview, Drives & vaults, Pending changes,
Library, Backup rules, Files, Activity, Sessions, Settings.

- **It is a list of the engine's parts, not the user's jobs.** Nouns
  (Drives, Library, Files) sit next to states (Pending, Activity) and logs
  (Sessions). Nothing says which to open after plugging a drive in. The
  backup loop is spread over four entries: Drives (scan), Pending (decide
  and apply), Activity (watch), Drives again (safe disconnect).
- **The home screen asks the right question and then crowds the answer.**
  "Is my data safe?" is right. But Protection, Next, Drives and Attention
  are four sections of equal weight, and Next and Attention overlap (both
  list things to do). There is no single headline state and no single
  primary action.
- **Drives & vaults is the whole garage.** The drive panel shows 15 or so
  buttons at once (quick scan, deep scan, safe disconnect, check folders,
  trash, history, drive tools, remove, re-check, read SMART, retry as SATA
  bridge, empty trash, restore...). Health, maintenance and backup actions
  are mixed. A user looking for "scan this drive" reads the SMART controls
  first.
- **Pending changes speaks engine.** "Rebuild plan", "vault assignment",
  "conflicts left for you" are planner terms. The user's version is
  "what will happen on this drive if I say yes".
- **Files, Library and Sessions compete for job 3.** Files (two-pane copy)
  and Library (merged tree) both browse; Sessions and Activity both show
  history. Four entries for two jobs.
- **Settings is ordered by implementation.** Appearance, Background, Backup
  days, Copying, Trash and scans, Catalog and data, Reset.
- **Status words vary.** Green/amber/red lights on drives, "pending /
  approved / waiting" on changes, "done / incomplete / failed" on scans,
  protection bars in three colours. Each is fine alone; together there is
  no vocabulary.

## 3. Principle: lay the app out in the order of the job

Three top-level destinations, one per job, in the order the user does them,
then the supporting pages. Each page opens on its own one question and one
primary action; depth is a step away.

```
  Home        Is my data safe?           one headline state, one next step
  Back up     Connect → Scan → Decide → Copy → Eject   the loop, as a sequence
  Find        Which drive has it?        search box first, drive on every row
  ──────────
  Drives      the garage: identity, health, space, tools
  History     what happened (Activity + Sessions merged)
  Settings    grouped by job
```

Files (the two-pane copier) becomes a tool inside Find ("Copy to…") and
inside Drives, not a destination. Backup rules move under Back up (they
are the "what" of the loop) with the folder-to-vault assignment.

## 4. Home

One screen, read top to bottom in ten seconds.

1. **Headline state**, big, one of five words with a time: *Safe*
   (everything on a vault, vaults healthy) · *Backing up* (copies running,
   with the bar) · *Decide* (changes wait for you on a connected drive) ·
   *Connect* (next backup day is due; which drives) · *Attention* (a health
   or disk-check flag). One sentence under it says why, one button does the
   next step. This replaces Next and Attention; the Attention list moves
   under the headline when there is more than one item.
2. **Protection bars** per standard folder, as today, but with the
   percentage first and the bar second, and the legend as the three words
   used everywhere (*on a vault and in the cloud · on a vault · only on a
   device*).
3. **Drives strip**: one chip per registered drive: name, light, plugged
   in or seen N days ago, free space. Click opens Drives at that drive. No
   table.

Nothing else. The recommendation panel's content (which drives to connect
on the next backup day) *is* the headline when the state is Connect.

## 5. Back up: the loop as a sequence

A step rail across the top, the current step lit. The app knows the step
from its own state; the user never picks it.

```
  ① Connect      ② Scan        ③ Decide       ④ Copy        ⑤ Eject
  which drives   progress bar  approve/reject apply, watch  safe disconnect
```

- **Connect**: the drives of this backup day, which are plugged in, which
  are not; the rest of the page is dimmed until at least one vault is in.
- **Scan**: one row per connected drive with the scan bar from v4; quick
  scan starts on its own on connect (as today) and a deep scan is one
  button here, not in Drives.
- **Decide**: today's Pending, rewritten per drive: "On VERBATIM HD: 312
  files to copy (4.1 GB), 2 to replace, 7 to erase" with Approve all /
  Review; the review list is the current one. Vault assignment and
  proposed rules appear here as the first card when a folder has no vault.
  "Rebuild plan" moves to Drive tools.
- **Copy**: the Activity view for copies only, with the keep-awake note and
  pause/stop.
- **Eject**: one Safe disconnect per connected vault, lit when nothing runs
  on it; the step says "done for today" when every drive is ejected.

Backup rules and backup days are a second tab on this page ("Rules"), since
they define what the loop does.

## 6. Find

Opens on a search box across every drive, connected or not. Results: name,
folder, size, modified, **drive chip** (solid when plugged in, dashed when
not), protection state. Browse (the v4 Library tree) is the second tab;
Duplicates and Space become tabs three and four. "Copy to…" on a selection
opens the two-pane copier as a sheet, prefilled.

## 7. Drives

One row per drive, as today; the panel reorganised in three bands, in this
order:

1. **State**: light with reason, plugged in / last seen, space bar, last
   scan. Primary actions only: *Scan now*, *Safe disconnect*.
2. **Record**: files and bytes on record, trash (with restore and empty),
   history of scans and sessions on this drive.
3. **Tools** (collapsed): re-check health, read SMART, SATA retry, check
   folders, scan and repair (chkdsk), rebuild plan, rename, change kind,
   remove.

Health is never collapsed; the disk-check flag from the 2026-12-22 batch
lands in band 1 with its button.

## 7a. Drive care: what helps, what is a gimmick

Asked 2026-12-22: "find essential tools for hard drive health, not gimmicks
such as disk defragmentation; this can help extend the life of my drives."
The honest answer is that little *extends* a drive's life; most of what
works is **finding out early** that it is failing and **refreshing** data
that would otherwise rot. Research notes, sources at each point.

**Worth building into Drives (band 1 and 3):**

1. **Watch the five SMART attributes that predict failure, as trends.**
   Backblaze, on a fleet of hundreds of thousands of drives, uses exactly
   five: 5 (reallocated sectors), 187 (reported uncorrectable), 188
   (command timeout), 197 (pending sectors), 198 (offline uncorrectable).
   Any of them above zero appears on 77 % of failed drives and 4 % of
   working ones; 187 above zero is their replace-now signal. The app
   already reads SMART; v5 stores each read and shows the five as a
   sparkline per drive, with "went from 0 to 3 since November" as the
   amber reason. A rising count is the signal; a single stable value is
   not. ([Backblaze: what SMART stats indicate](https://www.backblaze.com/blog/what-smart-stats-indicate-hard-drive-failures/),
   [Backblaze: SMART stats and failure rates](https://www.backblaze.com/docs/cloud-storage-hard-drive-smart-stats-and-failure-rates),
   [Computerworld: the 5 stats that predict failure](https://www.computerworld.com/article/2846009/the-5-smart-stats-that-actually-predict-hard-drive-failure.html))
2. **A full read of every file, on a schedule: the deep scan *is* the
   surface test that matters.** SMART self-tests check the drive; they do
   not check that the files still match. Reading every byte and comparing
   against the stored BLAKE3 is what catches silent corruption (bit rot)
   and also exercises every sector, so pending sectors get remapped while
   the data is still readable. v5 adds a per-vault "verify every N months"
   (default 6) that runs a deep scan *with* re-hashing of unchanged files,
   and reports "412,118 files verified, 0 mismatches" as a line in band 1.
   Mismatches go to the change log with "restore from the other copy".
   ([Arch wiki: S.M.A.R.T.](https://wiki.archlinux.org/title/S.M.A.R.T),
   [TrueNAS: running SMART tests](https://www.truenas.com/docs/core/coretutorials/tasks/runningsmarttests/))
3. **SMART extended self-test, offered, not automatic.** It is the drive's
   own full-surface read, hours long, and what it does depends on the
   firmware (one report: 7 minutes on a drive that should take hours).
   Useful before trusting a drive with a new vault role, and after any
   amber. A button in band 3 that starts it through smartctl and shows the
   duration the drive reports; needs admin like every SMART read.
   ([smartmontools ticket 1207](https://www.smartmontools.org/ticket/1207))
4. **Temperature.** Drives live longer cool; ~55 °C is the usual ceiling.
   SMART 194 is already read; show it, and turn amber above 50 °C while
   copying, with the advice "give it air, do not stack drives".
   ([Ask Leo: keep an external drive healthy](https://askleo.com/how-to-keep-an-external-hard-drive-useful-and-healthy-longer/))
5. **Safe eject, always.** The dirty bit from the 2026-12-22 batch is the
   consequence of skipping it; the Eject step of Back up makes it the last
   step of every session, and the change log records unsafe removals so
   the user sees the pattern.
6. **Shelf time.** An unpowered SSD is rated to hold data about a year at
   30 °C, less when worn; a hard drive several years. Dell's enterprise
   guidance is to power SSDs up every 2 to 3 months and read them. The
   Overview's "not connected for N days" turns amber at 60 days for an SSD
   vault and 180 for a hard drive, with "plug it in and let it verify".
   ([Dell: SSD data retention when powered off](https://www.dell.com/support/kbdoc/en-us/000198930),
   [Tom's Hardware: unpowered SSD investigation](https://www.tomshardware.com/pc-components/storage/unpowered-ssd-endurance-investigation-finds-severe-data-loss-and-performance-issues-reminds-us-of-the-importance-of-refreshing-backups),
   [PCWorld: death and the unplugged SSD](https://www.pcworld.com/article/427435/death-and-the-unplugged-ssd-how-much-you-really-need-to-worry-about-ssd-reliability.html))
7. **Free space on SSD vaults.** Keep about 20 % free so the controller
   can wear-level; the Space tab already shows fill, add the line at 80 %.
   (General practice; no single source.)

**Gimmicks, left out:** defragmentation (pointless on SSDs, and on a
backup drive written once and read rarely it only adds a full rewrite);
"disk optimizer" and registry-style cleaners; frequent short SMART
self-tests (the attributes above are updated by normal reads anyway);
power-cycling or spinning down a drive on a timer, where the sources
disagree and the power cycle itself is a stress; chkdsk as a health check
(it checks the file system, not the surface, and is only needed when the
dirty bit says so). Sources: the reviews above and
[Backblaze drive stats, ten years](https://www.backblaze.com/blog/10-stories-from-10-years-of-drive-stats-data/).

## 7b. Undo and the change log

Asked the same day: "undo might be difficult, but let's see what is
possible once a change happened, and access to the change log."

What the engine already does makes most undo cheap, as long as the drive is
connected:

| Change | What is kept | Undo |
|---|---|---|
| Copy a new file to a vault | nothing to keep | erase it (to the trash) |
| Replace a file on a vault | the old file in the drive's dated trash | put the old one back, trash the new |
| Erase a duplicate | the file in the trash until retention ends | restore from trash |
| Release a folder to another vault | the copy on the other vault | copy back |
| Rename or move (Files tool) | nothing | move back |
| Trash emptied, retention passed | nothing | none: say so plainly |

So the rule: **every change the app makes is undoable until the trash
holding it is emptied, and the change log says which it is.** Design:

- **Change log** is the History page (section 8) seen per change rather
  than per session: one row per file action with when, what, from, to,
  why (which rule or decision), and the state of its undo: *Undo* (the
  drive is connected and the trash copy exists), *Connect VERBATIM HD to
  undo* (offline), or *Gone* (trash emptied on a date). Filters: by drive,
  by session, by kind, "still undoable".
- **Undo a whole session** = undo its rows in reverse order, skipping the
  ones that are gone, with a dry list first: "will put back 2 files,
  remove 312, 7 cannot be undone (trash emptied 2026-11-02)".
- **Trash retention** stays as the one setting that bounds undo; the
  Settings line says it in those words: "Changes can be undone for 30
  days". Emptying the trash by hand warns with the number of changes it
  makes final.
- **Verification mismatches** (7a, point 2) are logged as changes the
  *drive* made, with "restore from the other copy" as their undo when the
  file also sits on the cloud folder or another vault.
- What stays impossible: undoing on a drive that is no longer registered,
  undoing after a format, and recovering a file the user erased outside
  the app. The log shows these as facts, never as buttons that fail.

Point-in-time restore of a whole vault (Time Machine, Windows Previous
Versions) is out of scope: it needs snapshots or a second copy of every
version, which is what the drives' space is for.

## 8. History, Settings, vocabulary

- **History**: Activity and Sessions merged, one timeline, filters for
  copies / scans / erases / drive events; live items at the top. Each
  row is a change with its undo state (section 7b). The tray
  menu gains "What's running".
- **Settings** grouped by job: *Backing up* (backup days, copying, rules
  defaults), *Drives* (trash retention, scan on connect, SMART), *App*
  (appearance, run in background, start with Windows), *Data* (catalog
  location, export, reset).
- **One vocabulary**: three lights (green / amber / red) for drives; five
  states for Home; three words for protection; *copy / replace / erase /
  release* for changes; *scanning / checksumming / copying* for work. Each
  word always with a time or a count next to it (Synology's pattern).
- **Buttons are verbs, one primary per screen**, and the primary is the
  next step of the job, never a maintenance action.

## 9. Decisions to take

1. ~~Three jobs as the top level (Home, Back up, Find) with Drives, History,
   Settings below: yes, or keep a flat list with better names?~~ **Yes,
   three jobs (2026-12-22).**
2. The step rail on Back up: **the app lights the step** (2026-12-22).
3. Files as a tool inside Find and Drives, no longer a destination: **yes**
   (2026-12-22).
4. Home headline: **the five states** (2026-12-22).

## 9a. Density pass: it is a PC app (2026-12-23)

Seen live for the first time, through screenshots of 1.0.1 on the real
catalog: "The backup day pills are terrible. Remember that this is a PC
app; make use of space; the design is not optimised. Don't need to stick
to simplicity either. There were some improvements though; I liked the
backup sequence thing." And then: "the issue was actually on Backup rules,
but it's spread everywhere, space is not well utilized."

What the desktop guidance says, in the parts that apply:

- Nielsen Norman Group: screen space "should be spent, not hoarded";
  higher density means less moving around; the failure is cramming
  information into small areas while large areas sit empty. Desktop
  screens leave room to enlarge things, not to pad them.
- Microsoft's Windows layout guide: users scan, so place what starts the
  task upper-left and what commits it lower-right; too much space makes a
  window "heavy and wasteful"; "don't center window content just to fill
  space"; group with spacing first, then separators, then boxes, and keep
  to about seven groups a page; put optional steps behind progressive
  disclosure. Its numbers, for 9 pt Segoe UI: related controls 7 px
  apart, unrelated 11 px, label to control 5 px, command button 75x23,
  text box 23 px high, one or two button widths per surface.
- Apple's layout chapter: split views, outline views and inspectors for
  master/detail; disclosure controls to keep a sidebar's height down.
- Tufte through Raskin: pixels are ink; remove what carries no data.
  Density essays (Strom, Hilton, Atwood) agree that people who live in a
  tool want density, and that whitespace is meaningful only when it
  separates groups, not when it pads them.
- Linear and its imitators: density works when the grid is tight (4 or 8
  px unit), type is 13 px, rows are 28 to 32 px, and the keyboard is first.

The v5 pages broke most of this: 14 to 15 px type, 50 px sidebar rows,
cards padded like a phone, a single column with a third of the width
empty on the right, and controls (the Sunday pills) drawn as big tappable
targets for a mouse that needs 16 px.

Decisions, applied as M16 and shipped in 1.0.1:

1. Type 13 px, line height 1.4; h1 18 px; section titles are small
   uppercase labels, the Windows Settings way, not 15 px headings.
2. Rows 28 to 30 px: sidebar items, table rows, list lines, tree rows.
   Buttons 4 x 12 px padding, small buttons 2 x 8; inputs 5 x 8.
3. Spacing on a 4/8 grid: 6 to 8 px between related things, 14 to 16 px
   between groups, page padding 14 x 20, no max-width on the page.
4. Use the width: Home is a grid (protection left, drive list right with
   health and the first reason as a second line); Rules is a grid (rules
   and proposals left, Backup days and "how a rule works" in a right
   aside, the help text written out instead of hidden behind a ?);
   Settings flows its five groups into two balanced columns.
5. Backup days is a five-cell toggle strip (1st 2nd 3rd 4th 5th / Sun)
   with Next and Last reminder under it, in place of the pills.
6. Sessions drops the Finished column (started plus duration) and lays
   its buttons in a row, so the table fits the window.
7. The step rail stays: it is the one piece the owner liked. Compacted
   like everything else.

### Mouse and keyboard conventions to adopt (from the Windows UX guide)

Read 2026-12-23 from Microsoft's desktop guidelines (inter-keyboard,
inter-mouse, cmd-menus, ctrl-list-views, ctrl-tree-views). Windows 7 era,
still the reference for Win32 behaviour. The parts that bind this app:

- Mouse: single click selects or activates, double click runs the default
  command, right click opens a context menu. Every double-click or hover
  action must also exist as a button or menu item. Click target at least
  16x16 px; splitters at least 5 px. Tooltip after about one second;
  busy pointer after one second of waiting. Hand pointer only on links.
- Keyboard: Tab visits controls in reading order; arrows move inside a
  group; Space activates, Enter runs the default button, Esc cancels.
  Access keys (Alt+letter, underlined) for accessibility; shortcut keys
  only for frequent commands and shown in menus and tooltips. Free and
  recommended: Ctrl+G J K L M Q R T, Ctrl+digit, F7 F8 F9 F12. F2 renames.
  Never repurpose a well-known shortcut (Ctrl+F is Find).
- Lists: full-row select, Shift+click range, Ctrl+click toggle, selection
  count under a multi-select list. First click on a header sorts up,
  second down, previous sort is the secondary key. Numbers right-aligned,
  text and dates left. Name column first, long variable text last. Width
  fits the longest value; avoid horizontal scrolling. Show 3 to 20 rows.
- Trees: only for three or more levels; four at most; keep expand state.
- Context menus: at most 15 items in groups of 7, no submenus, default
  command bold and first, Properties last; remove what does not apply but
  keep Cut/Copy/Paste/Delete/Rename disabled. "..." only when the command
  needs more input first.
- Buttons: OK / Yes first, then No, Cancel, Apply. Never disable the
  focused control; always show the focus ring.

Built as M17 on 2026-12-23 (src/components/desk.tsx holds the shared
pieces): Ctrl+1..6 for the sections and Ctrl+F for the search box, shown in
the sidebar tooltips; F5 rescans the chosen drive, F2 opens its name for
editing (Enter saves, Esc reverts); right-click menus on drive rows, rule
rows, sessions, search results and Browse rows, each carrying the same
commands as the buttons with the default one bold and first; sortable
headers on Drives, Rules, Sessions and the Change log, remembered per
table; Shift and Ctrl selection in search results, double-click opens.

Second round of the owner's feedback, same day: "too much words and big
letters, information can appear upon hovering... the Sessions table is too
wide, a longer drive name would be weird... use vertical space, expansion,
clicking for more... name handling nightmare." Done with M17: h1 16 px,
headline 18 px; Settings hints and the Rules explanation moved into
tooltips and ? popovers; Sessions is now six columns (drive, started,
result, a one-line change summary, size) with the full counts in an
expanding row and the breakdown on hover; every drive name goes through
one `.name` rule (ellipsis at 150 to 200 px, full name as the tooltip).

Third round, same day: "what's missing is handling the text, too much of
it." Text pass: every sentence over about forty characters that was on
screen by default was either cut to a label or moved into the tooltip of
the thing it explained (Settings maintenance rows, the Find hint, the
Back up step bodies, the Drives panel's SMART and trash lines, the Jobs
form, the empty states). The rule from here on: on screen, a noun or a
short clause; the why on hover; the how behind ?.

Still open: master/detail for Drives (list left, the selected drive's
bands right, like an inspector) instead of the accordion; Browse's table
still scrolls sideways at 1120 px.

## 10. Milestones (proposed)

- **M10** Shell: new sidebar, Home with headline state and drives strip,
  History merge. Mostly front-end; the back end already has every number.
- **M11** Back up page with the step rail; Pending rewritten per drive;
  rules and days as its second tab.
- **M12** Find: search-first Library with drive chips; copier as a sheet.
- **M13** Drives panel in three bands; Settings regrouped; vocabulary pass
  over every page and the tray.
- **M14** Drive care: SMART trend store and sparkline, scheduled verify
  with mismatch report, extended self-test button, temperature and shelf
  time warnings (section 7a).
- **M15** Change log with per-row undo and session undo (section 7b).
- **M16** Density pass (section 9a): built 2026-12-23, in the 1.0.1
  installer.
- **M17** Keyboard and mouse layer (section 9a): built 2026-12-23.

Queued from testing the installed 1.0.0 (2026-12-23), outside the design
milestones:

- **Scanner parallelism by drive type.** The deep scan hashes with a fixed
  four threads; a USB hard drive wants one or two (seeking kills it), an
  SSD or NVMe wants more. Size the pool from the bus and media type the
  health module already reads. Done in M14 from the remembered media type
  (2 / 6 / 4 threads); the bus type is not used yet.
- **Duplicate proposals that look wrong.** A real checksum match between
  two 358-byte release-note files (YTSProxies.com.txt vs YIFYStatus.com.txt
  in two different film folders) was proposed as an erasure. Correct, but
  unreadable and not worth doing: show both paths and "same checksum"
  plainly, add a size floor for duplicate erasures, and do not propose
  erasing a file in a folder whose other files do not match.
- **1.0.1 installer** with the fast scanner (M9) once the user is done
  testing 1.0.0.
- **Safe disconnect, fixed 2026-12-23.** It used to skip its own scan when
  one was already running and eject at once, while that (cancelled) scan
  still held a large file open for its checksum; Windows refused. Now the
  button asks "Refresh, then eject" or "Eject now" (the refresh is the
  quick scan, usually seconds on the new scanner), a running scan is
  stopped and waited for, large-file hashing checks for cancel every 8 MB,
  and the eject is tried three times. Still to do (M13 / M14): name the
  program that holds the drive, via CM_Request_Device_Eject's veto name,
  instead of sending the user to the taskbar.

Next: the backup rule as a tool (Routines) is drafted in DESIGN-v6-routines.md; its M18 (model, matcher, planner routing, scheduled erasures, preview) and M19 (the Routines tab, editor with live preview, templates, migration of the rules, Changes grouped by routine, Find chip bar and Save as routine) were built 2026-12-23. The scanner now rebuilds the plan before the checksums and reports them per file with a rate and time left.

Updates (2026-12-23, version 1.0.2): the app updates itself from the
project's GitHub releases. Settings → Updates shows the running version, when
GitHub was last asked and the result; "Check now" asks again; when a newer
release exists the sidebar foot says "Update 1.0.x is ready" and Settings
offers "Install and restart", which downloads the installer, checks it against
the app's signing key (minisign, public key in tauri.conf.json), runs it
passively and restarts. The app looks 15 s after start and once a day;
nothing installs without the click. The release workflow signs the installer
with the private key kept in `~/.tauri/vault-backup.key` on the owner's
computer and as two repository secrets, publishes the release on a `v*` tag
and attaches `latest.json`. The repository was made public for this, so the
app can fetch without a login.

## Eject, rebuilt (2026-12-24)

Why it was hard, from Windows' own log on the owner's PC (System, event 225):

- The 4 TB and the 500 GB drive sit in one USB dock, which Windows ejects as
  one device. The app let go of the chosen drive only.
- Windows Search and EaseUS DiskHealth held drives open. The app went through
  the shell's Eject verb, which does not say who is in the way.
- After a refusal the volume blinks away and back. The watcher took that for a
  new connection and scanned the drive, in the way of the next attempt.
- The button was off while a copy ran, and up to two seconds went by before
  the folder watch was closed.

Now (`src-tauri/src/eject.rs`, `ops::start_disconnect`):

- One click starts it; no question unless a copy is running (stop it, or
  finish it first). From that moment nothing new starts on any drive of the
  device.
- `CM_Request_Device_Eject` on the USB device, tried again for a minute with
  growing pauses. It never forces, so trying is harmless.
- The watcher and the disk list leave all drives alone while Windows is asked.
- Who blocks is named, from event 225. An ordinary program can be ended from
  the dialog after a confirmation; Windows' own never.
- "Safe to unplug" appears only after Windows agreed and the letters are gone.
  With the window hidden, a notification says it.
- Eject is on Home, Drives, Back up and in the tray menu.

Not built: a forced dismount (it cuts off programs that are writing).
`cargo test real_drives -- --ignored --nocapture` lists which letters leave
together and who blocked them lately, without ejecting anything.

## Scan in stages (2026-12-24)

Listing a drive takes 1-2 s. The hours went into reading every byte of every
file each time a vault connected (5,042 GB left to do on the owner's three
vaults), and the results were only written at the end of the pass, so closing
the app lost them.

Now (`src-tauri/src/scan.rs`), when a vault connects or on **Scan now**:

1. **List** names, sizes and dates; the plan is rebuilt from that.
2. **Size.** A size no other vault file has means no duplicate: not opened.
3. **Both ends.** For the rest, the first and last 64 KB (files up to 128 KB
   whole, which gives their checksum). About 2.4 GB on those three vaults.
4. **In full, on request.** Files that still match are *likely duplicates*;
   Find > Duplicates > **Confirm** reads just those.

- Matching ends are not proof: 15 groups on the owner's PC matched and
  differed. Erasing a duplicate (and releasing a staged copy) therefore
  compares full checksums first, reading what has none. When the other drive
  is away and has no checksum on record, the change waits for it. Before, an
  "identical copy" went on name, size and date.
- Results are saved every 2 s or 500 files. A stopped deep scan goes on from
  there; a stopped verify starts over.
- Spinning disks (and drives of unknown kind) are read in disk order
  (`FSCTL_GET_RETRIEVAL_POINTERS`, no administrator rights), four files at a
  time, those from 8 MB one by one. Opening a file costs about 10 ms here,
  most likely the virus scanner; side by side those waits overlap. The order
  is worked out for 1,000 files at a time: for a whole drive up front it meant
  1 min 45 s without a sign of life on the first real run.
- A drive that connects is listed once, by its scan, which also removes the
  unfinished copies (`.vbtmp`) left from before; old trash goes after the
  scan. This was a separate, silent pass that took about half a minute.
- **Deep scan** (a checksum for every file) and **Verify** run when asked or
  on the schedule in Settings. They are what finds files gone bad.

Looked at and left out: reading the NTFS file table (needs administrator
rights) and the change journal (works without, but gives no names). Both speed
up the listing, which is already the fast part.

Measured on the PC's SSD only, debug build, 9,514 files / 425 MB: listing
0.4 s, staged scan the first time 12 s, after that 0.5 s. First run on a 2 TB
USB hard drive (60,117 files, version 1.0.4, before the two changes above):
33,789 files read in 6 min 10 s, the silent 1 min 45 s included. On files not
opened before, batches took 15.5 ms a file against 18.4 (`batch_bench`), with
no pause over 0.3 s. `cargo test scan_bench -- --ignored --nocapture` and
`ends_bench` repeat it with `VB_BENCH_DIR` set.

## Review by folder (M21, 2026-12-24)

The owner's list held 726 erases in 224 folders, none over 1 MB, and asked for
one click each: "Approve all" silently skipped them, because its rule knew
same-path copies only.

- `review.rs` groups a drive's changes into folder pairs (`review_folders`).
  A folder that goes completely is one row, as high up as that holds; the rest
  gathers where the two sides stop mirroring each other. Every change is in
  exactly one row, and there is no 2,000-row limit any more.
- **identical**: both folders hold exactly the same files. **whole folder**:
  every file is also on the other side, which holds more or other names.
- A row opens to its subfolders and files. With some of them ticked, the
  row's buttons act on those ("Approve 15"). Shift ticks a range, Ctrl+A all,
  Esc none; right-click carries the same commands.
- Folders under a chosen size (1 MB to start with) share one row.
- The arrow button opens a folder in Explorer, on either side. The swap
  button keeps this copy and erases the other: this change is rejected and
  the opposite one, approved, goes on the other drive's list.
- Bulk approvals now include copies with the same checksum under another
  name. They still leave out a vault copy that is newer, older versions and
  what a routine erases; those are approved on their own row.
- Unchanged: nothing is written before Copy, an erase compares both files in
  full first, and erased files go to the drive's trash.

## When everything is done (M22)

For work left running overnight: Stay on, Sleep, Hibernate or Shut down,
chosen at the foot of the sidebar or under Running now (`finish.rs`).

- It holds for one time and is not saved. Chosen while nothing runs, it waits
  for the next scan or backup. The app's own rescans of a changed folder do
  not count as that work.
- One job ending is not the end: routines and the copies they release follow
  it. The computer must be quiet for a minute, then a countdown of a minute
  is shown over every window. Work that starts puts it back to waiting; so
  does waking from sleep.
- "Do it now" on a drive that is still to be scanned is work under way: the
  computer stays on until the changes that wait for that scan are done.
  Approved changes nobody started do not hold it on; they are kept.
- Nothing is interrupted. A paused operation or an unanswered question keeps
  the computer on. Stopping the last operation by hand waits for new work.
- Windows is kept awake until the end, whatever the keep-awake setting says.
- Shut down is a full one, so the drives are let go of. It does not close
  programs with unsaved work unless told to. Where a locked screen makes
  Windows refuse, the computer hibernates instead.
- What ran, and what failed, is shown the next time the app is open.
