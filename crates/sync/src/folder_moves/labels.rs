//! The moves in an account where the folders are labels (Gmail).
//!
//! The place of a label is in its name, and each label inside has the name of the place too. So
//! the server gets one request for each, and a stop in the middle leaves some of them in the new
//! place and some in the old one. Until such a move ends:
//! - It is the only change of a place, a name or a delete that goes out, and it is never given up
//!   for a server that fails.
//! - When the person wants another place now, the labels first go together to the place that went
//!   out ([`Kind::Detour`]).
//! - A list of the server shows them together ([`gather`]).

use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::AccountId;
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::folder_path::{nest, path_in};

use super::by_path::has_paths;
use super::{FolderMove, Kind, current, in_steps};
use crate::db::State;
use crate::label_deletes::{has_labels, labels_of_deletes, with_name};
use crate::queue::Queue;

impl FolderMove {
    /// This row for a label, or a folder whose id is its path, that goes to `place` now.
    pub(super) fn to(self, place: Option<String>) -> Self {
        let asked = self.clone().request().parent;
        let (kind, parent, back) = if self.sent && asked != place {
            (Kind::Detour, place, asked)
        } else {
            (Kind::Move, place, None)
        };
        Self {
            kind,
            parent,
            back,
            attempts: 0,
            ..self
        }
    }

    /// What the server is asked for: a detour first ends the move that went out.
    pub(super) fn request(self) -> Self {
        match self.kind {
            Kind::Detour => Self {
                kind: Kind::Move,
                parent: self.back,
                back: None,
                ..self
            },
            _ => self,
        }
    }

    /// The server has to do this before it deletes `labels`: it takes a label into one of them or
    /// out of it.
    fn touches(&self, labels: &[String]) -> bool {
        let has = |place: &Option<String>| place.as_ref().is_some_and(|id| labels.contains(id));
        labels.contains(&self.remote_id)
            || has(&self.old_parent)
            || (self.kind == Kind::Detour && has(&self.back))
    }
}

impl Queue {
    /// Whether a delete of `labels` must wait for a move.
    pub(crate) fn move_is_before_delete(
        &self,
        account: AccountId,
        labels: &[String],
    ) -> Result<bool> {
        let moves = self.folder_moves(account)?;
        Ok(moves.iter().any(|row| row.sent || row.touches(labels)))
    }
}

/// Whether the server can have half of a move.
pub(crate) fn is_half(s: &State, account: AccountId) -> Result<bool> {
    Ok(has_labels(s, account)? && s.queue.folder_moves(account)?.iter().any(|row| row.sent))
}

/// The ones of `waiting` that can go out now.
pub(super) fn ready(
    s: &State,
    account: AccountId,
    mut waiting: Vec<FolderMove>,
) -> Result<Vec<FolderMove>> {
    if !in_steps(s, account)? {
        return Ok(waiting);
    }
    if s.queue.folder_rename(account)?.is_some() {
        return Ok(Vec::new());
    }
    if let Some(half) = waiting.iter().position(|row| row.sent) {
        return Ok(vec![waiting.swap_remove(half)]);
    }
    let deletes = labels_of_deletes(s, account)?;
    if deletes.is_empty() {
        return Ok(waiting);
    }
    let folders = s.store.folders(account)?;
    let mut ready = Vec::new();
    for row in waiting {
        let folder = folders.iter().find(|f| f.remote_id == row.remote_id);
        // A deleted label can have the name in the new place still.
        let taken = match folder {
            Some(f) => with_name(s, account, row.parent.as_deref(), &f.name)?.is_some(),
            None => false,
        };
        // That delete would wait for this move too.
        let is_first = || deletes.iter().any(|(_, labels)| row.touches(labels));
        if !taken || is_first() {
            ready.push(row);
        }
    }
    Ok(ready)
}

/// The source gave an error to the first request of `sent`, so nothing has the new place.
pub(super) fn nothing_began(s: &State, account: AccountId, sent: &FolderMove) -> Result<()> {
    let Some(row) = current(&s.queue, account, sent)? else {
        return Ok(());
    };
    if row.parent == row.old_parent {
        return s.queue.end_folder_move(row.id);
    }
    let row = match row.kind {
        Kind::Detour => FolderMove {
            kind: Kind::Move,
            back: None,
            ..row
        },
        _ => row,
    };
    let row = FolderMove { sent: false, ..row };
    s.queue.save_folder_move(account, &row)
}

/// The deletes that waited for `sent`, when the refusal of it is the last word. Each label of them
/// is somewhere else than the person thought when they deleted it.
pub(super) fn deletes_after(s: &State, account: AccountId, sent: &FolderMove) -> Result<Vec<i64>> {
    if !has_labels(s, account)? {
        return Ok(Vec::new());
    }
    let Some(row) = current(&s.queue, account, sent)?.filter(|row| row.parent == sent.parent)
    else {
        return Ok(Vec::new());
    };
    let deletes = labels_of_deletes(s, account)?.into_iter();
    let waited = deletes.filter(|(_, labels)| row.touches(labels));
    Ok(waited.map(|(id, _)| id).collect())
}

/// Puts the labels that are in the new place already back with the others, so that a list shows
/// them together. The source does this too, but not for a move from before a restart.
pub(super) fn gather(s: &State, account: AccountId, list: &mut [RemoteFolder]) -> Result<()> {
    // Where the ids are paths, `renames::keep_places` does it.
    if !is_half(s, account)? || has_paths(s, account)? {
        return Ok(());
    }
    let moves = s.queue.folder_moves(account)?.into_iter();
    for half in moves.filter(|row| row.sent).map(FolderMove::request) {
        let Some(root) = list.iter().find(|f| f.remote_id == half.remote_id) else {
            continue;
        };
        let place = half.parent.as_deref();
        let is_there = place.is_none_or(|id| list.iter().any(|f| f.remote_id == id));
        if root.parent.as_deref() == place || !is_there {
            continue;
        }
        let old = path_in(list, root.parent.as_deref(), &root.name);
        let new = path_in(list, place, &root.name);
        let paths: Vec<String> = list
            .iter()
            .map(|f| path_in(list, f.parent.as_deref(), &f.name))
            .collect();
        let is_label = |f: &RemoteFolder| f.role.is_none() && f.rights.rename;
        for (label, path) in list.iter_mut().zip(paths).filter(|(f, _)| is_label(f)) {
            let inside = path.strip_prefix(&new).filter(|rest| rest.starts_with('/'));
            label.name = inside.map_or_else(|| path.clone(), |rest| format!("{old}{rest}"));
            label.parent = None;
        }
        nest(list.iter_mut().filter(|f| is_label(f)));
    }
    Ok(())
}
