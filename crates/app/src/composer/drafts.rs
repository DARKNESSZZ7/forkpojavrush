//! The GUI enqueues writes in edit order. Closing the application waits for a local write
//! barrier; no save or quit waits for a provider.
use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::SyncSender;
use std::time::{SystemTime, UNIX_EPOCH};

use super::*;
use crate::compose::{Field, references, sender, usable_id, valid_address};
use crate::outbox::DraftView;
use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::{
    Address, Draft, FolderId, FolderRole, MessageBody, MessageMeta,
};
use hyperbox_core::contract::source::DraftMirror;
use hyperbox_sync::EditorDraft;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

pub(super) enum Action {
    Save(String, String, i32),
    Discard(String, i32),
    /// Many drafts, as `[Target]` JSON, under a batch id for `RestoreMany`.
    DiscardMany(String, String),
    RestoreMany(String),
    Open(String),
    /// A server draft read for the editor: it, its MIME draft, its remote id, and the message id
    /// that openServerDraft asked for.
    Imported(Box<(EditorDraft, Draft, String, String)>),
    Barrier(SyncSender<bool>),
}

#[derive(Default)]
pub(super) struct Worker {
    pub(super) failures: HashSet<String>,
    discarded: Option<(String, hyperbox_sync::DiscardedEditor)>,
    batches: Batches,
}

/// A draft to discard: a local one by its key, or a server one by its Message id.
#[derive(Deserialize)]
struct Target {
    draft: String,
    message: i64,
}

/// What Undo needs to bring one discarded draft back.
enum Dropped {
    Local {
        key: String,
        state: Value,
        original: Option<Box<hyperbox_sync::DiscardedEditor>>,
    },
    Server(MessageId, Vec<FolderId>),
}

/// The discarded batches that Undo can still bring back. Two: the toast of the last one shows
/// until the next one is done.
#[derive(Default)]
struct Batches(VecDeque<(String, Vec<Dropped>)>);

impl Batches {
    fn keep(&mut self, batch: String, dropped: Vec<Dropped>) {
        self.0.push_back((batch, dropped));
        while self.0.len() > 2 {
            self.0.pop_front();
        }
    }

    fn take(&mut self, batch: &str) -> Vec<Dropped> {
        let at = self.0.iter().position(|(id, _)| id == batch);
        at.and_then(|i| self.0.remove(i))
            .map(|(_, dropped)| dropped)
            .unwrap_or_default()
    }
}

fn unreadable() -> Error {
    Error::Invalid("Could not read the draft.".into())
}

/// The Message, when it is a draft in Drafts.
async fn server_meta(s: &Service, message: MessageId) -> Result<MessageMeta> {
    s.engine
        .read(move |db| {
            let (_, meta, _) = db.message(message)?;
            let folders = db.folders(meta.account)?;
            if !folders
                .iter()
                .any(|f| f.role == Some(FolderRole::Drafts) && meta.folders.contains(&f.id))
            {
                return Err(Error::Invalid("Open a message in Drafts.".into()));
            }
            Ok(meta)
        })
        .await
}

/// The editor state of the local draft that this server draft is a copy of, or was opened as.
async fn local_editor(s: &Service, meta: &MessageMeta) -> Result<Option<String>> {
    if let Some(key) = meta.message_id.as_deref().and_then(DraftMirror::key_in)
        && s.engine
            .owned_draft(meta.account, key.into(), meta.remote_id.clone())
            .await?
    {
        return s
            .engine
            .editor(key.into(), Some(meta.account))
            .await?
            .map(Some)
            .ok_or_else(gone);
    }
    s.engine
        .imported_editor(meta.account, meta.remote_id.clone())
        .await
}

fn gone() -> Error {
    Error::NotFound("The draft is in the Outbox or has already been removed.".into())
}

/// Discards the local draft `key` as it is stored: every save queued before is in it.
async fn drop_local(s: &Service, key: String) -> Result<Dropped> {
    let json = s.engine.editor(key.clone(), None).await?.ok_or_else(gone)?;
    let state: Value = serde_json::from_str(&json).map_err(|_| unreadable())?;
    let revision = state["revision"].as_i64().ok_or_else(unreadable)?;
    let original = s.engine.discard_editor(key.clone(), revision + 1).await?;
    // No answer means a discard, or a newer revision that stays: ask, so no draft is counted
    // as discarded while it is still there.
    if s.engine.editor(key.clone(), None).await?.is_some() {
        return Err(Error::Invalid("The draft changed.".into()));
    }
    Ok(Dropped::Local {
        key,
        state,
        original: original.map(Box::new),
    })
}

/// Discards one draft of a batch. A server draft that was never opened here goes to the trash
/// without a download, so this works offline.
async fn drop_one(s: &Service, target: &Target, failures: &HashSet<String>) -> Result<Dropped> {
    let key = if target.draft.is_empty() {
        let message = MessageId(target.message);
        let meta = server_meta(s, message).await?;
        let Some(json) = local_editor(s, &meta).await? else {
            return Ok(Dropped::Server(
                message,
                s.engine.trash_draft(message).await?,
            ));
        };
        let state: Value = serde_json::from_str(&json).map_err(|_| unreadable())?;
        state["draftId"].as_str().ok_or_else(unreadable)?.to_owned()
    } else {
        target.draft.clone()
    };
    // The store has an older text than the person wrote: Undo could not give the new one back.
    if failures.contains(&key) {
        return Err(Error::Invalid(
            "Its last change is not saved. Open the draft to save it.".into(),
        ));
    }
    drop_local(s, key).await
}

async fn restore_one(s: &Service, dropped: &Dropped) -> Result<()> {
    match dropped {
        Dropped::Server(message, folders) => {
            s.engine.restore(vec![(*message, folders.clone())]).await
        }
        Dropped::Local {
            key,
            state,
            original,
        } => {
            // Over the discard's own revision.
            let revision = state["revision"].as_i64().unwrap_or(1) as i32 + 2;
            let draft = prepare(s, key.clone(), revision, state.clone()).await?;
            s.engine
                .save_editor(draft, original.as_deref().cloned())
                .await?;
            // An older revision is left out with no error.
            match s.engine.editor(key.clone(), None).await? {
                Some(_) => Ok(()),
                None => Err(Error::Storage("The draft was not saved.".into())),
            }
        }
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// The editor state as a saved draft. Its content is the body that a send builds, with the
/// `original` it answers or forwards quoted, so the server draft is the sent MIME.
fn snapshot(
    key: String,
    revision: i32,
    mut state: Value,
    from: Address,
    original: Option<(&MessageMeta, &MessageBody)>,
) -> Result<EditorDraft> {
    if Uuid::parse_str(&key).is_err() || revision < 1 || !state.is_object() {
        return Err(Error::Invalid("Could not read the draft.".into()));
    }
    let request: Request = Request::deserialize(&state)
        .map_err(|_| Error::Invalid("Could not read the draft.".into()))?;
    let list = |field| {
        request
            .recipients
            .iter()
            .filter(|r| r.field == field && valid_address(&r.email))
            .map(Recipient::address)
            .collect()
    };
    let updated = now();
    state["draftId"] = json!(&key);
    state["revision"] = json!(revision);
    let snippet: String = request
        .text
        .chars()
        .take(160)
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    let to: Vec<_> = request.recipients.iter().map(|r| &r.name).collect();
    let summary = json!({"id":key,"account":request.account,"revision":revision,"updated":updated,"subject":request.subject,"kind":request.kind,"message":request.message,"thread":state["thread"].as_i64().unwrap_or(-1),"snippet":snippet,"to":to});
    let offset = original.map_or(0, |(meta, _)| local_offset(meta.date));
    let body = request.body(original, offset);
    // The ids that `Request::draft` threads a sent reply with: a malformed one in the original
    // would make the MIME builder refuse the server copy.
    let (in_reply_to, references) = match (request.kind, original) {
        (kind, Some((meta, _))) if kind.is_reply() => (
            meta.message_id.clone().filter(|id| usable_id(id)),
            references(meta),
        ),
        _ => (None, Vec::new()),
    };
    let content = Draft {
        from: Some(from),
        to: list(Field::To),
        cc: list(Field::Cc),
        bcc: list(Field::Bcc),
        subject: request.subject.trim().to_string(),
        text: body.text,
        html: body.html,
        in_reply_to,
        references,
        ..Default::default()
    };
    Ok(EditorDraft {
        key,
        account: AccountId(request.account),
        revision: revision.into(),
        updated,
        editor: state.to_string(),
        summary: summary.to_string(),
        content,
    })
}

/// The editor state `state` (the composer's JSON) as a saved draft of its Account, with the
/// Message it answers or forwards quoted: what the composer and an agent's draft both save.
pub(crate) async fn prepare(
    s: &Service,
    key: String,
    revision: i32,
    state: Value,
) -> Result<EditorDraft> {
    let account = s
        .account(AccountId(state["account"].as_i64().unwrap_or(-1)))
        .ok_or_else(|| Error::Invalid("Choose an account for the draft.".into()))?;
    let from = sender::from(&account, state["from"].as_str());
    editor_draft(&s.engine, key, revision, state, from).await
}

/// The saved draft of `state` from `from` (`prepare`). The original is the one the send takes
/// (`original::for_send`): a reply to the person's own Message while it leaves is saved as it is
/// sent, so its server draft threads and quotes as the sent reply will.
pub async fn editor_draft(
    engine: &Engine,
    key: String,
    revision: i32,
    state: Value,
    from: Address,
) -> Result<EditorDraft> {
    let original = match Kind::parse(state["kind"].as_str().unwrap_or_default()) {
        Some(kind) if kind != Kind::New => original::for_send(
            engine,
            kind,
            Named::of(state["message"].as_f64().unwrap_or(-1.0)),
            state["fallbackMessage"]
                .as_i64()
                .filter(|&id| id >= 0)
                .map(MessageId),
        )
        .await
        .ok()
        .flatten(),
        _ => None,
    };
    snapshot(
        key,
        revision,
        state,
        from,
        original.as_ref().map(|o| (&o.meta, &o.body)),
    )
}

pub(super) fn from_mime(account: AccountId, draft: &Draft) -> Result<EditorDraft> {
    let mut state = serde_json::to_value(DraftView::new(account, draft))
        .map_err(|_| Error::Invalid("Could not read the draft.".into()))?;
    state["kind"] = json!("new");
    state["message"] = json!(-1);
    state["thread"] = json!(-1);
    state["replies"] = json!({"reply":[],"replyAll":[],"replyList":[]});
    state["attachments"] = json!(
        draft
            .attachments
            .iter()
            .enumerate()
            .map(|(pos,a)| json!({"fileId":format!("stored:{pos}"),"name":a.name,"size":a.data.len(),"mimeType":a.mime_type}))
            .collect::<Vec<_>>()
    );
    snapshot(
        Uuid::new_v4().to_string(),
        1,
        state,
        draft.from.clone().unwrap_or_else(|| Address {
            name: None,
            email: String::new(),
        }),
        None,
    )
}

pub(super) async fn refresh(s: &Service, qt: &CxxQtThread<qobject::Composer>) {
    /// One read at a time: of two at once, the older list could reach the GUI last.
    static READING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _reading = READING.lock().await;
    match s.engine.editor_summaries().await {
        Ok(rows) => {
            let json = format!("[{}]", rows.join(","));
            let _ = qt.queue(move |mut c| {
                let value = QString::from(json.as_str());
                if c.drafts_json != value {
                    c.as_mut().rust_mut().drafts_json = value;
                    c.drafts_json_changed();
                }
            });
        }
        Err(e) => log::warn!("drafts list: {e}"),
    }
}

pub(super) async fn refresh_owned(s: &Service, qt: &CxxQtThread<qobject::Composer>) {
    if let Ok(locations) = s.engine.owned_draft_locations().await {
        // An imported copy (no key) has no Message-ID of a local draft.
        let owned: Vec<_> = locations
            .iter()
            .map(|l| {
                let id = (!l.key.is_empty()).then(|| DraftMirror::message_id_of(&l.key));
                serde_json::json!({"account": l.account, "messageId": id, "location": l.location})
            })
            .collect();
        let json = to_json(&owned);
        let _ = qt.queue(move |mut c| {
            let value = QString::from(json.as_str());
            if c.owned_drafts_json != value {
                c.as_mut().rust_mut().owned_drafts_json = value;
                c.owned_drafts_json_changed();
            }
        });
    }
}

impl Worker {
    pub(super) async fn run(
        &mut self,
        action: Action,
        s: &Service,
        qt: &CxxQtThread<qobject::Composer>,
    ) {
        let (key, revision, result) = match action {
            Action::Barrier(reply) => {
                let _ = reply.send(self.failures.is_empty());
                return;
            }
            Action::DiscardMany(batch, json) => {
                let targets: Vec<Target> = serde_json::from_str(&json).unwrap_or_default();
                let (mut dropped, mut failed, mut reason) = (Vec::new(), Vec::new(), String::new());
                for (at, target) in targets.iter().enumerate() {
                    // One that fails stops none of the others.
                    match drop_one(s, target, &self.failures).await {
                        Ok(one) => dropped.push(one),
                        Err(e) => {
                            log::warn!("a selected draft was not discarded: {e}");
                            failed.push(at);
                            if reason.is_empty() {
                                reason = e.to_string();
                            }
                        }
                    }
                }
                let done = dropped.len() as i32;
                self.batches.keep(batch.clone(), dropped);
                refresh(s, qt).await;
                let failed = to_json(&failed);
                let _ = qt.queue(move |c| {
                    c.drafts_discarded(
                        QString::from(batch),
                        done,
                        QString::from(failed.as_str()),
                        QString::from(reason),
                    )
                });
                return;
            }
            Action::RestoreMany(batch) => {
                let (mut left, mut reason) = (Vec::new(), String::new());
                for one in self.batches.take(&batch) {
                    if let Err(e) = restore_one(s, &one).await {
                        log::warn!("a discarded draft did not come back: {e}");
                        if reason.is_empty() {
                            reason = e.to_string();
                        }
                        left.push(one);
                    }
                }
                let failed = left.len() as i32;
                if failed > 0 {
                    self.batches.keep(batch.clone(), left);
                }
                refresh(s, qt).await;
                let _ = qt.queue(move |c| {
                    c.drafts_restored(QString::from(batch), failed, QString::from(reason))
                });
                return;
            }
            Action::Open(key) => {
                let result = s.engine.editor(key.clone(), None).await.and_then(|v| {
                    v.ok_or_else(|| Error::NotFound("This draft is no longer available.".into()))
                });
                opened(qt, key, result);
                return;
            }
            Action::Imported(import) => {
                let (snapshot, original, remote, asked) = *import;
                let result = s.engine.import_editor(snapshot, original, remote).await;
                refresh(s, qt).await;
                opened(qt, asked, result);
                return;
            }
            Action::Discard(key, revision) => {
                let result = s
                    .engine
                    .discard_editor(key.clone(), revision.into())
                    .await
                    .map(|base| {
                        self.discarded = base.map(|d| (key.clone(), d));
                    });
                (key, revision, result)
            }
            Action::Save(key, json, revision) => {
                let result = async {
                    let mut state: Value = serde_json::from_str(&json)
                        .map_err(|_| Error::Invalid("Could not read the draft.".into()))?;
                    if s
                        .account(AccountId(state["account"].as_i64().unwrap_or(-1)))
                        .is_none()
                    {
                        return Err(Error::Invalid("Choose an account for the draft.".into()));
                    }
                    let original = self
                        .discarded
                        .as_ref()
                        .filter(|(id, _)| id == &key)
                        .map(|(_, d)| d.clone());
                    let files =
                        draft_files::selection(s, &key, &mut state, original.as_ref(), qt).await?;
                    let draft = prepare(s, key.clone(), revision, state).await?;
                    if let Some(files) = files {
                        s.engine
                            .save_editor_files(draft, original, files.positions, files.additions)
                            .await?;
                        let id = key.clone();
                        let _ = qt.queue(move |c| {
                            c.draft_files_saved(
                                QString::from(id),
                                revision,
                                QString::from(
                                    json!({"attachments": files.metadata, "inlineFiles": files.inline, "warning": files.warnings.join(". ")})
                                        .to_string(),
                                ),
                                QString::from(files.notices.join(". ")),
                            )
                        });
                    } else {
                        s.engine.save_editor(draft, original).await?;
                    }
                    if self.discarded.as_ref().is_some_and(|(id, _)| id == &key) {
                        self.discarded = None;
                    }
                    Ok(())
                }
                .await;
                (key, revision, result)
            }
        };
        match result {
            Ok(()) => {
                self.failures.remove(&key);
                refresh(s, qt).await;
                let _ = qt.queue(move |c| c.draft_saved(QString::from(key.as_str()), revision));
            }
            Err(e) => {
                self.failures.insert(key.clone());
                let text = if e.to_string().to_ascii_lowercase().contains("disk is full") {
                    "Draft not saved: the disk is full.".to_string()
                } else {
                    format!("Draft not saved: {e}")
                };
                let _ = qt.queue(move |c| {
                    c.draft_failed(
                        QString::from(key.as_str()),
                        revision,
                        QString::from(text.as_str()),
                    )
                });
            }
        }
    }
}

/// How long the GUI thread waits for the writes queued before a flush (quit, close).
const FLUSH_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Why a flush did not save every draft.
#[derive(Debug, PartialEq, Eq)]
enum Unsaved {
    /// A write is still running after the wait (a large file from a slow disk).
    Saving,
    /// A write failed, or the writer stopped.
    Failed,
}

/// Queues a barrier with `queue` and waits for it, at most `wait`: `Ok` when every write before
/// it is saved. A write that takes longer gives `Saving`, so the window refuses to close and
/// keeps the editor, instead of freezing; the write goes on.
fn barrier(
    queue: impl FnOnce(SyncSender<bool>),
    wait: std::time::Duration,
) -> std::result::Result<(), Unsaved> {
    use std::sync::mpsc::RecvTimeoutError;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    queue(tx);
    match rx.recv_timeout(wait) {
        Ok(true) => Ok(()),
        Ok(false) | Err(RecvTimeoutError::Disconnected) => Err(Unsaved::Failed),
        Err(RecvTimeoutError::Timeout) => Err(Unsaved::Saving),
    }
}

/// Answers `openDraft` or `openServerDraft`, which asked for `asked`.
fn opened(qt: &CxxQtThread<qobject::Composer>, asked: String, result: Result<String>) {
    let _ = qt.queue(move |c| {
        let asked = QString::from(asked.as_str());
        match result {
            Ok(json) => c.draft_opened(QString::from(json.as_str()), asked),
            Err(e) => {
                log::warn!("a draft did not open: {e}");
                c.draft_open_failed(QString::from(not_opened(&e).as_str()), asked)
            }
        }
    });
}

/// Why a draft did not open, for the person. The keyring's own text is only for the log.
fn not_opened(e: &Error) -> String {
    match e {
        Error::Storage(m) if m.starts_with("the keyring failed") => {
            "Hyperbox could not open the draft, because the system keyring did not give the sign-in"
                .into()
        }
        e => format!("Hyperbox could not open the draft: {e}"),
    }
}

impl qobject::Composer {
    pub(super) fn new_draft_id(&self) -> QString {
        QString::from(Uuid::new_v4().to_string().as_str())
    }
    pub(super) fn save_draft(&self, id: &QString, json: &QString, revision: i32) {
        self.queue_outbox(OutboxAction::Editor(Action::Save(
            id.to_string(),
            json.to_string(),
            revision,
        )));
    }
    pub(super) fn discard_draft(&self, id: &QString, revision: i32) {
        self.queue_outbox(OutboxAction::Editor(Action::Discard(
            id.to_string(),
            revision,
        )));
    }
    pub(super) fn discard_drafts(&self, batch: &QString, drafts: &QString) {
        self.queue_outbox(OutboxAction::Editor(Action::DiscardMany(
            batch.to_string(),
            drafts.to_string(),
        )));
    }
    pub(super) fn restore_drafts(&self, batch: &QString) {
        self.queue_outbox(OutboxAction::Editor(Action::RestoreMany(batch.to_string())));
    }
    pub(super) fn open_draft(&self, id: &QString) {
        self.queue_outbox(OutboxAction::Editor(Action::Open(id.to_string())));
    }
    pub(super) fn flush_drafts(&self) -> QString {
        let problem = match barrier(
            |reply| self.queue_outbox(OutboxAction::Editor(Action::Barrier(reply))),
            FLUSH_WAIT,
        ) {
            Ok(()) => "",
            Err(Unsaved::Saving) => {
                "Hyperbox is still saving your draft. Wait a moment, then try again."
            }
            Err(Unsaved::Failed) => {
                "Hyperbox could not save a draft. Open it to see why, then try again."
            }
        };
        QString::from(problem)
    }

    pub(super) fn open_server_draft(&self, message: f64) {
        let qt = self.qt_thread();
        let actions = self.outbox_actions.clone();
        let s = service();
        let asked = (message as i64).to_string();
        s.spawn(async move {
            let result = async {
                let meta = server_meta(s, MessageId(message as i64)).await?;
                if let Some(editor) = local_editor(s, &meta).await? {
                    return Ok(Some(editor));
                }
                let remote = meta.remote_id;
                let mut draft = s.engine.server_draft(meta.account, remote.clone()).await?;
                let account = s
                    .account(meta.account)
                    .ok_or_else(|| Error::Invalid("Connect this account and try again.".into()))?;
                // The server copy's From when it is one of the account's addresses.
                draft.from = Some(sender::from(
                    &account,
                    draft.from.as_ref().map(|f| f.email.as_str()),
                ));
                let editor = from_mime(meta.account, &draft)?;
                actions
                    .as_ref()
                    .ok_or_else(|| Error::Invalid("The composer closed.".into()))?
                    .send(OutboxAction::Editor(Action::Imported(Box::new((
                        editor,
                        draft,
                        remote,
                        asked.clone(),
                    )))))
                    .map_err(|_| Error::Invalid("The composer closed.".into()))?;
                Ok(None)
            }
            .await;
            match result {
                Ok(None) => {}
                Ok(Some(json)) => opened(&qt, asked, Ok(json)),
                Err(e) => opened(&qt, asked, Err(e)),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperbox_core::contract::model::Flags;

    fn answered(message_id: &str, references: &[&str]) -> MessageMeta {
        MessageMeta {
            id: MessageId(7),
            account: AccountId(1),
            remote_id: "r".into(),
            message_id: Some(message_id.into()),
            in_reply_to: None,
            references: references.iter().map(|r| r.to_string()).collect(),
            provider_thread: None,
            subject: "Plans".into(),
            from: Address {
                name: None,
                email: "lina@example.com".into(),
            },
            reply_to: vec![],
            to: vec![],
            cc: vec![],
            bcc: vec![],
            date: 1_794_303_660,
            snippet: String::new(),
            flags: Flags::default(),
            folders: vec![],
            attachments: vec![],
            automated: false,
            list_post: None,
            code: None,
            size: 0,
        }
    }

    fn reply_snapshot(meta: &MessageMeta) -> EditorDraft {
        let state = json!({"kind":"reply","account":1,"subject":"Re: Plans","text":"Yes.",
            "message":7,"recipients":[{"name":"Lina","email":"lina@example.com","field":"to"}]});
        snapshot(
            Uuid::new_v4().to_string(),
            1,
            state,
            Address {
                name: None,
                email: "me@example.com".into(),
            },
            Some((meta, &MessageBody::default())),
        )
        .unwrap()
    }

    /// A batch gives back exactly what it took, with the files; one draft that cannot go stops
    /// none of the others; and a batch that Undo can no longer reach is the oldest one.
    #[test]
    fn a_batch_of_drafts_comes_back_with_its_files() {
        use hyperbox_core::contract::model::{DraftAttachment, ProfileId};
        use hyperbox_imap::ImapSettings;
        let dir = tempfile::tempdir().unwrap();
        let secrets = std::sync::Arc::new(hyperbox_auth::MemorySecrets::new());
        let service = crate::service::tests::real_service(dir.path(), secrets);
        let s = &service;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let imap = hyperbox_conformance::engine::imap_account();
            let settings = ImapSettings::from_account(&imap).unwrap();
            let account = s
                .add_imap_account(
                    "me@example.com",
                    "Me",
                    ProfileId::Generic,
                    settings,
                    "app-password".into(),
                    None,
                    None,
                    false,
                )
                .await
                .unwrap();
            let file = |name: &str| DraftAttachment {
                name: name.into(),
                mime_type: "text/plain".into(),
                data: name.as_bytes().to_vec(),
                content_id: None,
            };
            let names = ["plan", "notes", "unsaved"];
            let keys = names.map(|_| Uuid::new_v4().to_string());
            for (key, name) in keys.iter().zip(names) {
                let state = json!({"draftId": key, "revision": 3, "kind": "new",
                    "account": account.id, "subject": name, "text": name, "recipients": []});
                let draft = prepare(s, key.clone(), 3, state).await.unwrap();
                let files = vec![(0, file(name)), (1, file("second"))];
                s.engine
                    .save_editor_files(draft, None, vec![0, 1], files)
                    .await
                    .unwrap();
            }
            let left = async || {
                let mut left = Vec::new();
                for key in &keys {
                    let editor = s.engine.editor(key.clone(), None).await.unwrap();
                    left.push(editor.is_some());
                }
                left
            };
            let target = |key: &str| Target {
                draft: key.into(),
                message: -1,
            };

            let failures = HashSet::from([keys[2].clone()]);
            let mut batch = Vec::new();
            for key in &keys[..2] {
                batch.push(drop_one(s, &target(key), &failures).await.unwrap());
            }
            assert!(drop_one(s, &target(&keys[2]), &failures).await.is_err());
            assert!(drop_one(s, &target(&keys[0]), &failures).await.is_err());
            assert_eq!(left().await, [false, false, true]);

            let mut batches = Batches::default();
            batches.keep("a".into(), batch);
            batches.keep("b".into(), vec![]);
            for one in batches.take("a") {
                restore_one(s, &one).await.unwrap();
            }
            assert!(batches.take("a").is_empty(), "Undo works once");
            assert_eq!(left().await, [true, true, true]);
            for (key, name) in keys.iter().zip(names) {
                let json = s.engine.editor(key.clone(), None).await.unwrap().unwrap();
                let state: Value = serde_json::from_str(&json).unwrap();
                assert_eq!(state["text"], name);
                for (at, name) in [(0, name), (1, "second")] {
                    let kept = s.engine.editor_file(key.clone(), at).await.unwrap();
                    assert_eq!(kept, file(name));
                }
            }
            // The same draft can go and come back again.
            let again = drop_one(s, &target(&keys[0]), &failures).await.unwrap();
            restore_one(s, &again).await.unwrap();
            assert_eq!(left().await, [true, true, true]);
        });
    }

    #[test]
    fn a_keyring_failure_shows_no_raw_error() {
        let raw = "the keyring failed: DBus error org.freedesktop.zbus.Error:";
        let text = not_opened(&Error::Storage(raw.into()));
        assert!(text.contains("keyring") && !text.contains("DBus"), "{text}");
        let text = not_opened(&Error::Storage("disk I/O error".into()));
        assert!(text.ends_with("storage: disk I/O error"), "{text}");
    }

    #[test]
    fn a_flush_waits_for_the_writes_before_it_and_no_longer() {
        use std::time::{Duration, Instant};
        let wait = Duration::from_millis(200);
        assert_eq!(barrier(|reply| reply.send(true).unwrap(), wait), Ok(()));
        assert_eq!(
            barrier(|reply| reply.send(false).unwrap(), wait),
            Err(Unsaved::Failed)
        );
        // A writer still busy with an earlier write (a large file): the GUI thread gets free,
        // and the person reads that the draft is still saving, not that it failed.
        let (stuck, held) = std::sync::mpsc::channel();
        let start = Instant::now();
        assert_eq!(
            barrier(|reply| stuck.send(reply).unwrap(), wait),
            Err(Unsaved::Saving)
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        drop(held);
        // A writer that stopped answers no.
        assert_eq!(barrier(drop, wait), Err(Unsaved::Failed));
    }

    #[test]
    fn a_saved_reply_threads_with_the_original() {
        let meta = answered("m2@example.com", &["m1@example.com"]);
        let draft = reply_snapshot(&meta).content;
        assert_eq!(draft.in_reply_to.as_deref(), Some("m2@example.com"));
        assert_eq!(draft.references, ["m1@example.com", "m2@example.com"]);
    }

    /// The server copy of a draft is built from this snapshot: a malformed id in the original
    /// must not make the build fail.
    #[test]
    fn a_saved_reply_leaves_out_malformed_ids_and_its_server_copy_builds() {
        let meta = answered("<not an id>", &["m1@example.com", "bad<id"]);
        let draft = reply_snapshot(&meta).content;
        assert_eq!(draft.in_reply_to, None);
        assert_eq!(draft.references, ["m1@example.com"]);
        hyperbox_mime::build(&draft, 0, "draft@example.com").expect("the server copy builds");
    }
}
