---
title: Saved notes (memory.db)
tags: [memory, notes, sqlite, search, lookout, juno, migration]
related_paths:
  - "services/hub-rs/src/services/workspace/memory_db.rs"
  - "services/hub-rs/src/services/workspace/memory_db/files.rs"
  - "services/hub-rs/src/services/workspace/memory_db/backup.rs"
  - "services/hub-rs/src/services/sessions/retention/notes.rs"
  - "services/hub-rs/src/services/workspace/memory.rs"
  - "services/hub-rs/src/services/fleet/lookout/notes.rs"
  - "services/hub-rs/src/services/fleet/lookout/memory.rs"
owner: Damien Touchette
last_reviewed: 2027-01-01
---

# Saved notes

`memory.db` in the hub's data folder holds what Workspacer remembers: the
[shared notes](project-memory.md), the Lookout's notes, its recaps, the user's
recent requests to it. It is apart from `chats.db`, so deleting or expiring chats
never touches it. The hub is the only writer, over one connection
(`MemoryDb::at` gives everybody in the process the same one).

| File | Knows |
|---|---|
| `workspace/memory_db.rs` | the file: version, damage, schema, search indexes |
| `workspace/memory_db/files.rs` | the JSON files of earlier hubs |
| `workspace/memory_db/backup.rs` | backups, and taking one in |
| `sessions/retention/notes.rs` | "Back up now" and "Import a backup" for them |
| `workspace/memory.rs` | shared notes: who may do what |
| `lookout/notes.rs`, `lookout/memory.rs` | the Lookout's notes; recaps, requests, cursor |

## Who sees what

Shared notes and the Lookout's have tables and indexes of their own. An agent's
query names its project in the same statement (`APPLIES`), so the limit of 12 and
the count of `more` are over its notes only. The Lookout does not read shared
notes, nor an agent the Lookout's. Recaps are in `lookout_recall` only, and only
with summaries on, never in what a Peer hears (`lookout.ask`).

Saved chats are not in here. The Lookout searches them with
`search_conversations` like any agent ([saved chats](claudemon-chat-store.md));
it has the tool loaded from the start (`mcp/assistant.rs`).

## Search

Trigram indexes (FTS5) over lowercase text, because the search always found parts
of words (`base` in `databaseURL`). They answer with candidates; the code then
looks for the words itself. A word under three characters, or a query of more
than 64 words, reads the notes in scope instead. Recaps are four rows and have no
index.

## Gone is gone

- `secure_delete`, for the tables and (an option of its own) for FTS5. It is not
  enough: a row that SQLite moved to another page leaves a copy, which a later
  delete does not find (1 in 200 in the test, with SQLite 3.46). So a delete of a shared note also
  rewrites the file (`VACUUM`). `copies_left` remembers that it is due, over a
  crash and a full disk.
- No write-ahead log: `journal_mode = DELETE`, so nothing keeps the old page
  once a change is made. `synchronous = EXTRA`: an answered change is on disk.
- The index keeps no positions.
- The JSON files: see below. What earlier hubs moved aside as damaged
  (`project-memory.json.unreadable-…`) is blanked, and a `.tmp…` file of a write
  they never finished is removed, before the delete counts.

A Lookout note that is forgotten keeps its text as a tombstone, and leaves the
index. Forgetting a note that replaced another brings the earlier one back.

## The JSON files

`project-memory.json`, `lookout-notes.json` and `lookout-memory.json` stay where
they are, as the backup. Each is taken in by one transaction that also stores the
file's digest and the ids in it, so a start that was cut off starts over.

**Going back to an earlier version.** It finds its files as they were at the
update, less the notes forgotten since, and works on with them. It does not see
what was saved since. Of notes the newer version replaced, a shared one is gone
there, and a Lookout one is still shown.

**And forth again.** A file with another digest was written by that earlier hub.
What it added is taken in; what it forgot goes here too, which the ids seen
before tell. If the file was missing for a start, the ids it lacks later are not
taken for forgotten. Nor are they when it holds none of the notes it had
(`made_anew`): the earlier hub found it damaged or missing and began another. So
after someone forgets every one of several notes there and saves others, they are
back here: that looks the same, and losing notes is worse.

- An entry edited there by hand stays as edited, for an earlier hub; this one
  keeps the note it has.
- Easy to get wrong: an id this hub saw in a file and no longer has was deleted
  here. It is never taken in again, also not from an old copy of the file.
- An older copy of the file, put back by hand, does say that the notes saved
  after it were forgotten.
- An entry that cannot be read stays in the file, is counted in `problem`, and is
  taken in once mended.
- What the Lookout remembers is also held in the process, and is not saved
  before its file was taken in: it would take the place of that.
- A damaged file is left as it is, its notes are not there, and
  `memory.list`, `lookout_briefing` and a fresh conversation say so (`problem`). Repaired, it is taken
  in at the next start.
- One that cannot be read, or has an unknown version, puts its notes out of
  reach: calls fail rather than answer with too little, and agents launch with
  their Provider's own memory. It is tried again every ten seconds.

## When the database does not work

- Written by a later version (`user_version`) or damaged: left as it is, and every
  call says why. To start again from the JSON files, move `memory.db` away.
- Only a search index is damaged: it is made again from the notes.
- Cannot be opened now (a full disk, permissions): tried again every ten seconds.
  What the Lookout remembers meanwhile is added once it opens.
- A write that fails changes nothing, and the caller is told. `problem` says it
  too until one succeeds, as it does for a read.
- On a full disk nothing can be forgotten either; the call says so.
- An empty `memory.db` counts as a new one: a start can end right after making it.

## Backups

"Back up now" (`chats.backup`) writes `workspacer-notes-….db` beside the file with
the chats: all of `memory.db`, copied in memory first so nobody waits for a slow
folder, then synced, read back and compared like a backup of chats. In the place of
a lost `memory.db` it works as it is. `chats.importBackup` takes either file and
looks which it is (`shared_notes`).

- What is here stays. A shared note is not added beside one with the same topic
  that is newer or says the same. One that was replaced or forgotten here stays
  so: its id alone is remembered in `file_ids` (`files::gone`). Recaps and requests
  of a backup get only the places that are free.
- Each owner says how it takes one in: `files::Reader::restore`. All of them go in
  one transaction.
- Easy to get wrong: what the Lookout remembers is held in the process too.
  `MemoryDb::restored` tells it to look again before it saves.
- A note that is forgotten later is still in the backups made before.
- Only "Back up now" does this. Chats that expire are backed up without the notes,
  and nothing copies `memory.db` by itself.
- A hub killed while it writes one can leave a `….db.partial` in the folder.

## Verification

```bash
cd services/hub-rs && cargo test --lib -- memory lookout
cargo test --test all -- memory
```

`tests/memory_db.rs` runs the real hub: `kill -9` while it takes the files in and
while agents write, a full disk, and thousands of notes.
