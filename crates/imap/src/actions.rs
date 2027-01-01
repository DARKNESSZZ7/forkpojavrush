//! `apply` and `attachment`: finding a Message by its `remote_id` and changing it.
//!
//! A `remote_id` names its mailbox (`"<mailbox>/<uidvalidity>:<uid>"`, module `cursor`), so
//! each action opens that mailbox and checks its UIDVALIDITY.

use crate::gmail;

use base64::Engine;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use hyperbox_core::contract::source::{Action, Applied, Change};
use hyperbox_core::contract::{Error, Result};
use imap_proto::{BodyStructure, ContentEncoding};

use crate::cursor::parse_remote_id;
use crate::delete::delete_all;
use crate::marks::{self, CopyMarks};
use crate::moves::move_all;
use crate::session::{Budget, Mailbox, Session, says_nonexistent};
use crate::sync::{Copies, copies_in};
use hyperbox_mime::headers;

/// Does the action and says what became of the Message's `remote_id` (see [`move_all`]).
/// A flag change and a Gmail label change keep the id.
pub(crate) async fn apply(
    session: &mut Session,
    copies: &mut CopyMarks,
    action: &Action,
) -> Result<Applied> {
    match action {
        Action::SetFlags { remote_id, changes } => {
            marks::mark(session, copies, &[(remote_id, *changes)])
                .await
                .pop()
                .expect("one result for one mark")
        }
        Action::Move { .. } | Action::Trash { .. } => move_all(session, copies, &[action])
            .await
            .pop()
            .expect("one result for one move"),
        Action::Delete { remote_id } => delete_all(session, &[remote_id])
            .await
            .pop()
            .expect("one result for one delete"),
    }
}

/// Re-read a legacy action's target even when it predates the sync window. The canonical
/// UID owns the flags. Reuse the normal exact Message-ID copy search to confirm membership.
pub(crate) async fn recheck(session: &mut Session, ids: &[String]) -> Result<Vec<Change>> {
    let mailboxes = session.list().await?;
    let mut changes = Vec::new();
    for remote in ids {
        if session.gmail()
            && let Some(id) = gmail::id(remote)
        {
            changes.extend(gmail::recheck(session, id, None).await?);
            continue;
        }
        let (home, uid) = match open(session, remote, false).await {
            Ok(location) => location,
            // A lost canonical UID may still have copies. Let account sync resolve it.
            Err(Error::NotFound(_)) => continue,
            // The mailbox is closed, broken or busy. The next sync asks again.
            Err(
                Error::Rejected(_)
                | Error::Server {
                    retry_after: None, ..
                },
            ) if session.usable() => continue,
            Err(error) => return Err(error),
        };
        let items = "(UID FLAGS BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])";
        let answer = match session
            .uid_fetch(&uid.to_string(), items, None, Budget::Listing)
            .await
        {
            Ok(answer) => answer,
            Err(e) => {
                session.refused(e).await?;
                continue;
            }
        };
        let Some(message) = answer.messages.iter().find(|message| message.uid == uid) else {
            continue;
        };
        if let Some(flags) = message.flags {
            changes.push(Change::Flags {
                remote_id: remote.clone(),
                flags,
            });
        }
        let (mut paths, mut marked) = (Vec::new(), Vec::new());
        if message.marked {
            marked.push(home.clone());
        } else {
            paths.push(home.clone());
        }
        let mut complete = true;
        // The sync joins copies by their Message-ID: a message without one has no other copy.
        if let Some(header) = message
            .header
            .as_deref()
            .and_then(headers::message_id)
            .filter(|id| id.bytes().all(|b| (0x20..0x7f).contains(&b)))
        {
            for folder in mailboxes.iter().filter(|f| f.remote_id != home) {
                let copies = match copies_in(session, &folder.remote_id, &[&header]).await {
                    Ok(copies) => copies,
                    // The mailbox opened, so the engine does not keep its copies by itself.
                    Err(e) => {
                        session.refused(e).await?;
                        Copies::Refused
                    }
                };
                match copies {
                    Copies::Found(copies) if copies.iter().any(|c| !c.marked) => {
                        paths.push(folder.remote_id.clone());
                    }
                    Copies::Found(copies) if !copies.is_empty() => {
                        marked.push(folder.remote_id.clone());
                    }
                    // A closed mailbox does not hold up the answer: the engine keeps the
                    // copies that the store has there.
                    Copies::Found(_) | Copies::Unopened => {}
                    Copies::Refused => {
                        complete = false;
                        break;
                    }
                }
            }
        }
        if complete {
            changes.push(Change::Folders {
                remote_id: remote.clone(),
                // As in the sync: a copy that waits for its expunge counts only alone.
                folders: if paths.is_empty() { marked } else { paths },
            });
        }
    }
    Ok(changes)
}

/// What a person reads of a message.
#[derive(Clone, Copy)]
pub(crate) enum Content<'a> {
    /// The complete message.
    Body,
    /// One part, by its IMAP section path.
    Attachment(&'a str),
}

impl Content<'_> {
    async fn fetch(self, session: &mut Session, remote_id: &str) -> Result<Vec<u8>> {
        match self {
            Self::Body => body(session, remote_id).await,
            Self::Attachment(part) => attachment(session, remote_id, part).await,
        }
    }
}

/// Reads from the message's own copy, or from another one when the server refuses that.
/// `copies` is what the last sync knows about messages in closed mailboxes
/// ([`crate::sync::ClosedCopies`]). An email that is left only in a closed mailbox is never
/// `NotFound`: nobody knows whether it is gone.
pub(crate) async fn read(
    session: &mut Session,
    remote_id: &str,
    content: Content<'_>,
    copies: Option<Option<String>>,
) -> Result<Vec<u8>> {
    let refused = match content.fetch(session, remote_id).await {
        Err(Error::NotFound(_)) if copies.is_some() => {
            Error::Rejected("the mailbox that holds the message does not open".into())
        }
        Err(
            e @ (Error::Rejected(_)
            | Error::Server {
                retry_after: None, ..
            }),
        ) if session.usable() => e,
        result => return result,
    };
    let Some(copy) = copies.flatten() else {
        return Err(refused);
    };
    match content.fetch(session, &copy).await {
        Err(Error::NotFound(_) | Error::Rejected(_)) => Err(refused),
        result => result,
    }
}

/// Read one complete message without marking it as seen.
async fn body(session: &mut Session, remote_id: &str) -> Result<Vec<u8>> {
    let (_, uid) = open(session, remote_id, false).await?;
    session
        .uid_fetch(&uid.to_string(), "(UID BODY.PEEK[])", None, Budget::Bodies)
        .await?
        .messages
        .into_iter()
        .find(|f| f.uid == uid)
        .and_then(|f| f.body)
        .ok_or_else(|| Error::NotFound("the message is gone".into()))
}

/// The bytes of one body part, decoded from its transfer encoding.
async fn attachment(session: &mut Session, remote_id: &str, part: &str) -> Result<Vec<u8>> {
    let not_found = || Error::NotFound(format!("the message has no part {part}"));
    let path: Vec<u32> = part
        .split('.')
        .map(|n| n.parse().ok().filter(|&n| n > 0))
        .collect::<Option<_>>()
        .ok_or_else(not_found)?;
    let (_, uid) = open(session, remote_id, false).await?;
    let items = format!("(UID BODYSTRUCTURE BODY.PEEK[{part}])");
    let answer = session
        .uid_fetch(&uid.to_string(), &items, None, Budget::Bodies)
        .await?;
    let fetched = answer.messages.into_iter().next().ok_or_else(not_found)?;
    let structure = fetched.structure.as_ref().ok_or_else(not_found)?;
    let encoding =
        encoding(find_part(structure, &path).ok_or_else(not_found)?).ok_or_else(not_found)?;
    let data = fetched.part.ok_or_else(not_found)?;
    decode(encoding, data).map_err(|e| Error::Parse(format!("part {part}: {e}")))
}

/// The part at an IMAP section path (RFC 3501 6.4.5): in a multipart, `n` is the nth child; a
/// single part is its own part 1; numbers after a `message/rfc822` part go into its message.
fn find_part<'a>(body: &'a BodyStructure<'a>, path: &[u32]) -> Option<&'a BodyStructure<'a>> {
    let (&n, rest) = path.split_first()?;
    let child = match body {
        BodyStructure::Multipart { bodies, .. } => bodies.get(usize::try_from(n - 1).ok()?)?,
        _ if n == 1 => body,
        _ => return None,
    };
    if rest.is_empty() {
        return Some(child);
    }
    match child {
        BodyStructure::Message { body, .. } => find_part(body, rest),
        BodyStructure::Multipart { .. } => find_part(child, rest),
        _ => None,
    }
}

fn encoding<'a>(part: &'a BodyStructure<'a>) -> Option<&'a ContentEncoding<'a>> {
    match part {
        BodyStructure::Basic { other, .. }
        | BodyStructure::Text { other, .. }
        | BodyStructure::Message { other, .. } => Some(&other.transfer_encoding),
        BodyStructure::Multipart { .. } => None,
    }
}

/// Takes data without padding and with stray bits at its end.
const BASE64: GeneralPurpose = base64_with(DecodePaddingMode::RequireNone);
/// Takes data with its padding, or whole without it.
const PADDED_BASE64: GeneralPurpose = base64_with(DecodePaddingMode::RequireCanonical);

const fn base64_with(padding: DecodePaddingMode) -> GeneralPurpose {
    GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(padding)
            .with_decode_allow_trailing_bits(true),
    )
}

/// A text after the base64 data is the footer of a gateway or a list. A longer text, or one with a
/// line of base64 this long, is data that would get lost.
const MAX_FOOTER: usize = 2048;
const MIN_LOST_LINE: usize = 40;

fn is_base64(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'+' || b == b'/'
}

fn base64(data: &[u8]) -> std::result::Result<Vec<u8>, String> {
    // RFC 2045 6.8: characters outside the alphabet are skipped, and `=` ends the data. Gateways
    // leave the padding out or add a text after it.
    let end = data.iter().position(|&b| b == b'=').unwrap_or(data.len());
    let (first, rest) = data.split_at(end);
    let mut clean: Vec<u8> = first.iter().copied().filter(|&b| is_base64(b)).collect();
    // One character left over holds no whole byte.
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    let mut bytes = BASE64.decode(clean).map_err(|e| e.to_string())?;
    let padding = rest.iter().take_while(|&&b| b == b'=').count();
    let footer = joined_base64(rest[padding..].trim_ascii(), &mut bytes);
    let lost_line = |line: &[u8]| {
        let line = line.trim_ascii();
        line.iter().all(|&b| is_base64(b) || b == b'=')
            && line.iter().filter(|&&b| b != b'=').count() >= MIN_LOST_LINE
    };
    if footer.len() > MAX_FOOTER || footer.split(|&b| b == b'\n').any(lost_line) {
        return Err("data after the end of the base64".into());
    }
    Ok(bytes)
}

/// Some programs join parts that each have their own padding. Adds the bytes of those that follow
/// the first, and returns the text after the last one. A line without padding counts when a line
/// with padding or the end of the text follows: a word of a footer can look like base64 too.
fn joined_base64<'a>(mut text: &'a [u8], bytes: &mut Vec<u8>) -> &'a [u8] {
    let (mut rest, mut unpadded) = (text, Vec::new());
    while !rest.is_empty() {
        let end = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
        let line = rest[..end].trim_ascii();
        rest = rest[end..].trim_ascii_start();
        let Some(part) = base64_line(line) else { break };
        unpadded.extend(part);
        if line.contains(&b'=') || rest.is_empty() {
            bytes.append(&mut unpadded);
            text = rest;
        }
    }
    text
}

/// The bytes of a line that is base64 from its start to its end, with padding anywhere in it.
fn base64_line(mut line: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    while !line.is_empty() {
        let end = line.iter().position(|&b| b == b'=');
        let (part, rest) = line.split_at_checked(end.map_or(line.len(), |at| (at / 4 + 1) * 4))?;
        bytes.extend(PADDED_BASE64.decode(part).ok()?);
        line = rest;
    }
    Some(bytes)
}

fn decode(encoding: &ContentEncoding<'_>, data: Vec<u8>) -> std::result::Result<Vec<u8>, String> {
    match encoding {
        ContentEncoding::Base64 => base64(&data),
        ContentEncoding::QuotedPrintable => Ok(quoted_printable(&data)),
        _ => Ok(data),
    }
}

/// RFC 2045 6.7: `=XX` is a byte, `=` at a line end joins lines. Bad escapes stay as they are.
fn quoted_printable(data: &[u8]) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] == b'=' {
            match (data.get(i + 1), data.get(i + 2)) {
                (Some(b'\r'), Some(b'\n')) => {
                    i += 3;
                    continue;
                }
                (Some(b'\n'), _) => {
                    i += 2;
                    continue;
                }
                (Some(&a), Some(&b)) => {
                    if let (Some(a), Some(b)) = (hex(a), hex(b)) {
                        out.push(a << 4 | b);
                        i += 3;
                        continue;
                    }
                }
                _ => {}
            }
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

/// Opens the mailbox that `remote_id` names (SELECT to change it, else EXAMINE). Returns its
/// path and the UID. A gone mailbox or a changed UIDVALIDITY is `NotFound`.
pub(crate) async fn open(
    session: &mut Session,
    remote_id: &str,
    write: bool,
) -> Result<(String, u32)> {
    if session.gmail()
        && let Some(id) = gmail::id(remote_id)
    {
        return gmail::locate(session, id, write)
            .await?
            .ok_or_else(not_found);
    }
    let (path, uidvalidity, uid) = parse_remote_id(remote_id).ok_or_else(not_found)?;
    open_mailbox(session, path, uidvalidity, write).await?;
    Ok((path.to_owned(), uid))
}

pub(crate) fn not_found() -> Error {
    Error::NotFound("no mailbox holds the message".into())
}

/// [`open`] for the mailbox of an id.
pub(crate) async fn open_mailbox(
    session: &mut Session,
    path: &str,
    uidvalidity: u32,
    write: bool,
) -> Result<Mailbox> {
    let mailbox = open_path(session, path, write).await?;
    if mailbox.uidvalidity != uidvalidity {
        return Err(not_found());
    }
    Ok(mailbox)
}

/// Opens a mailbox by its path. `NotFound` when the server does not have it any more.
pub(crate) async fn open_path(session: &mut Session, path: &str, write: bool) -> Result<Mailbox> {
    let opened = if write {
        session.select(path).await
    } else {
        session.examine(path).await
    };
    // An answer too large is the server's fault.
    // A mailbox that is there and does not open says nothing about its message.
    match opened {
        Err(Error::Rejected(refused)) if session.usable() => {
            Err(if is_gone(session, path, &refused).await? {
                not_found()
            } else if write {
                Error::Server {
                    message: refused,
                    retry_after: None,
                }
            } else {
                Error::Rejected(refused)
            })
        }
        other => other,
    }
}

/// Whether the mailbox that the server did not open is gone. Only NONEXISTENT (RFC 5530) or a
/// LIST without the mailbox says so: a server with a passing problem refuses it too, and its
/// messages are still there.
async fn is_gone(session: &mut Session, path: &str, refused: &str) -> Result<bool> {
    if says_nonexistent(refused) {
        return Ok(true);
    }
    let listed = session.list().await?;
    Ok(!listed.is_empty() && listed.iter().all(|f| f.remote_id != path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_garbage_parts() {
        for input in crate::fuzz::inputs(b"=\r\n09AFaz+/ \t", 5000) {
            let _ = quoted_printable(&input);
            let _ = decode(&ContentEncoding::Base64, input);
        }
    }

    #[test]
    fn decodes_quoted_printable() {
        assert_eq!(
            quoted_printable(b"caf=C3=A9 =\r\nau lait=3D"),
            "café au lait=".as_bytes()
        );
        assert_eq!(quoted_printable(b"a=zz=\nb="), b"a=zzb=");
    }

    #[test]
    fn decodes_base64_with_line_breaks() {
        let data = b"aGVs\r\nbG8=\r\n".to_vec();
        assert_eq!(decode(&ContentEncoding::Base64, data).unwrap(), b"hello");
    }

    /// RFC 2045 6.8: other characters are ignored, and the padding ends the data. Gateways and
    /// list servers send such parts, and the file did not open.
    #[test]
    fn decodes_base64_that_is_not_exact() {
        for (data, text) in [
            ("aGVsbG8", "hello"),
            ("aGVsbA=", "hell"),
            ("aGVsbG8h", "hello!"),
            ("aGVs\r\n--bG8=\r\n", "hello"),
            ("aGVsbG8=\r\n\r\nSent through the list\r\n", "hello"),
            ("aGVsbG8h\r\n====\r\nfooter\r\n", "hello!"),
            ("aGVsbH==", "hell"),
            ("", ""),
        ] {
            assert_eq!(
                decode(&ContentEncoding::Base64, data.into()),
                Ok(text.as_bytes().to_vec()),
                "{data:?}"
            );
        }
    }

    /// Some programs encode a file in pieces, each with its own padding: the pieces after the first
    /// were left out, and the file opened cut short.
    #[test]
    fn decodes_joined_base64() {
        for (data, text) in [
            ("aGVsbG8=aGVsbG8=", "hellohello"),
            ("aGVsbA==aGVsbA==", "hellhell"),
            ("aGVs\r\nbG8=\r\naGVs\r\nbG8=\r\n", "hellohello"),
            ("aGVsbG8=\r\naGVsbG8h\r\n", "hellohello!"),
            (
                "aGVsbG8=aGVsbG8=\r\n\r\nSent through the list\r\n",
                "hellohello",
            ),
            (
                "aGVsbG8=aGVsbG8=aGVsbG8h\r\nFor you only.\r\n",
                "hellohellohello!",
            ),
            ("aGVsbG8=\r\nConfidential\r\nFor you only.\r\n", "hello"),
        ] {
            assert_eq!(
                decode(&ContentEncoding::Base64, data.into()),
                Ok(text.as_bytes().to_vec()),
                "{data:?}"
            );
        }
    }

    /// What is no footer is lost data: an error, not a file that opens cut short.
    #[test]
    fn data_after_the_base64_is_an_error() {
        let with = |line: &str, times| format!("aGVsbG8=\r\n{}", line.repeat(times)).into_bytes();
        let footer = with("This mail is for you only.\r\n", 40);
        assert_eq!(decode(&ContentEncoding::Base64, footer).unwrap(), b"hello");
        let long = with("aGVs*bG8h*\r\n", 400);
        assert!(decode(&ContentEncoding::Base64, long).is_err());
        // A line of 75 characters, as no encoder with padding writes it.
        let odd = with(&format!("{}\r\n", "A".repeat(75)), 1);
        assert!(decode(&ContentEncoding::Base64, odd).is_err());
        // Padding at a place where no encoder puts it.
        let padded = with(&format!("{}=\r\n", "A".repeat(74)), 1);
        assert!(decode(&ContentEncoding::Base64, padded).is_err());
        // A line of signs is part of a footer.
        let signs = with(&format!("{}\r\nFor you only.\r\n", "=".repeat(70)), 1);
        assert_eq!(decode(&ContentEncoding::Base64, signs).unwrap(), b"hello");
    }
}
