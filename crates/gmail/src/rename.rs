//! The rename and the move of a label. Gmail has no folders: "Work/2026" is only a name with a
//! `/`, so both give the label a new path, and each label inside needs its new path too, one
//! request for each.
//!
//! The labels inside go first and the label itself last. Until the end its old name is then in
//! the list of the server, which says what is left to do: a second call after a stop needs no
//! other record.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::folder_path::path_in;
use hyperbox_core::new_folder;
use hyperbox_net::Lane;
use tokio::time::Instant;

use crate::GmailSource;
use crate::labels;
use crate::wire::{Label, LabelList};

/// The characters in the complete name of a label.
const MAX_PATH: usize = 225;
/// A list with the old name can arrive this long after the rename.
const SETTLED: Duration = Duration::from_secs(2 * 60);

#[derive(Clone, PartialEq)]
struct Rename {
    id: String,
    old: String,
    new: String,
    done: Option<Instant>,
}

impl Rename {
    /// The new path of a label that is inside the old one.
    fn inside(&self, path: &str) -> Option<String> {
        let rest = path.strip_prefix(&self.old)?.strip_prefix('/')?;
        Some(format!("{}/{rest}", self.new))
    }
}

/// The labels inside that have their new path, each with the old one.
type Moved = Vec<(String, String)>;

#[derive(Default)]
pub struct Renames {
    /// The ones that run, and the ones that an old list can still contradict, in their order.
    all: Mutex<Vec<Rename>>,
    /// What the ones that are not finished did until now, by the id of the label: a refusal in a
    /// later call puts all of it back.
    half: Mutex<HashMap<String, Moved>>,
    /// Two changes in one tree at the same time would leave a label behind.
    pub(crate) turn: tokio::sync::Mutex<()>,
}

impl Renames {
    fn lock(&self) -> MutexGuard<'_, Vec<Rename>> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn half(&self) -> MutexGuard<'_, HashMap<String, Moved>> {
        self.half.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(&self, id: &str, old: &str, new: &str) {
        let mut all = self.lock();
        let same = |r: &Rename| r.id == id && r.old == old && r.new == new;
        all.retain(|r| r.done.is_some() || !same(r));
        all.push(Rename {
            id: id.into(),
            old: old.into(),
            new: new.into(),
            done: None,
        });
    }

    fn end(&self, id: &str, done: bool) {
        let mut all = self.lock();
        if done {
            for rename in all.iter_mut().filter(|r| r.id == id && r.done.is_none()) {
                rename.done = Some(Instant::now());
            }
        } else {
            all.retain(|r| r.id != id || r.done.is_some());
        }
    }

    /// Gives the labels their final names. `before` are the renames from before the request: this
    /// list is newer than the ones of them that were done, so it can end them.
    fn finish(&self, before: &[Rename], labels: &mut [Label]) {
        let mut all = self.lock();
        // One that was refused meanwhile never counts.
        let counts = |r: &&Rename| r.done.is_some() || is_in(&all, r);
        let mut known: Vec<Rename> = before.iter().filter(counts).cloned().collect();
        known.extend(all.iter().filter(|r| !is_in(before, r)).cloned());
        let is_settled = |rename: &Rename| {
            let last = known.iter().rfind(|r| r.id == rename.id).unwrap_or(rename);
            let is_new = |l: &Label| l.id == last.id && l.name == last.new;
            labels.iter().any(is_new) && !labels.iter().any(|l| last.inside(&l.name).is_some())
        };
        let settled = |r: &&Rename| before.contains(r) && r.done.is_some() && is_settled(r);
        let settled: Vec<Rename> = known.iter().filter(settled).cloned().collect();
        known.retain(|r| !settled.contains(r));
        all.retain(|r| !settled.contains(r));
        for rename in &known {
            let Some(root) = labels.iter_mut().find(|l| l.id == rename.id) else {
                continue;
            };
            // Another device gave it a third name.
            if root.name != rename.old && root.name != rename.new {
                continue;
            }
            root.name.clone_from(&rename.new);
            for label in labels.iter_mut().filter(|l| is_user(l)) {
                if let Some(path) = rename.inside(&label.name) {
                    label.name = path;
                }
            }
        }
        all.retain(|r| r.done.is_none_or(|done| done.elapsed() < SETTLED));
    }
}

fn is_in(all: &[Rename], rename: &Rename) -> bool {
    let same = |b: &Rename| b.id == rename.id && b.old == rename.old && b.new == rename.new;
    all.iter().any(same)
}

pub(crate) fn is_user(label: &Label) -> bool {
    labels::folder(label).is_some_and(|f| f.role.is_none()) && !labels::is_system_id(&label.id)
}

/// Nothing changes this answer, so a second try has no use.
pub(crate) fn is_final(e: &Error) -> bool {
    matches!(
        e,
        Error::Rejected(_) | Error::NotFound(_) | Error::Invalid(_)
    )
}

impl GmailSource {
    pub(crate) async fn labels(&self) -> Result<Vec<Label>> {
        let list: LabelList = self.api.get(&["labels"], &[]).await?;
        Ok(list.labels)
    }

    pub(crate) async fn list_folders(&self) -> Result<Vec<RemoteFolder>> {
        let before = self.renames.lock().clone();
        let mut labels = self.labels().await?;
        self.renames.finish(&before, &mut labels);
        Ok(labels::listed(&labels))
    }

    pub(crate) async fn rename_label(&self, id: &str, name: &str) -> Result<RemoteFolder> {
        let renamed = |folders: &[RemoteFolder]| {
            let target = new_folder::renamable(folders, id, name)?;
            // A label without the one above it ("Work/2026" without "Work") has the `/` in its
            // name.
            if name.contains('/') && above(name) != above(&target.name) {
                return Err(new_folder::separator("/"));
            }
            Ok(RemoteFolder {
                name: name.to_owned(),
                ..target.clone()
            })
        };
        self.repath(id, renamed, new_folder::refused_name).await
    }

    /// A label without the one above it takes its complete name along: "Work/2026" gets
    /// "Clients/Work/2026".
    pub(crate) async fn move_label(&self, id: &str, parent: Option<&str>) -> Result<RemoteFolder> {
        let moved = |folders: &[RemoteFolder]| {
            let target = new_folder::movable(folders, id, parent)?;
            Ok(RemoteFolder {
                parent: parent.map(str::to_owned),
                ..target.clone()
            })
        };
        self.repath(id, moved, new_folder::refused_place).await
    }

    /// Gives the label the path of `change`, and the labels inside theirs. The answer is the
    /// label as it was when it stopped in the middle: a second call goes on. An error says that
    /// no label has a new path.
    async fn repath(
        &self,
        id: &str,
        change: impl Fn(&[RemoteFolder]) -> Result<RemoteFolder>,
        refused: fn(Error) -> Error,
    ) -> Result<RemoteFolder> {
        let _turn = self.renames.turn.lock().await;
        let labels = self.labels().await?;
        let plan = || {
            let folders = labels::listed(&labels);
            let changed = change(&folders)?;
            let old = labels.iter().find(|l| l.id == id);
            let rename = Rename {
                id: id.into(),
                old: old.map(|l| l.name.clone()).unwrap_or_default(),
                new: path_in(&folders, changed.parent.as_deref(), &changed.name),
                done: None,
            };
            if rename.old != rename.new {
                check(&labels, &rename)?;
            }
            let target = folders.into_iter().find(|f| f.remote_id == id);
            Ok((target.unwrap_or_else(|| changed.clone()), changed, rename))
        };
        let (target, changed, rename) = match plan() {
            Ok(plan) => plan,
            Err(refusal) => {
                self.put_back(id).await;
                return Err(refusal);
            }
        };
        if rename.old == rename.new {
            // A lost answer can have hidden the end.
            self.renames.half().remove(id);
            self.renames.end(id, true);
            return Ok(changed);
        }

        self.renames.start(id, &rename.old, &rename.new);
        let began = format!("{}/", rename.new);
        let began = labels.iter().any(|l| l.name.starts_with(&began));
        match self.move_all(&rename, labels).await {
            Ok(()) => {
                self.renames.half().remove(id);
                self.renames.end(id, true);
                Ok(changed)
            }
            Err((stop, _)) if is_final(&stop) => {
                self.put_back(id).await;
                Err(refused(stop))
            }
            Err((stop, unsure)) if unsure || began || self.renames.half().contains_key(id) => {
                log::warn!("the new path of a label is not finished: {stop}");
                Ok(target)
            }
            Err((stop, _)) => {
                self.renames.end(id, false);
                Err(stop)
            }
        }
    }

    /// An error comes with `true` when a label can have changed without an answer.
    async fn move_all(
        &self,
        rename: &Rename,
        mut labels: Vec<Label>,
    ) -> std::result::Result<(), (Error, bool)> {
        let mut asked = HashSet::new();
        loop {
            // Another device can make a label inside in the meantime, so each round looks again.
            let left = left(&labels, rename, &asked);
            if left.is_empty() {
                break;
            }
            for (label, path) in left {
                // Once for each label: an old list does not make this go on for ever.
                asked.insert(label.id.clone());
                match self.relabel(&label.id, &path).await {
                    Ok(()) => {
                        let mut half = self.renames.half();
                        let moved = half.entry(rename.id.clone()).or_default();
                        moved.push((label.id, label.name));
                    }
                    Err((Error::NotFound(_), _)) => {}
                    Err(stop) => return Err(stop),
                }
            }
            labels = self.labels().await.map_err(|e| (e, false))?;
        }
        self.relabel(&rename.id, &rename.new).await?;
        // The last ones, made while the label itself got its name. The rename is done, so this
        // does not stop it.
        let labels = self.labels().await.unwrap_or_default();
        for (label, path) in left(&labels, rename, &asked) {
            if let Err((e, _)) = self.relabel(&label.id, &path).await {
                log::warn!("a label inside keeps its old path: {e}");
            }
        }
        Ok(())
    }

    /// Gives one label its complete name. An error comes with `true` when nobody knows if Gmail
    /// did it.
    async fn relabel(&self, id: &str, path: &str) -> std::result::Result<(), (Error, bool)> {
        let change = serde_json::json!({ "name": path });
        // There can be hundreds of them, and new mail must not wait for all.
        let label = ["labels", id];
        let refusal = match self.api.patch_unread(Lane::Bulk, &label, &change).await {
            Ok(()) => return Ok(()),
            Err(e) if is_final(&e) || matches!(e, Error::Auth(_)) => return Err((e, false)),
            Err(e) => e,
        };
        match self.labels().await {
            Ok(labels) if labels.iter().any(|l| l.id == id && l.name == path) => Ok(()),
            Ok(_) => Err((refusal, false)),
            Err(_) => Err((refusal, true)),
        }
    }

    /// The label `id` keeps its path: the labels inside that have a new one get the old one.
    async fn put_back(&self, id: &str) {
        let moved = self.renames.half().remove(id).unwrap_or_default();
        for (inside, path) in moved {
            if let Err((e, _)) = self.relabel(&inside, &path).await {
                log::warn!("a label keeps the new path after a refusal: {e}");
            }
        }
        self.renames.end(id, false);
    }
}

fn above(name: &str) -> Option<&str> {
    name.rsplit_once('/').map(|(above, _)| above)
}

/// The labels inside with their old path, and the new path of each.
fn left(labels: &[Label], rename: &Rename, asked: &HashSet<String>) -> Vec<(Label, String)> {
    let user = labels.iter().filter(|l| is_user(l));
    let left = user.filter(|l| !asked.contains(&l.id));
    left.filter_map(|l| Some((l.clone(), rename.inside(&l.name)?)))
        .collect()
}

/// All new paths, before the first change.
fn check(labels: &[Label], rename: &Rename) -> Result<()> {
    let inside: Vec<String> = labels
        .iter()
        .filter(|l| is_user(l))
        .filter_map(|l| rename.inside(&l.name))
        .collect();
    let paths = || std::iter::once(&rename.new).chain(&inside);
    if paths().any(|path| path.chars().count() > MAX_PATH) {
        let message = format!("The path of a label can have at most {MAX_PATH} characters.");
        return Err(Error::Rejected(message));
    }
    let moves = |l: &&Label| l.id == rename.id || rename.inside(&l.name).is_some();
    let others = labels.iter().filter(|l| is_user(l) && !moves(l));
    let taken: HashSet<String> = others.map(|l| l.name.to_lowercase()).collect();
    if paths().any(|path| taken.contains(&path.to_lowercase())) {
        return Err(Error::Rejected(new_folder::EXISTS.into()));
    }
    Ok(())
}
