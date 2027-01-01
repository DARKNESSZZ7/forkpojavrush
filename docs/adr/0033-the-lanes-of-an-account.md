# 0033: The lanes of an account

Date: 2027-01-01. Status: accepted.

## Context
A person moves 50,000 emails. New mail, a folder that they open and the search must work as usual while the move goes on. One worker did the reads and the changes of an account in turns (ADR 0006, "A large change and the sync take turns"), so each page waited for the group of changes before it.

## Decision
- **An account has three lanes.** Each lane is a task that does one thing at a time:
  - **Outbox** (`crates/sync/src/outbox_lane.rs`): the emails to send.
  - **Read** (`account.rs`, `syncing.rs`): the folder list, the pages of a sync, older pages, an opened folder, the search. Also the copies of drafts on the server: see "Both locks".
  - **Changes** (`change_lane.rs`): the queue, the hidden folders and the moves of folders.
- **Read and Changes run together only when the source can do it.** `Worker::two_lanes` is the one place that says so, from two capabilities and not from the name of a provider:
  - `object_ids`: a move gives no message a new id. Else a read between the move and the end of its job has an id that nothing links to the message, and the app shows it two times.
  - `DeltaKind::History`: the server tells from a log what changed, so the next sync has each change that a read missed. A source that compares folders keeps a wrong answer.
- So the Gmail API, Outlook and JMAP have two lanes. **IMAP has one lane, also for Gmail**: there the round of ADR 0006 stays. An account has one lane until its source said what it can do.
- **Two locks**: `Signals::reads` and `Signals::changes`. Work that needs both takes `reads` first. With one lane, a slice of the queue holds `reads`.
- **Each lane has its own back-off.** What only the person can correct (the sign-in, a blocked account) stops both lanes. A good answer after a failure starts the other lane again. Only the Read lane asks for the keyring.
- **The state of the account** is the worst of the two lanes, so a failed change shows while the sync works.

### Both locks
Nothing else of the account runs during these:
- **The count of the emails that a delete of a whole folder takes.**
- **A change of a whole folder and its Undo**, from the list until the jobs are in the queue. A job that ends between the list and the plan is in neither of them.
- **The copy of a draft.** The server gives it a new id, and a page with that id must not come before the id is saved.
- **The end of the account's tasks**, when the person removes the account.

### An answer and a change that cross
A read can begin before a change and end after it. Each place that saves an answer:

| Place | What keeps it right |
| --- | --- |
| An answer from before the change | The ended changes go on top of it (`finished.rs`), then the jobs that wait. The next sync asks the server for each message that they covered. |
| A change that failed meanwhile | Its job is gone and the message is as the server had it. The message is asked for again. |
| The cursor of a page | It is saved with the page. What the page misses is in the log after it. |
| A full sync that starts during a page | The page is saved, its cursor is not: the full sync begins at its first page. |
| The end of a full sync removes what no page named | Not a message with a job, or with a change that ended since the first page. A message with a job is asked for at the end: the server can say "not found" to the job, and no later sync names that message. |
| A cursor that expired | The full sync starts under `reads`. The queue stays as it is. |
| Folders that are gone (`departed`) | A message goes only when it is in no folder here and no job waits for it. |
| Old mail in Trash and Spam (`leftovers`) | Only for IMAP: one lane. |
| A page of the search, an older page, an opened folder | The same save as a page of the sync, with the last change before the request. |
| A folder list and a hidden folder | The hides that ended since the request go on top of the list (`DoneHides`), then the ones that wait. |
| A folder list and a rename of a folder | The folder keeps its id (ADR 0006), so a rename needs no lock. A rename that waits is tried once in each round of the Read lane, before the list, and the store keeps the names until it ends (`renames.rs`). |
| A folder list and a move of a folder | The moves that ended go on top of the list (`DoneMoves`), then the ones that wait. Two minutes count from the request of the list, not from its answer. Only one task at a time sends the moves (`move_turn`), and a rename waits for them. A folder that gets a new id with its move is read again. |
| A folder list and a delete of a folder | In Trash: as a move, with the name too. A deleted label (Gmail): the lists and the pages lose it until the app closes, and the ids of labels that came back with Undo are corrected (`label_deletes.rs`). One task at a time sends the deletes and the moves (`move_turn`). |
| The list of a whole folder | Both locks. |
| The progress of a large change | One lane at a time, from the read of the numbers to the last event (`progress.rs`). |
| A blocked account, or a refused sign-in | Both lanes wait. The jobs stay in the queue. |
| The account is removed, or the app closes | The requests are dropped and both locks are taken, so no save comes later. |
| The app stops in the middle of a change | The job is still in the queue and goes again. The change is safe two times. |

### The rate
- All lanes and the calendar share one limiter for each account or mailbox. Sync and Bulk share the units in equal parts when both wait (ADR 0006), and a request of the person goes first.
- **Outlook takes 4 requests of a mailbox at once**, for mail and calendar together (`MailboxLimit`).
- **A "slow down" holds all lanes** for the time of the server. A request that waited for a free place looks at the hold again before it goes out.

### The log of our own changes
The sync after a large move reads the log of that move first, and new mail is behind it.
- **Outlook** names each message that left a folder, and one request for each message said where it went. For a move of this computer the answer is known (`crates/graph/src/mail/own_moves.rs`): no request. When another device moves the message on, the delta of the folder in between says so. Only if that delta does not name a message that came and left between two syncs, and the message is deleted for good, it stays here until the next full sync.
- **JMAP** gives at least 250 changes in one answer: most of them are only flags and mailboxes.

## Why not
- **Two lanes for IMAP.** A move over IMAP gives new ids, and a connection has one selected folder.
- **More than one read at a time.** An older answer could then replace a newer one. Two lanes need only the order of a read and a change, which the clock of `finished` has.

## Checks
- `crates/sync/tests/whole_folder/model.rs`: random changes, Undo, lost answers, refusals, restarts and expired cursors during a sync that never stops, for the three providers, against a model. `HB_LANE_SEEDS=0..500` runs more than the default.
- `crates/sync/tests/lanes_wire.rs`: the real clients on fake servers. `HB_LANE_EMAILS=5000` runs a large one.
- `crates/sync/tests/lanes.rs`: which source has two lanes, and a stop in the middle.
