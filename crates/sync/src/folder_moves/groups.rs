//! The delete of a folder on a server that takes no folder into Trash: some IMAP servers, and
//! Proton Bridge. All emails of the folder and of the folders inside go to Trash, and then the
//! empty folders go for good.
//!
//! - It is a row of `folder_moves` like the delete with one move, so the person sees the folder in
//!   Trash at once. It waits as [`Kind::Groups`] until nobody can undo it: an email that is in
//!   Trash does not say which folder it was in.
//! - Then it is [`Kind::Emptying`], and each round asks the server again what is there, so a stop
//!   at any point only repeats the question. The emails go with the jobs of a change of a whole
//!   folder (`whole_folder.rs`), also the ones that are not on this computer. A round waits until
//!   no job names one of the folders.
//! - Only [`delete_folder`](hyperbox_core::contract::source::MailSource::delete_folder) takes a
//!   folder away, and it refuses one with an email or a folder in it: an email that came in the
//!   meantime starts one more round.
//! - Hyperbox asks the person before such a delete ([`way`]). When the server says only at the
//!   first delete that it has no folders in Trash, the folder comes back, and Hyperbox remembers
//!   it for the account.

use std::collections::HashSet;
use std::time::Duration;

use hyperbox_core::contract::model::{
    Account, AccountId, Folder, FolderId, FolderRole, MailBackend,
};
use hyperbox_core::contract::source::{Action, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::{is_inside, not_empty, same};
use hyperbox_providers::{Labels, folder_root};
use rusqlite::params;

use super::{After, FolderMove, Kind, current};
use crate::account::Worker;
use crate::db::State;
use crate::folder_list::Scope;
use crate::jobs::{Job, MAX_ATTEMPTS};
use crate::new_folders::as_remote;
use crate::queue::{Db as _, Queue, json};
use crate::whole_folder::FolderChange;

/// Version 29. The accounts whose server refused a folder in Trash.
pub(crate) const SCHEMA: &str =
    "CREATE TABLE no_folder_in_trash (account INTEGER PRIMARY KEY) WITHOUT ROWID;";

/// For [`Queue::open`]: after a restart nobody can press Undo.
pub(crate) const RELEASE_ALL: &str = "UPDATE folder_moves SET next_at = 0 WHERE kind = 4;";

/// Between two looks at jobs that run.
const PAUSE: Duration = Duration::from_secs(2);

/// What [`crate::Engine::delete_folder`] does with a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteWay {
    /// The folder goes into Trash.
    Move,
    /// The server takes no folder into Trash: the emails go there, and the folder goes for good.
    Groups,
    /// It is a label: it goes for good, and its emails stay.
    Label,
}

/// `refuses`: the account is one of [`crate::Engine::without_folders_in_trash`].
pub fn way(account: &Account, folders: &[Folder], folder: &Folder, refuses: bool) -> DeleteWay {
    if account.semantics.no_folder || Labels::of(account).has(folder) {
        return DeleteWay::Label;
    }
    if !matches!(account.mail.backend, MailBackend::Imap(_)) {
        return DeleteWay::Move;
    }
    let takes_folders = |trash: &Folder| {
        let in_root = |root| trash.remote_id.starts_with(root);
        trash.rights.add_folder && folder_root(account).is_none_or(in_root)
    };
    let trash = folders.iter().find(|f| f.role == Some(FolderRole::Trash));
    if refuses || !trash.is_some_and(takes_folders) {
        DeleteWay::Groups
    } else {
        DeleteWay::Move
    }
}

impl Kind {
    pub(super) fn is_in_groups(self) -> bool {
        matches!(self, Self::Groups | Self::Emptying)
    }

    /// The person deleted the folder.
    pub(super) fn is_delete(self) -> bool {
        self == Self::Trash || self.is_in_groups()
    }
}

impl Queue {
    pub(crate) fn without_folders_in_trash(&self) -> Result<HashSet<AccountId>> {
        self.conn
            .prepare_cached("SELECT account FROM no_folder_in_trash")
            .db()?
            .query_map([], |r| r.get(0).map(AccountId))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()
    }

    /// Whether a job that can still go out names one of the folders: it takes an email out of it
    /// or into it.
    fn has_job_in(&self, account: AccountId, folders: &[String]) -> Result<bool> {
        let mut jobs = self
            .conn
            .prepare_cached(
                "SELECT 1 FROM actions WHERE account = ? AND state != 'failed' AND instr(job, ?)",
            )
            .db()?;
        for folder in folders {
            if jobs.exists(params![account.0, json(folder)?]).db()? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// The server refused a folder in Trash with `error`. Another server than IMAP says it only of
/// this one folder.
pub(super) fn remember(s: &State, account: AccountId, error: &Error) -> Result<()> {
    let stored = crate::local::account(s.store.as_ref(), account)?;
    let is_imap = matches!(stored.mail.backend, MailBackend::Imap(_));
    if !is_imap || !matches!(error, Error::Rejected(_)) || super::trash::is_taken(error) {
        return Ok(());
    }
    s.queue
        .conn
        .execute(
            "INSERT OR IGNORE INTO no_folder_in_trash VALUES (?)",
            [account.0],
        )
        .db()
        .map(drop)
}

/// Why the folder can go to no other place now.
pub(super) fn goes() -> Error {
    Error::Rejected("The emails of this folder go to Trash now.".into())
}

/// Refuses a question about a folder that the person sees in Trash and that the server has in its
/// old place: this delete keeps the emails, and one for good would not.
pub(crate) fn check_not_in_groups(s: &State, account: AccountId, folder: FolderId) -> Result<()> {
    let folders = s.store.folders(account)?;
    let list = as_remote(&folders);
    let rows = s.queue.folder_moves(account)?;
    let goes_with = |f: &Folder| {
        let is_around = |row: &FolderMove| {
            row.kind.is_in_groups() && is_inside(&list, &f.remote_id, &row.remote_id)
        };
        rows.iter().any(is_around)
    };
    match folders.iter().find(|f| f.id == folder) {
        Some(f) if goes_with(f) => Err(goes()),
        _ => Ok(()),
    }
}

/// Whether the job takes an email out of a folder that is being emptied, into Trash.
pub(crate) fn empties(s: &State, account: AccountId, job: &Job) -> Result<bool> {
    let Job::Apply(Action::Move { add, remove, .. }) = job else {
        return Ok(false);
    };
    let rows = s.queue.folder_moves(account)?;
    if rows.iter().all(|row| row.kind != Kind::Emptying) {
        return Ok(false);
    }
    let list = as_remote(&s.store.folders(account)?);
    Ok(rows.iter().any(|row| {
        row.kind == Kind::Emptying
            && add.iter().eq(&row.parent)
            && (remove.iter()).any(|from| is_inside(&list, from, &row.remote_id))
    }))
}

/// Undo is over: the first email can go.
pub(crate) fn release(s: &State, account: AccountId, id: i64) -> Result<()> {
    s.queue
        .conn
        .execute(
            "UPDATE folder_moves SET next_at = 0 WHERE account = ? AND id = ? AND kind = ?",
            params![account.0, id, Kind::Groups as i64],
        )
        .db()
        .map(drop)
}

/// Releases the delete of a folder called `name` in `parent`. `true`: there is one, and the server
/// has the name until it ends.
pub(crate) fn release_name(
    s: &State,
    account: AccountId,
    parent: Option<&str>,
    name: &str,
) -> Result<bool> {
    let rows = s.queue.folder_moves(account)?;
    let is_it = |row: &&FolderMove| {
        row.kind.is_in_groups()
            && row.old_parent.as_deref() == parent
            && row.name.as_deref().is_some_and(|old| same(old, name))
    };
    let Some(row) = rows.iter().find(is_it) else {
        return Ok(false);
    };
    release(s, account, row.id)?;
    Ok(true)
}

/// When the next round is.
pub(crate) fn next_due(s: &State, account: AccountId) -> Result<Option<i64>> {
    let rows = s.queue.folder_moves(account)?;
    let rows = rows.iter().filter(|row| row.kind.is_in_groups());
    Ok(rows.map(|row| row.next_at).min())
}

/// The delete whose round is now. From here on there is no undo.
fn claim(s: &State, account: AccountId, now: i64) -> Result<Option<FolderMove>> {
    let rows = s.queue.folder_moves(account)?.into_iter();
    let due = rows.filter(|row| row.kind.is_in_groups() && row.next_at <= now);
    let Some(row) = due.min_by_key(|row| row.next_at) else {
        return Ok(None);
    };
    let row = FolderMove {
        kind: Kind::Emptying,
        ..row
    };
    s.queue.save_folder_move(account, &row)?;
    Ok(Some(row))
}

/// What a round found.
enum Found {
    /// The server does not have the folder any more.
    Gone,
    /// A job that runs takes emails out of the folders, or into one of them.
    Jobs,
    /// Folders that are not empty, the ones inside first. `less`: this round deleted one.
    Left { folders: Vec<String>, less: bool },
}

impl Worker {
    /// One round of each delete that is due. The caller holds no lock: the change of a whole
    /// folder takes its own.
    pub(crate) async fn delete_in_groups(&self) -> Result<()> {
        let account = self.account;
        loop {
            let now = self.clock.now_ms();
            let claimed = self.db.call(move |s| claim(s, account, now)).await?;
            let Some(row) = claimed else {
                return Ok(());
            };
            let (attempts, error) = match self.round_of_delete(&row).await {
                Ok(Some(attempts)) if attempts < MAX_ATTEMPTS => (attempts, None),
                Ok(Some(_)) => {
                    self.refuse_folder_move(row, not_empty()).await?;
                    continue;
                }
                Ok(None) => {
                    self.end_move(&row).await?;
                    // The list takes the folders out of the store.
                    self.signals.wake.notify_one();
                    continue;
                }
                Err(error) => (row.attempts, Some(error)),
            };
            let (attempts, next_at) = match error {
                None => {
                    let pause = i64::try_from(PAUSE.as_millis()).unwrap_or(i64::MAX);
                    (attempts, self.clock.now_ms().saturating_add(pause))
                }
                Some(error) => match self.after(attempts, error)? {
                    (After::Again { attempts, next_at }, error) => {
                        log::warn!(
                            "account {}: the delete of a folder waits: {error}",
                            account.0
                        );
                        (attempts, next_at)
                    }
                    (After::Gone | After::Refused, error) => {
                        self.refuse_folder_move(row, error).await?;
                        continue;
                    }
                },
            };
            let save = move |s: &mut State| match current(&s.queue, account, &row)? {
                Some(now) => s.queue.save_folder_move(
                    account,
                    &FolderMove {
                        attempts,
                        next_at,
                        ..now
                    },
                ),
                None => Ok(()),
            };
            self.db.call(save).await?;
        }
    }

    /// Gives the rounds since the last one that deleted a folder, or `None` when all is done.
    async fn round_of_delete(&self, row: &FolderMove) -> Result<Option<u32>> {
        let (folders, less) = match self.delete_empty_ones(row).await? {
            Found::Gone => return Ok(None),
            Found::Jobs => return Ok(Some(row.attempts)),
            Found::Left { folders, less } => (folders, less),
        };
        let attempts = if less { 1 } else { row.attempts + 1 };
        if attempts >= MAX_ATTEMPTS {
            // It ends here, so no more emails go.
            return Ok(Some(attempts));
        }
        let account = self.account;
        for remote_id in folders {
            let id = self.db.call(move |s| {
                let mut stored = s.store.folders(account)?.into_iter();
                Ok(stored.find(|f| f.remote_id == remote_id).map(|f| f.id))
            });
            let Some(id) = id.await? else {
                // Another device made it a moment ago: the next list brings it.
                self.signals.wake.notify_one();
                continue;
            };
            let (changed, _) = match self
                .change_folder(id, Scope::All, FolderChange::Empty)
                .await
            {
                // Another device deleted it since: the next round looks again.
                Err(Error::NotFound(_)) => continue,
                changed => changed?,
            };
            if let Some(undo) = changed.undo {
                self.db
                    .call(move |s| s.queue.forget_folder_change(undo))
                    .await?;
            }
        }
        Ok(Some(attempts))
    }

    /// Deletes each folder that the server has nothing in, from the inside out. No change and no
    /// read of this account runs beside it, and the folders have their places on the server: one
    /// that the person took out of the deleted folder is not inside it.
    async fn delete_empty_ones(&self, row: &FolderMove) -> Result<Found> {
        let (account, id) = (self.account, row.id);
        let _reads = self.signals.reads.clone().lock_owned().await;
        self.sure_of_paths().await?;
        self.finish_folder_moves().await?;
        let _changes = self.changes_too().await;
        let _turn = self.move_turn.lock().await;

        let list = self.source.folders().await?;
        // A rename can have changed its id since the claim.
        let rows = self.db.call(move |s| s.queue.folder_moves(account)).await?;
        let Some(row) = rows.into_iter().find(|now| now.id == id) else {
            return Ok(Found::Gone);
        };
        let inside = from_the_inside(&list, &row.remote_id);
        if inside.is_empty() {
            return Ok(Found::Gone);
        }
        let names: Vec<String> = inside.iter().map(|f| f.remote_id.clone()).collect();
        let waits = self
            .db
            .call(move |s| s.queue.has_job_in(account, &names))
            .await?;
        if waits {
            return Ok(Found::Jobs);
        }
        let mut left: Vec<&RemoteFolder> = Vec::new();
        for folder in &inside {
            let has_folder = |f: &&RemoteFolder| f.parent.as_ref() == Some(&folder.remote_id);
            if left.iter().any(has_folder) {
                left.push(folder);
                continue;
            }
            match self.source.delete_folder(&folder.remote_id).await {
                Ok(()) | Err(Error::NotFound(_)) => {}
                Err(error) if error == not_empty() => left.push(folder),
                Err(error) => return Err(error),
            }
        }
        if left.is_empty() {
            return Ok(Found::Gone);
        }
        let less = left.len() < inside.len();
        let folders = left.iter().filter(|f| f.holds_mail);
        Ok(Found::Left {
            folders: folders.map(|f| f.remote_id.clone()).collect(),
            less,
        })
    }
}

/// The folder and the ones inside it, the deepest first.
fn from_the_inside<'a>(list: &'a [RemoteFolder], root: &str) -> Vec<&'a RemoteFolder> {
    let depth = |f: &RemoteFolder| {
        let around = |above: &&RemoteFolder| is_inside(list, &f.remote_id, &above.remote_id);
        list.iter().filter(around).count()
    };
    let inside = list.iter().filter(|f| is_inside(list, &f.remote_id, root));
    let mut inside: Vec<(usize, &RemoteFolder)> = inside.map(|f| (depth(f), f)).collect();
    inside.sort_by_key(|(depth, _)| std::cmp::Reverse(*depth));
    inside.into_iter().map(|(_, f)| f).collect()
}
