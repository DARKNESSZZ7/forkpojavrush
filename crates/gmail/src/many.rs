//! The changes of [`MailSource::apply_all`](hyperbox_core::contract::source::MailSource::apply_all):
//! one `messages.batchModify` for up to 1,000 Messages with the same change.
//!
//! Google's page does not say what `batchModify` does with a Message that is gone, so both are
//! right here: Gmail refuses the whole request (the search for that Message goes on in halves),
//! or it leaves the Message out without a word (the history of the next sync names it as deleted).
//! A Message that still exists and that Gmail left out without a word stays wrong in the app until
//! its Folder opens or a full sync, because the history does not name it. No report of this is
//! known.
//!
//! The page also does not say that `TRASH` works as an added label, so the first trash of many
//! Messages is checked ([`TrashBatch`]).

use std::sync::{MutexGuard, PoisonError};

use futures_util::{StreamExt, stream};
use hyperbox_core::contract::source::{Action, Applied};
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::groups::stops_account;
use hyperbox_net::Lane;
use reqwest::Method;

use crate::GmailSource;
use crate::flags_modify;
use crate::http::LABELS_ONLY;
use crate::labels;
use crate::quota;
use crate::wire::{BatchModify, LabelList, Message, Modify};

/// The most ids that one `batchModify` takes.
const MOST: usize = 1000;
/// Single requests that are on their way at the same time, as many as the sync has.
pub(crate) const TOGETHER: usize = 8;
/// So many Messages at most are read to check a trash, when the first ones are gone.
const LOOKS: usize = 3;
/// So many refused parts whose Messages all went to the trash alone show that Gmail does not take
/// `TRASH` in a `batchModify`. One such part can have a draft, which takes no labels.
const REFUSED_PARTS: u8 = 2;

/// One change of labels.
#[derive(PartialEq, Eq)]
pub(crate) enum Change {
    Trash,
    Labels(Modify),
}

impl Change {
    /// The Message and its change. `Err`: the Message of a permanent delete, which changes no label.
    pub(crate) fn of(action: &Action) -> std::result::Result<(&str, Self), &str> {
        match action {
            Action::Trash { remote_id } => Ok((remote_id, Self::Trash)),
            Action::SetFlags { remote_id, changes } => {
                Ok((remote_id, Self::Labels(flags_modify(changes))))
            }
            Action::Move {
                remote_id,
                add,
                remove,
            } => {
                let modify = Modify {
                    add_label_ids: add.clone(),
                    remove_label_ids: remove.clone(),
                };
                Ok((remote_id, Self::Labels(modify)))
            }
            Action::Delete { remote_id } => Err(remote_id),
        }
    }

    /// The quota units for one Message alone.
    fn units(&self) -> usize {
        let method = match self {
            Self::Trash => "trash",
            Self::Labels(modify) if modify.is_empty() => return 0,
            Self::Labels(_) => "modify",
        };
        quota::cost(&Method::POST, &["messages", "", method], &[]) as usize
    }

    fn modify(&self) -> Modify {
        match self {
            // The labels that `messages.trash` leaves: Gmail takes the Message out of the Inbox.
            Self::Trash => Modify {
                add_label_ids: vec![labels::TRASH.to_owned()],
                remove_label_ids: vec![labels::INBOX.to_owned()],
            },
            Self::Labels(modify) => modify.clone(),
        }
    }
}

/// What this run of the app knows of a `batchModify` that adds `TRASH`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrashBatch {
    /// No Message was seen in the trash after one. So many refused parts had only Messages that
    /// went to the trash alone.
    Unproved {
        refused: u8,
    },
    Works,
    /// Every Message goes to the trash with its own request.
    Fails,
}

impl Default for TrashBatch {
    fn default() -> Self {
        Self::Unproved { refused: 0 }
    }
}

/// The Messages of one change, each with the place of its result.
pub(crate) type Part<'a> = &'a [(usize, &'a str)];
pub(crate) type Results = [Option<Result<Applied>>];

impl GmailSource {
    /// One result for each action, in the same order. After an error that stops the account, or
    /// one of the server for many Messages, nothing more goes out: the rest gets this error.
    pub(crate) async fn apply_actions(
        &self,
        actions: &[Action],
        lane: Lane,
    ) -> Vec<Result<Applied>> {
        let mut results = vec![None; actions.len()];
        let stop = self.apply_groups(actions, lane, &mut results).await.err();
        results
            .into_iter()
            .map(|result| result.or_else(|| stop.clone().map(Err)))
            .map(|result| result.expect("only a stop leaves an action out"))
            .collect()
    }

    async fn apply_groups(
        &self,
        actions: &[Action],
        lane: Lane,
        results: &mut Results,
    ) -> Result<()> {
        let mut groups: Vec<(Change, Vec<(usize, &str)>)> = Vec::new();
        let mut deletes = Vec::new();
        for (at, action) in actions.iter().enumerate() {
            let (id, change) = match Change::of(action) {
                Ok(change) => change,
                Err(id) => {
                    deletes.push((at, id));
                    continue;
                }
            };
            match groups.iter_mut().find(|(known, _)| *known == change) {
                Some((_, messages)) => messages.push((at, id)),
                None => groups.push((change, vec![(at, id)])),
            }
        }
        for (change, messages) in &groups {
            for part in messages.chunks(MOST) {
                self.change_many(change, part, lane, results).await?;
            }
        }
        for part in deletes.chunks(MOST) {
            self.delete_many(part, lane, results).await?;
        }
        Ok(())
    }

    /// At most [`MOST`] Messages. An error is for every one that has no result yet.
    ///
    /// A `batchModify` costs as much as 10 `modify` or 2.5 `trash`, so fewer Messages go alone.
    /// Two halves of a refused part cost two requests, so a refused part of less than four times
    /// this size goes alone too. When the requests that Gmail refused cost a quarter of what all
    /// the Messages cost alone, too many of them are gone to search on, and the rest goes alone.
    async fn change_many(
        &self,
        change: &Change,
        all: Part<'_>,
        lane: Lane,
        results: &mut Results,
    ) -> Result<()> {
        let batch = quota::cost(&Method::POST, &["messages", "batchModify"], &[]) as usize;
        let mut wasted = 0;
        // The parts that are left, the first one last.
        let mut parts = vec![all];
        while let Some(part) = parts.pop() {
            let alone = part.len() * change.units();
            let too_many_gone = wasted * 4 >= all.len() * change.units();
            let no_batch = *change == Change::Trash && *self.trash_batch() == TrashBatch::Fails;
            if alone <= batch || too_many_gone || no_batch {
                self.change_alone(change, part, lane, results).await?;
                continue;
            }
            let error = match self.batch_modify(change, part, lane).await {
                Ok(true) => {
                    for (at, _) in part {
                        results[*at] = Some(Ok(Applied::Unchanged));
                    }
                    continue;
                }
                Ok(false) => {
                    self.change_alone(change, part, lane, results).await?;
                    continue;
                }
                Err(error) if stops_account(&error) || matches!(error, Error::Server { .. }) => {
                    return Err(error);
                }
                Err(refused) => refused,
            };
            if wasted == 0 && self.lost_label(change, lane).await? {
                for (at, _) in all {
                    results[*at] = Some(Err(error.clone()));
                }
                return Ok(());
            }
            wasted += batch;
            if alone > 4 * batch {
                let (first, second) = part.split_at(part.len() / 2);
                parts.extend([second, first]);
            } else if self.change_alone(change, part, lane, results).await?
                && *change == Change::Trash
            {
                self.refused_a_good_part();
            }
        }
        Ok(())
    }

    /// `false`: Gmail took the request, but the Messages are perhaps not in the trash.
    async fn batch_modify(&self, change: &Change, part: Part<'_>, lane: Lane) -> Result<bool> {
        let body = BatchModify {
            ids: part.iter().map(|(_, id)| *id).collect(),
            modify: change.modify(),
        };
        self.api
            .post_unread(lane, &["messages", "batchModify"], &body)
            .await?;
        if *change != Change::Trash || *self.trash_batch() == TrashBatch::Works {
            return Ok(true);
        }
        let Some(trashed) = self.in_trash(part, lane).await? else {
            return Ok(false);
        };
        *self.trash_batch() = if trashed {
            TrashBatch::Works
        } else {
            TrashBatch::Fails
        };
        Ok(trashed)
    }

    /// Whether the first Message that still exists is in the trash. `None`: the first ones are gone.
    async fn in_trash(&self, part: Part<'_>, lane: Lane) -> Result<Option<bool>> {
        for (_, id) in part.iter().take(LOOKS) {
            let path = ["messages", *id];
            let message: Message = match self.api.get_in(lane, &path, LABELS_ONLY).await {
                Err(Error::NotFound(_)) => continue,
                message => message?,
            };
            let labels = message.label_ids.unwrap_or_default();
            return Ok(Some(labels.iter().any(|label| label == labels::TRASH)));
        }
        Ok(None)
    }

    /// The change names a label of the person that is gone, so Gmail refuses each Message.
    async fn lost_label(&self, change: &Change, lane: Lane) -> Result<bool> {
        let Change::Labels(modify) = change else {
            return Ok(false);
        };
        let own: Vec<&String> = (modify.add_label_ids.iter())
            .chain(&modify.remove_label_ids)
            .filter(|id| !labels::is_system_id(id))
            .collect();
        if own.is_empty() {
            return Ok(false);
        }
        let list: LabelList = self.api.get_in(lane, &["labels"], &[]).await?;
        let listed = |id: &String| list.labels.iter().any(|label| label.id == *id);
        Ok(!own.into_iter().all(listed))
    }

    /// One request for each Message. Returns whether Gmail did all of them.
    async fn change_alone(
        &self,
        change: &Change,
        part: Part<'_>,
        lane: Lane,
        results: &mut Results,
    ) -> Result<bool> {
        // Made before the stream: a closure of the stream that borrows gives no `Send` future.
        let requests: Vec<_> = part
            .iter()
            .map(|(_, id)| self.change_one(change, id, lane))
            .collect();
        let mut answers = stream::iter(requests).buffered(TOGETHER);
        let mut all = true;
        for (at, _) in part {
            let Some(result) = answers.next().await else {
                break;
            };
            all &= result.is_ok();
            keep(results, *at, result)?;
        }
        Ok(all)
    }

    /// Gmail ids never change.
    pub(crate) async fn change_one(
        &self,
        change: &Change,
        id: &str,
        lane: Lane,
    ) -> Result<Applied> {
        match change {
            Change::Trash => {
                self.api
                    .post_empty(lane, &["messages", id, "trash"])
                    .await?;
            }
            Change::Labels(modify) if modify.is_empty() => {}
            Change::Labels(modify) => {
                self.api
                    .post_unread(lane, &["messages", id, "modify"], modify)
                    .await?;
            }
        }
        Ok(Applied::Unchanged)
    }

    /// Gmail refused a part, and then took each of its Messages alone.
    fn refused_a_good_part(&self) {
        let mut trash = self.trash_batch();
        if let TrashBatch::Unproved { refused } = *trash {
            *trash = if refused + 1 < REFUSED_PARTS {
                TrashBatch::Unproved {
                    refused: refused + 1,
                }
            } else {
                TrashBatch::Fails
            };
        }
    }

    fn trash_batch(&self) -> MutexGuard<'_, TrashBatch> {
        self.trash_batch
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// An error that stops the account is for all Messages that are left, not for this one only.
pub(crate) fn keep(results: &mut Results, at: usize, result: Result<Applied>) -> Result<()> {
    match result {
        Err(error) if stops_account(&error) => Err(error),
        result => {
            results[at] = Some(result);
            Ok(())
        }
    }
}
