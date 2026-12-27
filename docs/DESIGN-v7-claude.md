# Design v7: Claude works through the app

Date: 2026-12-27. Status: built, see section 9.

## 1. What prompted it

The owner did a large clean-up in a chat with Claude instead of in the app.
The chat offered three or four named groups with a size and a
recommendation, and took one short answer. The app offered long lists. But
the chat worked past the app: no trash, no undo, and the app's records were
wrong afterwards.

The aim: talk in the chat, decide in the app, and let the app do the work.

## 2. What the owner sees

- **In the chat**: "what can go from Vault 2?" Claude reads the catalog,
  answers in groups, and puts the groups in the app.
- **On Home, one line**: "Claude suggests 3 things".
- **In Back up, above the list**: one card per group with its name, files,
  size, the drives, and one sentence why. *Agree*, *No*, and *Show files*.
- *Agree* approves that group. Nothing runs until *Do it now*, as today.
- **In Settings**: *Let Claude connect* (off until switched on), and
  *Folders Claude does not see*.

## 3. What Claude can and cannot do

| Can | Cannot |
|---|---|
| list drives, free space, last scan | approve, or start approved work |
| search, open a folder, see sizes | erase, empty a trash, format, eject |
| list duplicates with the app's filters | change settings, roles or routines |
| suggest a group, see the answer to it | answer "were these files your doing?" |
| take back a suggestion of its own | read what is inside a file |

The right column is not a permission that can be switched on: the connection
has no such request. *Agree* exists only as a command of the window.

What this does not prevent: a Claude session that may run commands on the
computer can still change files past the app. The connection tells Claude to
use the app for registered drives. That is a request, not a lock.

## 4. How it connects

    Claude  <-- stdin/stdout -->  vault-backup.exe --claude  <-- named pipe -->  the running app  -->  catalog

- The helper is the same program with a flag, handled before anything else
  starts, as the administrator worker is (`worker.rs`). It holds no data and
  **never opens the catalog**.
- Why not simply read the catalog: the Claude desktop app gives the programs
  it starts a private view of `%APPDATA%`. Tested on 2026-12-27: read
  directly, the catalog was a copy a week old; asked through a pipe, a
  program outside that view gave the real one. A helper without a window
  could use stdin, stdout and the pipe.
- The app must be running (the tray is enough). When it is not, the helper
  says so and does not start it.
- The pipe is for the same Windows user only, refuses other computers, and
  exists only while the setting is on. No network port is opened.
- A request has a size limit and a time limit, and a bad one is an error
  answer: a panic would end the app (`panic = "abort"`).

## 5. Requests

| Name | Answer |
|---|---|
| `drives` | name, role, connected, free space, last scan, record in doubt or not |
| `find` | files by words, kind, type, date, size, drive, folder |
| `folder` | what is in a folder, with counts and sizes |
| `duplicates` | folder pairs, the side the app would keep, files and bytes |
| `duplicate_files` | the files behind one pair |
| `suggest` | makes one group; answers what was taken and what was left out, and why |
| `suggestions` | the open ones, and what the owner decided |
| `take_back` | removes an open suggestion made by Claude |

The reading ones use what is there (`library.rs`, `planned.rs`). Answers are
short pages with totals, never the whole catalog. File names are data: the
connection says so to Claude, since a name could hold an instruction.

## 6. Suggestions

Tables of their own, `suggestions` and `suggestion_files`, not `actions`:

- copies and moves planned by hand enter `actions` **already approved**
  (`planned.rs`), which must never happen to a suggestion;
- the planner clears and rewrites `actions`; suggestions must outlive that.

Two kinds at first: **erase extra copies** (each file names the copy that
stays) and **copy or move into a folder**. A suggestion is an exact list of
files with size, date and checksum of both sides, made at that moment.

Checked when it is made, and again at *Agree*, file by file:

1. Both files are on record as they were. One that changed is left out.
2. The copy that stays is not going away itself, in any suggestion or any
   approved change.
3. Neither drive's record is in doubt: the last scan was complete and no
   "were these files your doing?" is open. So an old list cannot be relied on.
4. Not a pair the owner refused before, and not in a hidden folder.
5. Different versions are never a duplicate; "likely the same" is said so.

*Agree* then makes approved changes, in one transaction, with what was agreed
kept as for every approval. All later guards stay as they are: a scan since
the drive was connected, both files read in full before an erase, the trash,
undo. The card says how many files were left out, if any.

A file with **no other copy** cannot be suggested for erasing. Claude can name
such files in the chat; erasing them stays by hand.

## 7. Privacy

- Claude receives names, folders, sizes and dates of what it asks for.
  They leave the computer. The contents of files do not.
- A hidden folder is left out of every answer, also of duplicates and of
  counts. It holds for the folder on that drive and everything below.
- The switch says this in one sentence before it is turned on.

## 8. Limits of the first version

- Claude sees what the app sees: vaults, and `to Backup` on devices. Whole
  drives are the next step, not this one.
- For the Code tab of the Claude desktop app first. The Chat tab has a
  settings file of its own; later.

## 9. How it was built

- `claude.rs`: the helper and its protocol, the pipe, the requests.
  `suggest.rs`: the suggestions. `Suggestions.tsx`, `ClaudePanel.tsx`: the
  cards and the settings.
- The protocol is a small part written here. It speaks the revision without
  a handshake (2026-07-28) and the older ones with `initialize`.
- The requests use a connection of their own to the catalog. SQLite itself
  refuses it every write outside the two tables of suggestions, and it reads
  the files through a view without the hidden folders. So a mistake in one
  request cannot reach an approval or show a hidden name.
- What the app itself proposed for a file and the owner has not decided does
  not stand in the way: at *Agree* it is dropped where the suggestion touches
  the same files. An approved change is never overruled: the file is left out.
- A drive in doubt stops the whole suggestion, and *Agree* too; it stays open.
- *No* is remembered: the same erase or copy is not suggested again, unless
  the owner chooses *Ask me again*. Erasing the other copy instead is another
  question, and can be.
- A copy that something else may take the place of, even when that is only
  proposed, does not count as one that stays.
- What is known of two files is looked up again at *Agree*, with the
  fingerprints of their ends: known to be different is never an erase.
- At most 20 open suggestions, 100,000 files in one.

Tried on 2026-12-27 with invented files: the built program, started from
inside the Claude desktop app, reached a catalog served outside it; a group
went from there to the trash and back by undo.

Still to see on a real computer: whether a running Claude session notices the
new connection or a new one is needed, and that an update of the app replaces
the program while a helper runs (the installer closes programs of that name;
Claude then connects again).

Tests that must exist whatever else changes (`claude/tests.rs`): no request
can reach an approve, apply, purge or format; a suggestion never appears in
`actions` before *Agree*; two suggestions can never erase each other's copy; a
hidden folder appears in no answer.
