//! Changes to one message, as Graph makes them:
//!
//! - `PATCH /me/messages/{id}` with `isRead` and `flag.flagStatus`.
//! - `POST /me/messages/{id}/move` with `destinationId`, a folder id or a well-known name; the
//!   message keeps its immutable id (201 with the message). A move to the folder it is in
//!   changes nothing.
//! - `POST /me/sendMail` with MIME (`Content-Type: text/plain`, base64, line breaks allowed):
//!   202 without a body. The decoded message goes to [`MailState::sent`] and, as Exchange
//!   does, one copy goes to Sent Items (a new message `sent-{n}` with the message's subject and
//!   Message-ID). A body over [`MAX_SEND_REQUEST`] is a 413, bad base64 a 400
//!   `ErrorMimeContentInvalidBase64String`, and [`NO_SEND_TOKEN`] (no `Mail.Send`) a 403
//!   `ErrorAccessDenied`.
//! - The large send, as Microsoft documents it (checked 2026-11-20):
//!   `POST /me/mailFolders` (`displayName`, `isHidden`; 409 `ErrorFolderExists` for a name the
//!   parent has), and the same at `/me/mailFolders/{id}/childFolders`;
//!   `PATCH /me/mailFolders/{id}` with `displayName` (the same 409);
//!   `POST /me/mailFolders/{id}/move` with `destinationId` (200 with the folder; an id or a
//!   well-known name, so `msgfolderroot` is the top level; the same 409);
//!   `POST /me/mailFolders/{id}/permanentDelete` (204: gone with everything in it);
//!   `POST /me/mailFolders/{id}/messages` with MIME makes a draft there (201,
//!   413 over [`MAX_SEND_REQUEST`]); `POST /me/messages/{id}/attachments` (a `fileAttachment`,
//!   413 over the limit); `POST /me/messages/{id}/attachments/createUploadSession` (201, an
//!   `uploadUrl` on `outlook.office.com`; 400 `ErrorAttachmentSizeShouldNotBeLessThanMinimumSize`
//!   under 3 MB); the upload `PUT`s ([`upload`]); `POST /me/messages/{id}/send` (202: the draft
//!   moves to Sent Items with its id, its MIME goes to [`MailState::sent`]);
//!   `POST /me/messages/{id}/permanentDelete` (204: gone, in no folder), also as
//!   `mailFolders/{id}/messages/{id}/permanentDelete`. Microsoft does not say what this form
//!   does with a message in another folder: the fake answers 404 `ErrorItemNotFound`.
//! - Drafts from MIME also go to a well-known folder by name (`mailFolders/drafts/messages`).
//!   A draft has `createdDateTime` and `lastModifiedDateTime` (the same time, from the fake's
//!   clock: one second per change) and the `X-` headers of its MIME in
//!   `internetMessageHeaders`, or with [`MailState::headers_as_properties`] only as named
//!   properties of the internet headers (`singleValueExtendedProperties`).
//!   `POST /me/messages/{id}/copy` with `destinationId` makes a new item there (201 with it),
//!   with the attachments and MIME of the first and new times.
//! - [`MailState::lost_writes`]: the next writes are made, then answered 504, as when Graph
//!   stored a change and the answer did not come back; [`MailState::writes_before_loss`] writes
//!   are answered normally first. An upload `PUT` counts as a write.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use wiremock::Request;

use super::{
    FakeAttachment, FakeFolder, FakeMessage, MailState, NO_SEND_TOKEN, Reply, SENT, Upload, error,
    ok,
};
use crate::graph::{MAX_SEND_REQUEST, decode_mime};

/// The answer to a write, or `None` when the request is not one.
pub(super) fn answer(state: &mut MailState, request: &Request, segments: &[&str]) -> Option<Reply> {
    let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
    let reply = match (request.method.as_str(), segments) {
        ("POST", ["v1.0", "me", "sendMail"]) => send_mail(state, request),
        ("PATCH", ["v1.0", "me", "messages", id]) => patch(state, id, &body),
        ("POST", ["v1.0", "me", "messages", id, "move"]) => move_message(state, id, &body),
        ("POST", ["v1.0", "me", "mailFolders"]) => create_folder(state, None, &body),
        ("POST", ["v1.0", "me", "mailFolders", parent, "childFolders"]) => {
            create_folder(state, Some(parent), &body)
        }
        ("PATCH", ["v1.0", "me", "mailFolders", id]) => rename_folder(state, id, &body),
        ("POST", ["v1.0", "me", "mailFolders", id, "move"]) => move_folder(state, id, &body),
        ("POST", ["v1.0", "me", "mailFolders", folder, "messages"]) => {
            create_draft(state, folder, request)
        }
        ("POST", ["v1.0", "me", "messages", id, "attachments"]) => add_attachment(state, id, &body),
        (
            "POST",
            [
                "v1.0",
                "me",
                "messages",
                id,
                "attachments",
                "createUploadSession",
            ],
        ) => create_upload(state, id, &body),
        ("POST", ["v1.0", "me", "messages", id, "send"]) => send_draft(state, id),
        ("POST", ["v1.0", "me", "messages", id, "permanentDelete"]) => remove(state, id, None),
        (
            "POST",
            [
                "v1.0",
                "me",
                "mailFolders",
                folder,
                "messages",
                id,
                "permanentDelete",
            ],
        ) => remove(state, id, Some(folder)),
        ("POST", ["v1.0", "me", "mailFolders", id, "permanentDelete"]) => remove_folder(state, id),
        ("POST", ["v1.0", "me", "messages", id, "copy"]) => copy_message(state, id, &body),
        _ => return None,
    };
    Some(lose(state, reply))
}

/// A write that was made: its answer is lost when [`MailState::lost_writes`] says so.
fn lose(state: &mut MailState, reply: Reply) -> Reply {
    if reply.0 >= 300 || state.lost_writes == 0 {
        return reply;
    }
    if state.writes_before_loss > 0 {
        state.writes_before_loss -= 1;
        return reply;
    }
    state.lost_writes -= 1;
    error(504, "GatewayTimeout")
}

/// The smallest file of an upload session (`ErrorAttachmentSizeShouldNotBeLessThanMinimumSize`).
pub const MIN_UPLOAD: usize = 3_000_000;
/// The token in every `uploadUrl` the fake gives.
const UPLOAD_TOKEN: &str = "fake-upload-token";

fn create_folder(state: &mut MailState, parent: Option<&str>, body: &Value) -> Reply {
    let Some(name) = body.get("displayName").and_then(Value::as_str) else {
        return error(400, "ErrorInvalidRequest");
    };
    let exists = state
        .folders
        .iter()
        .any(|f| f.parent.as_deref() == parent && f.name.eq_ignore_ascii_case(name));
    if exists {
        return error(409, "ErrorFolderExists");
    }
    if parent.is_some_and(|id| !state.folders.iter().any(|f| f.id == id)) {
        return error(404, "ErrorItemNotFound");
    }
    let id = format!("f-made-{}", state.folders.len() + 1);
    let hidden = body.get("isHidden").and_then(Value::as_bool) == Some(true);
    state.folders.push(FakeFolder {
        hidden,
        ..FakeFolder::new(&id, name, parent)
    });
    (
        201,
        Vec::new(),
        json!({ "id": id, "displayName": name, "isHidden": hidden }),
    )
}

fn rename_folder(state: &mut MailState, id: &str, body: &Value) -> Reply {
    let Some(name) = body.get("displayName").and_then(Value::as_str) else {
        return error(400, "ErrorInvalidRequest");
    };
    let Some(at) = state.folders.iter().position(|f| f.id == id) else {
        return error(404, "ErrorItemNotFound");
    };
    let parent = &state.folders[at].parent;
    let near = |f: &FakeFolder| f.parent == *parent && f.name.eq_ignore_ascii_case(name);
    if state.folders.iter().any(|f| f.id != id && near(f)) {
        return error(409, "ErrorFolderExists");
    }
    state.folders[at].name = name.to_owned();
    (200, Vec::new(), json!({ "id": id, "displayName": name }))
}

/// The folder goes with the folders inside. Its id stays, unless the test wants another one
/// ([`MailState::new_ids_for_moves`]).
fn move_folder(state: &mut MailState, id: &str, body: &Value) -> Reply {
    if let Some(answer) = state.move_answers.pop_front() {
        return error(answer, "ErrorInternalServerError");
    }
    let Some(place) = body.get("destinationId").and_then(Value::as_str) else {
        return error(400, "ErrorInvalidRequest");
    };
    let parent = match place {
        "msgfolderroot" => None,
        place => match super::resolve(state, place) {
            Some(place) => Some(place),
            None => return error(404, "ErrorItemNotFound"),
        },
    };
    let Some(at) = state.folders.iter().position(|f| f.id == id) else {
        return error(404, "ErrorItemNotFound");
    };
    let name = state.folders[at].name.clone();
    let near = |f: &FakeFolder| f.parent == parent && f.name.eq_ignore_ascii_case(&name);
    if state.folders.iter().any(|f| f.id != id && near(f)) {
        return error(409, "ErrorFolderExists");
    }
    state.folders[at].parent = parent;
    let mut new = id.to_owned();
    if state.new_ids_for_moves {
        new = format!("{id}-moved");
        state.give_id(id, &new);
    }
    (200, Vec::new(), json!({ "id": new, "displayName": name }))
}

/// `permanentDelete` of a folder: everything in it goes too, as Exchange does.
fn remove_folder(state: &mut MailState, id: &str) -> Reply {
    let Some(folder) = state.folders.iter().find(|f| f.id == id) else {
        return error(404, "ErrorItemNotFound");
    };
    if folder.well_known.is_some() {
        return error(403, "ErrorDeleteDistinguishedFolder");
    }
    state.remove_folder(id);
    (204, Vec::new(), Value::Null)
}

/// A draft from MIME in `folder`.
fn create_draft(state: &mut MailState, folder: &str, request: &Request) -> Reply {
    if request.body.len() > MAX_SEND_REQUEST {
        return error(413, "RequestEntityTooLarge");
    }
    if state.refused_creates > 0 {
        state.refused_creates -= 1;
        return error(400, "ErrorInvalidRequest");
    }
    let Some(folder) = super::resolve(state, folder) else {
        return error(404, "ErrorItemNotFound");
    };
    let Ok(raw) = decode_mime(&request.body) else {
        return error(400, "ErrorMimeContentInvalidBase64String");
    };
    state.version += 1;
    let version = state.version;
    let id = format!("draft-{}", state.messages.len() + 1);
    let mut json = summary(&id, &folder, &raw);
    json["isDraft"] = true.into();
    json["createdDateTime"] = super::clock(version).into();
    json["lastModifiedDateTime"] = super::clock(version).into();
    let custom = custom_headers(&raw);
    if state.headers_as_properties {
        json["singleValueExtendedProperties"] = custom
            .iter()
            .map(|(name, value)| {
                json!({ "id": format!("String {} Name {}", super::INTERNET_HEADERS, name.to_ascii_lowercase()), "value": value })
            })
            .collect();
    } else {
        json["internetMessageHeaders"] = custom
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect();
    }
    state.mime.insert(id.clone(), raw);
    state.messages.insert(
        id.clone(),
        FakeMessage {
            folder,
            json: json.clone(),
            version,
            deleted: false,
            left: Vec::new(),
        },
    );
    (201, Vec::new(), json)
}

/// The `X-` headers of `raw`'s header section, unfolded.
fn custom_headers(raw: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(raw);
    let head = text.split("\r\n\r\n").next().unwrap_or_default();
    head.lines()
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.len() > 2 && name[..2].eq_ignore_ascii_case("x-"))
                .then(|| (name.to_owned(), value.trim().to_owned()))
        })
        .collect()
}

/// `copy`: a new item in the destination with the same fields, MIME and attachments.
fn copy_message(state: &mut MailState, id: &str, body: &Value) -> Reply {
    let destination = body
        .get("destinationId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(folder) = super::resolve(state, destination) else {
        return error(400, "ErrorInvalidIdMalformed");
    };
    let Some(source) = state.messages.get(id).filter(|m| !m.deleted).cloned() else {
        return error(404, "ErrorItemNotFound");
    };
    state.version += 1;
    let version = state.version;
    let new = format!("copy-{}", state.messages.len() + 1);
    let mut json = source.json;
    json["id"] = new.clone().into();
    json["parentFolderId"] = folder.clone().into();
    json["createdDateTime"] = super::clock(version).into();
    json["lastModifiedDateTime"] = super::clock(version).into();
    if let Some(raw) = state.mime.get(id).cloned() {
        state.mime.insert(new.clone(), raw);
    }
    if let Some(files) = state.attachments.get(id).cloned() {
        state.attachments.insert(new.clone(), files);
    }
    state.messages.insert(
        new,
        FakeMessage {
            folder,
            json: json.clone(),
            version,
            deleted: false,
            left: Vec::new(),
        },
    );
    (201, Vec::new(), json)
}

/// A draft that can still change: not sent, not removed.
fn draft<'a>(state: &'a mut MailState, id: &str) -> Option<&'a mut FakeMessage> {
    state
        .messages
        .get_mut(id)
        .filter(|m| !m.deleted && m.json["isDraft"] == true)
}

fn add_attachment(state: &mut MailState, id: &str, body: &Value) -> Reply {
    if body.to_string().len() > MAX_SEND_REQUEST {
        return error(413, "RequestEntityTooLarge");
    }
    let Some(bytes) = body
        .get("contentBytes")
        .and_then(Value::as_str)
        .and_then(|b| STANDARD.decode(b).ok())
    else {
        return error(400, "ErrorInvalidRequest");
    };
    if draft(state, id).is_none() {
        return error(404, "ErrorItemNotFound");
    }
    let attachment = FakeAttachment {
        bytes,
        uploaded: false,
        ..attachment_of(body)
    };
    state
        .attachments
        .entry(id.into())
        .or_default()
        .push(attachment);
    (201, Vec::new(), json!({ "id": "att" }))
}

/// The fields of a `fileAttachment` or an `AttachmentItem`.
fn attachment_of(item: &Value) -> FakeAttachment {
    let text = |name: &str| item.get(name).and_then(Value::as_str).map(str::to_owned);
    FakeAttachment {
        name: text("name").unwrap_or_default(),
        content_type: text("contentType").unwrap_or_default(),
        content_id: text("contentId"),
        inline: item.get("isInline").and_then(Value::as_bool) == Some(true),
        bytes: Vec::new(),
        uploaded: true,
    }
}

fn create_upload(state: &mut MailState, id: &str, body: &Value) -> Reply {
    let item = body.get("AttachmentItem").unwrap_or(&Value::Null);
    let size = item.get("size").and_then(Value::as_u64).unwrap_or(0) as usize;
    if size < MIN_UPLOAD {
        return error(400, "ErrorAttachmentSizeShouldNotBeLessThanMinimumSize");
    }
    if draft(state, id).is_none() {
        return error(404, "ErrorItemNotFound");
    }
    state.sessions_made += 1;
    let session = format!("s-{}", state.sessions_made);
    state.uploads.insert(
        session.clone(),
        Upload {
            message: id.into(),
            size,
            attachment: attachment_of(item),
        },
    );
    (
        201,
        Vec::new(),
        json!({
            "uploadUrl": format!(
                "https://outlook.office.com/api/v2.0/me/messages/{id}/AttachmentSessions/{session}?authtoken={UPLOAD_TOKEN}"
            ),
            "expirationDateTime": "2026-11-21T09:00:00Z",
            "nextExpectedRanges": ["0-"],
        }),
    )
}

/// A `PUT` of a byte range to an upload session, or `None` when the request is not one. It
/// needs the session's own token in the link and no `Authorization` header; the range starts
/// where the bytes so far end; at most [`MAX_SEND_REQUEST`] bytes. The last range adds the
/// attachment to the draft (201 with `Location`); the others give `nextExpectedRanges`.
pub(super) fn upload(state: &mut MailState, request: &Request) -> Option<Reply> {
    let path = request.url.path().strip_prefix("/api/v2.0/me/messages/")?;
    let [message, "AttachmentSessions", session] = path.split('/').collect::<Vec<_>>()[..] else {
        return None;
    };
    if request.method.as_str() != "PUT" {
        return Some(error(405, "ErrorInvalidRequest"));
    }
    if request.headers.contains_key("authorization") {
        state.uploads_with_token += 1;
        return Some(error(400, "ErrorInvalidRequest"));
    }
    let token = request
        .url
        .query_pairs()
        .any(|(k, v)| k == "authtoken" && v == UPLOAD_TOKEN);
    if !token {
        return Some(error(401, "ErrorAccessDenied"));
    }
    if request.body.len() > MAX_SEND_REQUEST {
        return Some(error(413, "RequestEntityTooLarge"));
    }
    let range = request
        .headers
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes "))
        .and_then(|v| {
            let (span, total) = v.split_once('/')?;
            let (from, to) = span.split_once('-')?;
            Some((
                from.parse::<usize>().ok()?,
                to.parse::<usize>().ok()?,
                total.parse::<usize>().ok()?,
            ))
        });
    let Some(upload) = state
        .uploads
        .get_mut(session)
        .filter(|u| u.message == message)
    else {
        return Some(error(404, "ErrorItemNotFound"));
    };
    let next = upload.attachment.bytes.len();
    let fits = range.is_some_and(|(from, to, total)| {
        from == next && to + 1 == from + request.body.len() && total == upload.size
    });
    if !fits {
        return Some(error(416, "ErrorInvalidRange"));
    }
    let mut body = &request.body[..];
    if state.short_puts > 0 && body.len() > 1 {
        state.short_puts -= 1;
        body = &body[..body.len() / 2];
    }
    let upload = state.uploads.get_mut(session).expect("the session");
    upload.attachment.bytes.extend_from_slice(body);
    let reply = if upload.attachment.bytes.len() < upload.size {
        let next = upload.attachment.bytes.len();
        ok(json!({ "nextExpectedRanges": [format!("{next}-")] }))
    } else {
        let upload = state.uploads.remove(session).expect("the session");
        if draft(state, &upload.message).is_none() {
            return Some(error(404, "ErrorItemNotFound"));
        }
        state
            .attachments
            .entry(upload.message.clone())
            .or_default()
            .push(upload.attachment);
        (
            201,
            vec![(
                "Location",
                format!(
                    "https://outlook.office.com/api/v2.0/me/messages/{message}/Attachments/att"
                ),
            )],
            Value::Null,
        )
    };
    Some(lose(state, reply))
}

/// `send`: the draft goes out and moves to Sent Items, with its id.
fn send_draft(state: &mut MailState, id: &str) -> Reply {
    if std::mem::take(&mut state.draft_gone_at_send)
        && let Some(message) = draft(state, id)
    {
        message.deleted = true;
    }
    state.version += 1;
    let version = state.version;
    let Some(message) = draft(state, id) else {
        return error(404, "ErrorItemNotFound");
    };
    let from = std::mem::replace(&mut message.folder, SENT.into());
    message.left.push((from, version));
    message.json["parentFolderId"] = SENT.into();
    message.json["isDraft"] = false.into();
    message.version = version;
    let raw = state.mime.get(id).cloned().unwrap_or_default();
    state.sent.push(raw);
    (202, Vec::new(), Value::Null)
}

/// `permanentDelete`: the message is in no folder any more. With `folder`, only a message there.
fn remove(state: &mut MailState, id: &str, folder: Option<&str>) -> Reply {
    if state.refused_deletes > 0 {
        state.refused_deletes -= 1;
        return error(503, "ServiceUnavailable");
    }
    let here = |m: &FakeMessage| !m.deleted && folder.is_none_or(|f| m.folder == f);
    if !state.messages.get(id).is_some_and(here) {
        return error(404, "ErrorItemNotFound");
    }
    state.delete(id);
    (204, Vec::new(), Value::Null)
}

fn patch(state: &mut MailState, id: &str, body: &Value) -> Reply {
    state.version += 1;
    let version = state.version;
    let Some(message) = state.messages.get_mut(id).filter(|m| !m.deleted) else {
        return error(404, "ErrorItemNotFound");
    };
    if let Some(read) = body.get("isRead").and_then(Value::as_bool) {
        message.json["isRead"] = read.into();
    }
    if let Some(status) = body.pointer("/flag/flagStatus").and_then(Value::as_str) {
        message.json["flag"] = json!({ "flagStatus": status });
    }
    message.version = version;
    ok(message.json.clone())
}

fn move_message(state: &mut MailState, id: &str, body: &Value) -> Reply {
    let destination = body
        .get("destinationId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let folder = state.folders.iter().find(|f| {
        f.id == destination
            || f.well_known
                .is_some_and(|w| w.eq_ignore_ascii_case(destination))
    });
    let Some(folder) = folder.map(|f| f.id.clone()) else {
        return error(400, "ErrorInvalidIdMalformed");
    };
    state.version += 1;
    let version = state.version;
    let Some(message) = state.messages.get_mut(id).filter(|m| !m.deleted) else {
        return error(404, "ErrorItemNotFound");
    };
    if message.folder != folder {
        let from = std::mem::replace(&mut message.folder, folder.clone());
        message.left.push((from, version));
        message.json["parentFolderId"] = folder.into();
        message.version = version;
    }
    (201, Vec::new(), message.json.clone())
}

/// `sendMail` with a MIME body.
fn send_mail(state: &mut MailState, request: &Request) -> Reply {
    if request.body.len() > MAX_SEND_REQUEST {
        return error(413, "RequestEntityTooLarge");
    }
    let header = |name: &str| {
        request
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    };
    if header("authorization").strip_prefix("Bearer ") == Some(NO_SEND_TOKEN) {
        return error(403, "ErrorAccessDenied");
    }
    if !header("content-type").starts_with("text/plain") {
        return error(400, "ErrorInvalidRequest");
    }
    let Ok(raw) = decode_mime(&request.body) else {
        return error(400, "ErrorMimeContentInvalidBase64String");
    };
    take(state, raw);
    (202, Vec::new(), Value::Null)
}

/// Exchange took `raw`: it is sent, and its one copy is in Sent Items.
pub(super) fn take(state: &mut MailState, raw: Vec<u8>) {
    state.version += 1;
    let version = state.version;
    let id = format!("sent-{}", state.sent.len() + 1);
    let json = summary(&id, SENT, &raw);
    state.mime.insert(id.clone(), raw.clone());
    state.messages.insert(
        id,
        FakeMessage {
            folder: SENT.into(),
            json,
            version,
            deleted: false,
            left: Vec::new(),
        },
    );
    state.sent.push(raw);
}

/// The message `id` in `folder` as Graph lists it, with the subject and Message-ID of `raw`.
fn summary(id: &str, folder: &str, raw: &[u8]) -> Value {
    let field = |name: &str| {
        let text = String::from_utf8_lossy(raw);
        let head = text.split("\r\n\r\n").next().unwrap_or_default().to_owned();
        head.lines().find_map(|line| {
            let (n, value) = line.split_once(':')?;
            n.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
    };
    json!({
        "id": id,
        "parentFolderId": folder,
        "conversationId": format!("conv-{id}"),
        "internetMessageId": field("Message-ID").unwrap_or_else(|| format!("<{id}@example.com>")),
        "subject": field("Subject").unwrap_or_default(),
        "from": { "emailAddress": { "name": "Lina", "address": "lina@example.com" } },
        "toRecipients": [ { "emailAddress": { "name": "Sam", "address": "sam@example.com" } } ],
        "sentDateTime": "2026-11-20T09:00:00Z",
        "receivedDateTime": "2026-11-20T09:00:00Z",
        "isRead": true,
        "isDraft": false,
        "flag": { "flagStatus": "notFlagged" },
        "bodyPreview": ""
    })
}
