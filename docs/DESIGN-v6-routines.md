# Design v6 draft: Routines, the backup rule as a tool

Date: 2026-12-23. Status: M18 (the model, matcher, planner routing, scheduled erasures and preview) built 2026-12-23; see section 12.

## 0. What prompted it

The owner, after the v5 screenshots: "The backup rule can be a powerful
tool for the user; find different ways to use it, including automation,
choosing folders to skip copying to backup, scheduling deletion, or
selecting files to include in the backup, etc. Add more ideas and give it
a name. You don't need to specify the whole file directory; the directory
has to be somewhere, though. Also, add pre-selected filters like last
modified, per standard folder, sort by size/name, filter by format, etc."

## 1. What a rule is today

One row: *folder F of device D goes to vault V*. Mode is always "add"
(copy new and changed, never erase). It carries a list of glob exclusions,
an auto-run flag (copy without asking when both drives are connected) and
a status (proposed / active / dismissed). The planner looks a file's rule
up by (device, top-level folder). Beside it live three other standing
instructions that look like rules but are not stored as one:

- **Manual jobs**: source, destination, mode add or mirror, verify,
  exclusions, conflict policy; run by hand.
- **The Documents mirror**: `Documents` on a vault is kept in the cloud
  folder; hard-coded in the planner.
- **Settings that are really rules**: verify each vault every N months,
  changes can be undone for N days, backup days.

Four mechanisms for one idea. v6 folds them into one.

## 2. The name: Routines

A **routine** is a standing instruction the app carries out for you. The
word is plain, it already means "something done regularly without being
asked", and it covers copying, skipping, erasing and checking equally,
where "rule" suggests only filtering and "job" only a one-off. In the app:
the Rules tab under Back up becomes **Routines**; a proposed rule becomes
a *suggested routine*; a manual job becomes a routine whose trigger is
"when I run it".

Considered and set aside: *Standing orders* (right meaning, but reads as
banking), *Recipes* (Hazel's word, playful but vague about automation),
*Policies* (corporate), *Habits* (belongs to the person, not the app).

## 3. Anatomy: four clauses, read as one sentence

Every routine is one sentence built from four clauses. The editor shows it
as a sentence with drop-down chips (the Outlook rules / Hazel pattern), so
there is no form to decode:

> **Keep** *Photos and Video* **in** *any folder called DCIM* **on** *Zaid's
> phone* **on vault** *G:*, **when** *both are connected*, **without asking**.

### 3.1 Where (scope)

- **Drive**: one registered drive or device, *any device*, *any vault*,
  *the staging drive*, *the cloud folder*.
- **Folder**, any of:
  - a top-level folder as today (`Pictures`);
  - a **standard folder** by role (Music, Documents, Pictures, Movies,
    Videos, Others, Unprocessed), which follows the folder wherever the
    device keeps it;
  - **a folder by name, anywhere**: "any folder called `Screenshots`",
    "any folder whose name ends in `.photoslibrary`", "any folder called
    `node_modules`". Depth does not matter; the owner never types a
    path. This is the owner's "the directory has to be somewhere".
  - **a full path** when wanted (`DCIM/Camera`), picked from a tree of
    the last scan rather than typed.
- **Depth**: this folder only, or this folder and everything under it
  (default).

### 3.2 Which (match)

Zero or more conditions, all of which must hold. Each is a preset chip
first and a free field second:

| Condition | Presets | Free form |
|---|---|---|
| Kind | Photos, Video, Audio, Documents, Archives, Other | extensions: `cr2 dng` |
| Name | starts with, ends with, contains | glob: `IMG_*.HEIC` |
| Size | under 1 MB, over 100 MB, over 1 GB | number + unit |
| Modified | this week, this month, older than 90 days, older than a year, older than 2 years | before / after a date, older or newer than N days |
| Copies | only here, already on a vault, on two vaults, on staging and vault | — |
| Checksum | verified copy exists, no checksum yet | — |
| Hidden or system files | include, leave out (default) | — |

"Copies" and "Checksum" are what make erasing safe (section 5).

A routine with no condition matches everything in its scope, which is
today's rule.

### 3.3 What (action)

- **Keep on vault V**: copy new and changed files, never erase (today's
  "add"). V may be *the vault the folder is assigned to*, *the vault with
  the most free space*, or a named one.
- **Mirror to V**: exact copy; files gone from the source go to V's trash
  (today's manual job mirror mode).
- **Skip**: leave out of every backup. A Skip beats a Keep that also
  matches (section 4), so "skip any folder called Screenshots" is one
  routine, not an exclusion on each.
- **Also keep in the cloud folder**: a second copy in OneDrive (the
  Documents mirror, now a routine the owner can see, change and add to:
  "also keep Pictures/Family in the cloud").
- **Move to vault and free the source**: copy, verify the checksum on the
  vault, then erase from the device or staging drive. "Free the phone of
  video older than six months."
- **Erase after N days**: scheduled deletion. "Downloads older than 30
  days", "Screenshots older than 90 days", "anything in Unprocessed older
  than a year that is already on a vault". Always into the drive's trash,
  always listed under Decide first unless the routine says otherwise.
- **Release from staging once on a vault**: today's hard-coded release,
  made visible and tunable (keep a staged copy for N days after).
- **Verify every N months**: per-routine override of the Drives setting;
  "verify the RAW photos yearly" without verifying 4 TB of video.
- **Prefer vault V for this kind**: a routing hint rather than a copy:
  "video goes to the 4 TB drive, documents to the 500 GB one", used by
  the planner's hierarchy before free space.
- **Flag for review**: do nothing, show the matches under Decide with the
  routine's name. The owner's dry-run routine.
- Later, not v6: *file into Year/Month folders* (photos), *rename by
  pattern*, *convert* (never: the app does not touch content).

### 3.4 When (trigger) and approval

- **When both drives are connected** (today's auto-run).
- **On backup days only** (the Sundays from Settings).
- **After every scan of the drive**.
- **At a time while the drive is connected** (nightly 02:00).
- **When the vault's free space drops under X** (for erase routines).
- **When I run it** (today's manual job).

And one switch per routine: **ask first** (the matches wait under Decide)
or **without asking** (they go straight to Copy, and to the change log).
Default: ask first for anything that erases or moves, without asking for
Keep and Mirror.

## 4. Order, conflicts, preview

- Routines are an ordered list; drag to reorder. For one file, the first
  matching routine of each action family wins (one destination, one erase
  schedule), and **Skip always wins** over Keep, Mirror and Move. The
  list marks a routine that can never fire ("shadowed by routine 2").
- **Preview is the editor's right half**, live: "matches 1,214 files ·
  3.2 GB on the last scan", then the files in a table with the same
  sortable headers as Find (name, folder, size, modified, where), sorted
  by size by default so the owner sees what weighs. A routine that erases
  or moves cannot be enabled until its preview has been opened once.
- **Run now** on any routine does one pass and shows the result as a
  session under History, like a job today.

## 5. Safety rails

- Every erase and move goes to the drive's trash and the change log, and
  stays undoable for the retention window. No exception for routines.
- Erase and Move routines get the condition **"has a verified copy on a
  vault"** pre-ticked. Unticking it shows a warning in the preview header
  ("17 files have no other copy") and switches the routine to ask-first.
- A routine never erases more than a cap per run (default 5,000 files or
  50 GB; Settings); the rest waits for the next run and says so.
- A routine whose drive has been renamed or removed is paused, not
  deleted, and says why in the list.
- Suggested routines (the planner's proposals) are never enabled by the
  app; the owner enables them.

## 6. Starter routines (templates)

Offered from "+ Routine" as a list to pick from, each pre-filled and
editable, each with a one-line why:

1. **Phone photos to the vault**: Photos and Video in any folder called
   DCIM on *device* → Keep on the assigned vault, when connected, without
   asking.
2. **Skip the noise**: any folder called Screenshots, Cache, .thumbnails,
   node_modules, `*.tmp` → Skip.
3. **Downloads clean themselves**: Downloads, older than 30 days, already
   on a vault → Erase, ask first.
4. **Documents also in the cloud**: Documents on any vault → Also keep in
   the cloud folder (replaces the hard-coded mirror on upgrade).
5. **Free the phone**: Video on *device*, older than 6 months → Move to
   vault and free the source, ask first.
6. **Big files to the big drive**: anything over 1 GB → Prefer the 4 TB
   vault.
7. **Archive cold projects**: any folder called Projects, not modified for
   2 years → Keep on *vault*, then Erase from staging after 30 days.
8. **Yearly check of the irreplaceable**: Pictures on every vault → Verify
   every 12 months.
9. **Watch before acting**: anything under Unprocessed older than a year
   → Flag for review.

## 7. The same filters on Find

The conditions of section 3.2 are the filter bar of **Find → Search**:
chips for Kind, Modified, Size, Standard folder and Drive above the
results, with the sortable headers already there (name, folder, size,
modified, where). Two consequences:

- The owner learns one vocabulary; a routine's preview *is* a search.
- **Save as routine** on a search: the current chips become the Where
  and Which clauses, the owner picks the What and When. "Find everything
  over 1 GB not touched in two years" becomes "and move it to G:" in two
  clicks.

Browse gets the same chips as a filter on the table under a folder.

## 8. Data model and migration

- New table `routines`: id, name, enabled, position, scope (JSON), match
  (JSON), action (JSON), trigger (JSON), ask_first, status (suggested /
  active / paused / dismissed), reason, last_run, created_at, updated_at.
- `rules` rows become Keep routines (scope = device + top folder,
  excludes = a sibling Skip routine per pattern, auto_run → trigger
  connected / ask_first = !auto_run). `jobs` rows become routines with
  trigger "when I run it". The Documents mirror becomes starter routine
  4, enabled. The two tables stay one release for rollback, then go.
- The planner's `Excluder` grows into a `Matcher` (globset for names and
  folder-by-name, plus size, mtime, kind and copies predicates evaluated
  against the catalog). Routing: first matching Skip, else first matching
  Keep / Mirror / Move, else today's hierarchy.
- Scheduled erasures are ordinary `delete` actions with a `due_at` and a
  `routine_id`; Decide groups them by routine with the due date; the copy
  worker runs them on or after `due_at`.
- Time triggers reuse the backup-day reminder scheduler; the space trigger
  is checked at every drive refresh.

## 9. Where it lives on screen

- **Back up → Routines** (the tab renamed): the ordered list in the left
  main column as a table (sortable: name, where, what, matches, last run)
  with right-click Run now / Edit / Pause / Duplicate / Remove; Backup
  days stay in the right aside.
- **Editor**: a sheet. Sentence builder on top (four clause rows of
  chips), preview table below filling the sheet's height. Enter saves,
  Esc closes, Ctrl+Enter runs once.
- **Decide** step: matches grouped by routine, each group with the
  routine's sentence as its heading and Approve / Skip this time / Edit
  routine.
- **Find → Search**: the chip bar and *Save as routine*.

## 10. Milestones (proposed)

- **M18 Routines model**: table, migration from rules and jobs, Matcher,
  planner routing by routine, scheduled delete actions, preview query,
  Rust tests for order, Skip-wins and the verified-copy rail.
- **M19 Routines UI**: tab rename, list, sentence editor with live
  preview, templates, Decide grouping, Find chip bar, Save as routine.
- **M20 Triggers**: on backup days, after scan, at a time, under free
  space; Run now sessions; caps and pause states.

## 11. Open questions for the owner

1. The name: Routines, or one of the alternatives in section 2?
2. Fold manual jobs into routines, or keep Jobs as its own thing?
3. Default approval for erase routines: ask first always, or allow
   "without asking" once the verified-copy condition is on?
4. Should Skip routines also hide the files from Find, or only from the
   backup?

## 12. Built as M18 (2026-12-23)

What exists in the code after M18, and where it departs from the draft:

- **Additive, no migration yet.** The `routines` table is new; the old
  `rules` and `jobs` tables are untouched and the Rules tab still edits
  rules. The planner's router (`routines::Router::load`) compiles the
  routines in list order and then the old rules after them (an active rule
  is a Keep on its device folder with its exclusions, a dismissed rule a
  Skip), so a catalog with no routines plans exactly as before. The real
  migration moves to M19 with the UI, so the owner never has two editors
  for one instruction. Question 2 of section 11 (fold jobs in) stays open.
- **Actions built:** keep, skip, prefer, cloud (also keep in the cloud
  folder), erase. Mirror, move, release tuning, verify and flag are refused
  at save time with a message naming what is built. Erase is refused for a
  device or "every drive" scope until Move exists; it works on a vault, the
  staging drive and the cloud folder.
- **Where:** a drive or a kind of drive; folder by top level, by **name
  anywhere** (glob allowed, `{a,b}` alternation included), or by full
  path; recursive or that folder only.
- **Which:** kinds (families), extensions, name (starts, ends, contains,
  glob), size bounds, older or newer than N days, before or after a date,
  copies (only here, on a vault, on two vaults, staged and on a vault),
  checksum (verified, none), hidden files, exclusions. Folder names count
  for exclusions as they do for the scanner.
- **Routing order in the planner:** Skip (any position) wins; then the
  first Keep that names a vault; then the folder's assignment; then
  Prefer; then the vault that already holds the folder; then free space.
  Prefer sits above the neighbour inference because it is the owner's
  word; the draft had it just before free space.
- **Erase:** every match becomes a `delete` action with `routine_id` and
  `due_at` (the file's last change plus *after N days*; none when no delay
  is set). The apply step waits for the due date and says so. A copy on
  another vault, when one exists and its record is fresh, is recorded as
  the keeper and is never erased by the same routine in the same pass;
  with the "already on a vault" condition a file without such a copy is
  left alone, without it the file goes, standing for itself. At most
  5,000 per routine per plan. Decisions (approved, rejected) survive
  rebuilds as for every other action; pausing a routine withdraws what it
  planned.
- **Ask first / without asking:** a routine set to act without asking has
  its changes approved as soon as they are planned (conflicts excepted);
  after a device scan the drives holding such work are started. Default:
  erase asks first, the rest do not.
- **Preview** (`preview_routine`): counts, bytes, files with no copy on
  any vault, the heaviest 200 matches with their due dates, the sentence,
  and warnings (lone copies for an erase, more than the cap, a Keep aimed
  at vault files). It stores nothing.
- **Sentence:** every routine renders as one sentence ("Keep Photos and
  Video in any folder called DCIM on PHONE on G:, when connected, without
  asking."), which M19 shows in the list and the editor.
- **Templates** (`routine_templates`), pre-filled from the drives
  registered: phone photos to the vault, skip the noise, skip caches and
  build folders, old screenshots clean themselves, staged copies that are
  safe on a vault, family pictures also in the cloud, big files to the
  big drive. Templates that need Move or Verify wait for those actions.
- **Commands:** list_routines, save_routine, delete_routine,
  set_routine_status (active / paused / dismissed), reorder_routines,
  preview_routine, routine_templates, run_routine (approves what the plan
  holds for the routine, erasures only once due, and starts the connected
  drives concerned). Typed in `src/api.ts`; no page uses them yet.
- **Tests:** scope (top, named, glob, path, depth), the Which clause,
  the copies tests against the catalog, save validation and list order,
  the router with old rules riding along, preview counts and warnings,
  templates compiling, and a planner test covering skip, keep, prefer,
  cloud and erase with and without the copy condition.
