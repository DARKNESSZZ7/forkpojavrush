//! "Delete forever" of a folder inside Trash, with its emails and the folders in it.
//!
//! What each part does:
//! - The question ([`Worker::folder_contents`]) reads the folders and the emails from the server.
//!   It keeps the ids: only what the person heard of goes.
//! - The answer ([`Worker::delete_folder_forever`]) reads them again, writes a row, and deletes the
//!   emails as one large change (`progress.rs`). The app shows none of the folders while the row is
//!   here ([`being_deleted`]).
//! - When each email has its answer, the folders go one by one, from the inside out
//!   ([`Worker::send_folder_removals`]). Right before each one, the list of the server says if the
//!   folder is still in Trash, and the source looks if it is empty.
//! - An email that came meanwhile, a new folder inside, or another device that moved the folder out
//!   of Trash ends the row, and the folders that are left are shown again. Nothing else goes.
//!
//! A restart goes on with the row. The server can have done a request whose answer was lost: a
//! folder that is gone is done.

use std::collections::hash_map::Entry;
use std::time::Duration;

use hyperbox_core::bins::Bins;
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::new_folder::{deletable, is_inside};
use tokio::time::Instant;

use super::*;
use crate::Event;
use crate::folder_moves::{After, check_not_in_groups};
use crate::new_folders::as_remote;

/// Version 28. `folders`: the `remote_id`s, the one that the person deleted first. `change`: the
/// large change that deletes the emails; NULL when there were none.
pub(crate) const SCHEMA_28: &str = "CREATE TABLE folder_removals (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account INTEGER NOT NULL,
    folders TEXT NOT NULL,
    change INTEGER,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_at INTEGER NOT NULL DEFAULT 0
);";

/// A list that has a deleted folder after this time says that it is there again.
const SETTLED: Duration = Duration::from_secs(2 * 60);

/// What is in a Folder inside Trash: the person says yes to exactly this
/// ([`crate::Engine::delete_folder_forever`]).
#[derive(Debug, Clone)]
pub struct FolderContents {
    pub folder: FolderId,
    /// With the Folder itself.
    pub folders: usize,
    /// The ones that are gone then. An email that is in another Folder too stays there.
    pub emails: usize,
    seen: Arc<Seen>,
}

#[derive(Debug)]
struct Seen {
    folders: HashSet<String>,
    emails: HashSet<String>,
}

/// An email of the Folders, as the person sees it now.
struct Mail {
    meta: MessageMeta,
    /// `None`: the store has it.
    on_server: Option<Vec<FolderId>>,
}

struct Tree {
    mailbox: Mailbox,
    /// The one of the person first.
    folders: Vec<Folder>,
    /// The ones of the inner Folders first.
    emails: Vec<Mail>,
}

/// How an email leaves the Folders.
struct Leaves {
    /// Out of these, as a move: the source cannot know which one of several Folders a delete means.
    moved: Vec<FolderId>,
    deleted: bool,
}

struct Removal {
    id: i64,
    folders: Vec<String>,
    change: Option<i64>,
    attempts: u32,
    next_at: i64,
}

/// The Folders that the server deleted in this run, which a late list can still have.
#[derive(Default)]
pub(crate) struct Removed(Vec<(AccountId, Instant, String)>);

/// What a list of the server says about a removal.
#[derive(Debug, PartialEq, Eq)]
enum Next<'a> {
    Gone,
    /// It is not in Trash any more, or has a Folder that the person did not hear of.
    Stays,
    /// This Folder has none inside.
    Delete(&'a RemoteFolder),
}

impl<'a> Next<'a> {
    fn of(list: &'a [RemoteFolder], folders: &[String]) -> Self {
        let root = &folders[0];
        if list.iter().all(|f| f.remote_id != *root) {
            return Self::Gone;
        }
        let inside = || list.iter().filter(|f| is_inside(list, &f.remote_id, root));
        let known = |f: &RemoteFolder| folders.contains(&f.remote_id);
        if !Bins::of(list).is_in_trash(root) || !inside().all(known) {
            return Self::Stays;
        }
        let has_none = |f: &&RemoteFolder| {
            let parent = Some(&f.remote_id);
            list.iter().all(|child| child.parent.as_ref() != parent)
        };
        inside().find(has_none).map_or(Self::Stays, Self::Delete)
    }
}

impl Tree {
    /// The Folder and the ones inside it, when all of them can go for good.
    fn folders(mailbox: &Mailbox, root: FolderId) -> Result<Vec<Folder>> {
        let list = as_remote(&mailbox.folders);
        let found = mailbox.folders.iter().find(|f| f.id == root);
        let root = found
            .ok_or_else(|| Error::NotFound("The folder is not there any more.".into()))?
            .remote_id
            .as_str();
        deletable(&list, root)?;
        if !Bins::of(&list).is_in_trash(root) {
            return Err(Error::Rejected("This folder is not in Trash.".into()));
        }
        let inside = (mailbox.folders.iter()).filter(|f| is_inside(&list, &f.remote_id, root));
        let mut folders: Vec<Folder> = inside.cloned().collect();
        if folders.iter().any(|f| !f.rights.delete) {
            return Err(Error::Rejected(
                "A folder inside it cannot be deleted.".into(),
            ));
        }
        folders.sort_by_cached_key(|f| depth(&list, &f.remote_id));
        Ok(folders)
    }

    fn leaves(&self, m: &MessageMeta) -> Leaves {
        let ours = |id: &FolderId| self.folders.iter().any(|f| f.id == *id);
        let mut moved: Vec<FolderId> = m.folders.iter().copied().filter(ours).collect();
        // In each other account an email has one Folder, or its id names the copy.
        if !self.mailbox.keeps_folders() {
            moved.clear();
            return Leaves {
                moved,
                deleted: true,
            };
        }
        let own = local::own_folders(m, &self.mailbox.folders, self.mailbox.labels());
        let deleted = own.iter().all(|f| ours(&f.id));
        if deleted {
            moved.truncate(moved.len().saturating_sub(1));
        }
        Leaves { moved, deleted }
    }

    fn contents(&self) -> FolderContents {
        let ids = self.emails.iter().map(|m| m.meta.remote_id.clone());
        let gone = self.emails.iter().filter(|m| self.leaves(&m.meta).deleted);
        FolderContents {
            folder: self.folders[0].id,
            folders: self.folders.len(),
            emails: gone.count(),
            seen: Arc::new(Seen {
                folders: self.folders.iter().map(|f| f.remote_id.clone()).collect(),
                emails: ids.collect(),
            }),
        }
    }
}

fn depth(list: &[RemoteFolder], id: &str) -> usize {
    (list.iter())
        .filter(|around| is_inside(list, id, &around.remote_id))
        .count()
}

impl Queue {
    fn folder_removals(&self, account: AccountId) -> Result<Vec<Removal>> {
        self.conn
            .prepare_cached(
                "SELECT id, folders, change, attempts, next_at FROM folder_removals
                 WHERE account = ? ORDER BY id",
            )
            .db()?
            .query_map([account.0], |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, String>(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ))
            })
            .db()?
            .map(|row| {
                let (id, folders, change, attempts, next_at) = row.db()?;
                Ok(Removal {
                    id,
                    folders: parse(&folders)?,
                    change,
                    attempts,
                    next_at,
                })
            })
            .collect()
    }

    fn add_folder_removal(
        &self,
        account: AccountId,
        folders: &[&str],
        change: Option<i64>,
    ) -> Result<i64> {
        self.conn
            .execute(
                "INSERT INTO folder_removals (account, folders, change) VALUES (?, ?, ?)",
                params![account.0, json(&folders)?, change],
            )
            .db()?;
        Ok(self.conn.last_insert_rowid())
    }

    fn end_folder_removal(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM folder_removals WHERE id = ?", [id])
            .db()
            .map(drop)
    }

    /// Whether the server does not have everything yet that the person did before: the emails of
    /// the removal, and each change that names one of its Folders. A change that failed for good
    /// does not count: its email is then in the Folder, which stays for it.
    fn folder_removal_waits(&self, account: AccountId, row: &Removal) -> Result<bool> {
        if self.folder_rename(account)?.is_some() {
            return Ok(true);
        }
        let has = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> Result<bool> {
            self.conn.prepare_cached(sql).db()?.exists(params).db()
        };
        if let Some(change) = row.change
            && has(
                "SELECT 1 FROM actions WHERE change = ? AND state <> 'failed'",
                &[&change],
            )?
        {
            return Ok(true);
        }
        for folder in &row.folders {
            let name = json(folder)?;
            let waits = has(
                "SELECT 1 FROM actions WHERE account = ? AND state <> 'failed' AND instr(job, ?)",
                &[&account.0, &name],
            )? || has(
                "SELECT 1 FROM hidden_changes WHERE account = ? AND remote_id = ?",
                &[&account.0, folder],
            )? || has(
                "SELECT 1 FROM folder_moves WHERE account = ? AND ? IN (remote_id, parent)",
                &[&account.0, folder],
            )?;
            if waits {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn ready_folder_removals(&self, account: AccountId) -> Result<Vec<Removal>> {
        let mut ready = Vec::new();
        for row in self.folder_removals(account)? {
            if !self.folder_removal_waits(account, &row)? {
                ready.push(row);
            }
        }
        Ok(ready)
    }
}

/// When the next folder may go out.
pub(crate) fn next_due(queue: &Queue, account: AccountId) -> Result<Option<i64>> {
    let ready = queue.ready_folder_removals(account)?;
    Ok(ready.iter().map(|row| row.next_at).min())
}

/// The Folders of the account that the person deleted for good and that the store still has.
pub(crate) fn being_deleted(s: &State, account: AccountId) -> Result<HashSet<FolderId>> {
    let rows = s.queue.folder_removals(account)?;
    if rows.is_empty() {
        return Ok(HashSet::new());
    }
    let names: HashSet<&String> = rows.iter().flat_map(|row| &row.folders).collect();
    let folders = s.store.folders(account)?;
    let gone = folders.iter().filter(|f| names.contains(&f.remote_id));
    Ok(gone.map(|f| f.id).collect())
}

/// Refuses a change of a Folder that the person deleted for good.
pub(crate) fn check_not_deleted(s: &State, account: AccountId, folder: FolderId) -> Result<()> {
    if being_deleted(s, account)?.contains(&folder) {
        return Err(Error::Rejected(
            "Hyperbox is deleting this folder forever.".into(),
        ));
    }
    Ok(())
}

/// Takes the Folders that are gone out of a list that the server made before.
pub(crate) fn take_out(
    queue: &mut Queue,
    account: AccountId,
    now: Instant,
    list: &mut Vec<RemoteFolder>,
) {
    let Removed(removed) = &mut queue.removed;
    removed.retain(|(_, at, _)| now.saturating_duration_since(*at) < SETTLED);
    list.retain(|f| {
        let is_it =
            |(of, _, id): &(AccountId, Instant, String)| *of == account && *id == f.remote_id;
        !removed.iter().any(is_it)
    });
}

/// Writes the removal, then the jobs of its emails. Cut off in between, the Folder is not empty at
/// the end, and stays.
fn save(s: &mut State, account: AccountId, tree: &Tree, since: Timestamp) -> Result<()> {
    let State { store, queue } = s;
    let names: Vec<&str> = tree.folders.iter().map(|f| &*f.remote_id).collect();
    let root = tree.folders[0].id;
    let change = match tree.emails.is_empty() {
        true => None,
        false => {
            let all = FolderChange::DeleteForever;
            let id = progress::start(&queue.conn, account, root, all, since, None)?;
            Some(id)
        }
    };
    let saved = queue
        .add_folder_removal(account, &names, change.map(|c| c.id))
        .and_then(|row| {
            let deleted = match change {
                Some(change) => delete_emails(queue, store.as_mut(), account, tree, change.id),
                None => Ok(()),
            };
            if deleted.is_err() {
                queue.end_folder_removal(row)?;
            }
            deleted
        });
    if let (Err(_), Some(change)) = (&saved, change) {
        progress::drop_change(&queue.conn, change)?;
    }
    saved
}

fn delete_emails(
    queue: &mut Queue,
    store: &mut dyn Store,
    account: AccountId,
    tree: &Tree,
    change: i64,
) -> Result<()> {
    let (mut moves, mut stored, mut absent) = (Vec::new(), Vec::new(), Vec::new());
    for mail in &tree.emails {
        let m = &mail.meta;
        let Leaves { moved, deleted } = tree.leaves(m);
        if !moved.is_empty() {
            let from = tree.folders.iter().filter(|f| moved.contains(&f.id));
            let step = local::step(m, &[], &from.collect::<Vec<_>>());
            // The person changed it since the list.
            if mail.on_server.is_none() && !step.fits(store, account)? {
                continue;
            }
            let intent = match &mail.on_server {
                Some(folders) => step.intent.absent(folders.clone()),
                None => step.intent,
            };
            // Each email counts once.
            let intent = if deleted {
                intent
            } else {
                intent.of_change(change)
            };
            moves.push((m.remote_id.clone(), intent));
        }
        if !deleted {
            continue;
        }
        match &mail.on_server {
            None => stored.push(m.id),
            Some(folders) => {
                let left = folders.iter().filter(|f| !moved.contains(f));
                let action = Action::Delete {
                    remote_id: m.remote_id.clone(),
                };
                let intent = Intent::of_server(action, left.copied().collect());
                absent.push((account, m.remote_id.clone(), intent.of_change(change)));
            }
        }
    }
    if !moves.is_empty() {
        let (_, refused) = queue.write_edits(store, BTreeMap::from([(account, moves)]))?;
        refused.map_or(Ok(()), Err)?;
    }
    let deleted = queue.delete_forever(store, &stored, &absent, Some(change))?;
    deleted.error.map_or(Ok(()), Err)
}

/// The server does not have the Folders any more.
fn finish(s: &mut State, account: AccountId, row: &Removal) -> Result<()> {
    let before = s.store.folders(account)?;
    let mut list = as_remote(&before);
    list.retain(|f| !row.folders.contains(&f.remote_id));
    for folder in &mut list {
        // Another device moved it out, and the next list says where it is.
        folder.parent.take_if(|p| row.folders.contains(p));
    }
    crate::departed::note(s, account, &before, &list)?;
    s.store.set_folders(account, &list)?;
    // Where the id is the path, the next folder with the same name has it too.
    if !crate::folder_moves::has_paths(s, account)? {
        remember_gone(&mut s.queue, account, row);
    }
    s.queue.end_folder_removal(row.id)
}

fn remember_gone(queue: &mut Queue, account: AccountId, row: &Removal) {
    let now = Instant::now();
    let gone = row.folders.iter().map(|id| (account, now, id.clone()));
    queue.removed.0.extend(gone);
}

impl Worker {
    async fn tree(&self, folder: FolderId) -> Result<Tree> {
        let account = self.account;
        self.reachable("Sign in to refresh this folder.")?;
        let check = move |s: &mut State| check_not_in_groups(s, account, folder);
        self.db.call(check).await?;
        // The server deletes an email only while its Folder is in Trash there.
        self.finish_folder_moves().await?;
        self.refresh_folders().await?;
        let mailbox = self.db.read(move |s| Mailbox::of(s, account)).await?;
        let folders = Tree::folders(&mailbox, folder)?;

        let mut emails: Vec<Mail> = Vec::new();
        let mut places: HashMap<String, usize> = HashMap::new();
        for from in folders.iter().rev().filter(|f| f.holds_mail) {
            let rules = Arc::new(Rules {
                mailbox: mailbox.clone(),
                from: from.clone(),
                unread_only: false,
                act: Act::Delete,
            });
            let (stored, others, facts) = self.seen(&rules, false).await?;
            let rule = Arc::clone(&rules);
            let mail = move |_, m: &MessageMeta| {
                rule.takes(m).then(|| Mail {
                    meta: m.clone(),
                    on_server: None,
                })
            };
            let mut found = self.each_stored(stored, mail).await?;
            let rule = Arc::clone(&rules);
            let mail = move |m: &MessageMeta, on_server| {
                rule.takes(m).then(|| Mail {
                    meta: m.clone(),
                    on_server: Some(on_server),
                })
            };
            found.extend(self.each_absent(others, facts, rules, mail).await?);
            for mail in found {
                match places.entry(mail.meta.remote_id.clone()) {
                    Entry::Vacant(new) => {
                        new.insert(emails.len());
                        emails.push(mail);
                    }
                    Entry::Occupied(known) => emails[*known.get()].is_also_in(&mail),
                }
            }
        }
        if mailbox.keeps_folders() && emails.iter().any(|m| m.on_server.is_some()) {
            self.look_in_other_bins(&mailbox, &folders, &mut emails)
                .await?;
        }
        Ok(Tree {
            mailbox,
            folders,
            emails,
        })
    }

    /// A delete would take an email out of Trash, of Spam or of another Folder inside Trash, and
    /// not out of these `folders`. The store does not know where the absent ones are.
    async fn look_in_other_bins(
        &self,
        mailbox: &Mailbox,
        folders: &[Folder],
        emails: &mut [Mail],
    ) -> Result<()> {
        let places = mailbox.places();
        let other = |f: &&Folder| {
            f.holds_mail && places.is_bin(f) && !folders.iter().any(|ours| ours.id == f.id)
        };
        for bin in mailbox.folders.iter().filter(other) {
            let ids: HashSet<String> = self.list(bin, false).await?.into_iter().collect();
            for mail in emails
                .iter_mut()
                .filter(|m| ids.contains(&m.meta.remote_id))
            {
                mail.is_in(&[bin.id]);
            }
        }
        Ok(())
    }

    /// [`crate::Engine::folder_contents`].
    pub(crate) async fn folder_contents(&self, folder: FolderId) -> Result<FolderContents> {
        // An email that a job deletes between the list and the store is in neither.
        let _reads = self.foreground_gate().await?;
        let _changes = self.changes_too().await;
        Ok(self.tree(folder).await?.contents())
    }

    /// [`crate::Engine::delete_folder_forever`].
    pub(crate) async fn delete_folder_forever(&self, contents: &FolderContents) -> Result<()> {
        let account = self.account;
        let _reads = self.foreground_gate().await?;
        let _changes = self.changes_too().await;
        let mut tree = self.tree(contents.folder).await?;
        let Seen { folders, emails } = &*contents.seen;
        if tree.folders.iter().any(|f| !folders.contains(&f.remote_id)) {
            return Err(Error::Rejected(
                "This folder has a new folder in it.".into(),
            ));
        }
        tree.emails.retain(|m| emails.contains(&m.meta.remote_id));
        let since = self.clock.now_ms() / 1000;
        self.db
            .call(move |s| {
                check_not_deleted(s, account, tree.folders[0].id)?;
                save(s, account, &tree, since)
            })
            .await?;
        self.publish().await;
        Ok(())
    }

    /// Deletes the folders whose emails are gone. A server that fails makes them wait, and is no
    /// error of the account: the mail goes on.
    pub(crate) async fn send_folder_removals(&self) -> Result<()> {
        let (account, now) = (self.account, self.clock.now_ms());
        let due = move |s: &mut State| {
            let mut ready = s.queue.ready_folder_removals(account)?;
            ready.retain(|row| row.next_at <= now);
            Ok(ready)
        };
        for row in self.db.call(due).await? {
            let refusal = match self.remove(&row).await {
                Ok(true) => {
                    self.db.call(move |s| finish(s, account, &row)).await?;
                    self.emit(Event::ThreadsChanged { account });
                    if self.paths.is_some() {
                        // `finish` does not guard against a late list there: the next one is right.
                        self.signals.wake.notify_one();
                    }
                    continue;
                }
                Ok(false) => None,
                Err(error) => {
                    // Another device deletes the same folders: the next list says it.
                    let error = match error {
                        Error::NotFound(message) => Error::Server {
                            message,
                            retry_after: None,
                        },
                        error => error,
                    };
                    match self.after(row.attempts, error)? {
                        (After::Again { attempts, next_at }, error) => {
                            log::warn!(
                                "account {}: the delete of a folder waits: {error}",
                                account.0
                            );
                            self.db
                                .call(move |s| {
                                    s.queue.retry_folder_removal(row.id, attempts, next_at)
                                })
                                .await?;
                            continue;
                        }
                        (After::Gone | After::Refused, error) => Some(error),
                    }
                }
            };
            self.stop_removal(row, refusal).await?;
        }
        Ok(())
    }

    /// `false`: the folders that are left stay.
    async fn remove(&self, row: &Removal) -> Result<bool> {
        let _turn = self.move_turn.lock().await;
        let mut list = self.source.folders().await?;
        // All of them before the first one goes: an email that came keeps the whole folder.
        if let Next::Delete(_) = Next::of(&list, &row.folders) {
            let ours = |f: &&RemoteFolder| f.holds_mail && row.folders.contains(&f.remote_id);
            for folder in list.iter().filter(ours) {
                let emails = self.source.folder_ids(&folder.remote_id, false).await?;
                if !emails.is_empty() {
                    return Ok(false);
                }
            }
        }
        let mut gone: HashSet<String> = HashSet::new();
        loop {
            // A late list can still have them.
            list.retain(|f| !gone.contains(&f.remote_id));
            let id = match Next::of(&list, &row.folders) {
                Next::Gone => return Ok(true),
                Next::Stays => return Ok(false),
                Next::Delete(folder) => folder.remote_id.clone(),
            };
            self.source.delete_folder(&id).await?;
            if id == row.folders[0] {
                return Ok(true);
            }
            gone.insert(id);
            list = self.source.folders().await?;
        }
    }

    /// The folders that are left are shown again.
    async fn stop_removal(&self, row: Removal, refusal: Option<Error>) -> Result<()> {
        let account = self.account;
        let refused = refusal.is_some();
        match refusal {
            Some(error) => log::warn!(
                "account {}: the server refused to delete a folder: {error}",
                account.0
            ),
            None => log::info!("account {}: a folder in Trash stays", account.0),
        }
        let root = self
            .db
            .call(move |s| {
                s.queue.end_folder_removal(row.id)?;
                let folders = s.store.folders(account)?;
                Ok(folders.into_iter().find(|f| f.remote_id == row.folders[0]))
            })
            .await?;
        self.emit(Event::ThreadsChanged { account });
        if let Some(folder) = root {
            self.emit(Event::FolderStays {
                account,
                folder: folder.id,
                name: folder.name,
                refused,
            });
        }
        // Another device can have changed them.
        self.signals.wake.notify_one();
        Ok(())
    }
}

impl Mail {
    fn is_in(&mut self, folders: &[FolderId]) {
        let known = [Some(&mut self.meta.folders), self.on_server.as_mut()];
        for list in known.into_iter().flatten() {
            let new = folders.iter().filter(|f| !list.contains(f));
            let new: Vec<FolderId> = new.copied().collect();
            list.extend(new);
        }
    }

    /// The list of another Folder has it too.
    fn is_also_in(&mut self, other: &Mail) {
        self.is_in(&other.meta.folders);
    }
}

impl Queue {
    fn retry_folder_removal(&self, id: i64, attempts: u32, next_at: i64) -> Result<()> {
        self.conn
            .execute(
                "UPDATE folder_removals SET attempts = ?, next_at = ? WHERE id = ?",
                params![attempts, next_at, id],
            )
            .db()
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(id: &str, parent: Option<&str>) -> RemoteFolder {
        let role = (id == "trash").then_some(FolderRole::Trash);
        RemoteFolder {
            parent: parent.map(str::to_owned),
            ..RemoteFolder::new(id, id, role)
        }
    }

    fn list() -> Vec<RemoteFolder> {
        vec![
            folder("trash", None),
            folder("old", Some("trash")),
            folder("june", Some("old")),
            folder("week", Some("june")),
            folder("more", Some("trash")),
        ]
    }

    #[test]
    fn the_folders_go_from_the_inside_out_while_they_are_in_trash() {
        let ours = ["old", "june", "week"].map(str::to_owned);
        let mut list = list();
        for id in ["week", "june", "old"] {
            assert_eq!(
                Next::of(&list, &ours),
                Next::Delete(&folder(id, parent(id)))
            );
            list.retain(|f| f.remote_id != id);
        }
        assert_eq!(Next::of(&list, &ours), Next::Gone);
    }

    fn parent(id: &str) -> Option<&'static str> {
        match id {
            "week" => Some("june"),
            "june" => Some("old"),
            _ => Some("trash"),
        }
    }

    #[test]
    fn a_folder_out_of_trash_or_with_a_new_one_inside_stays() {
        let ours = ["old", "june", "week"].map(str::to_owned);
        let mut moved = list();
        moved[1].parent = None;
        assert_eq!(Next::of(&moved, &ours), Next::Stays);
        let mut more = list();
        more.push(folder("new", Some("week")));
        assert_eq!(Next::of(&more, &ours), Next::Stays);
        // One that left it is not ours any more.
        let mut out = list();
        out[2].parent = None;
        assert_eq!(
            Next::of(&out, &ours),
            Next::Delete(&folder("old", Some("trash")))
        );
    }
}
