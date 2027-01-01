//! `Action::Delete`: Messages leave Trash and Spam for good, many of them in one call.
//!
//! Nothing brings them back, so each step looks before it removes. Only the person's own Trash and
//! Spam and the folders inside that Trash lose mail, never a folder of a team or of another person.
//! The last look and the removal happen while the mailbox stays open: a UID names the same message
//! all that time, and a message that another app takes out meanwhile has a new UID elsewhere.
//!
//! One command is for many Messages, but each one keeps its own answer.

use std::collections::{BTreeSet, HashMap, HashSet};

use hyperbox_core::bins::Bins;
use hyperbox_core::contract::model::FolderRole;
use hyperbox_core::contract::source::Applied;
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::groups::stops_account;
use hyperbox_mime::headers;

use crate::actions::open_mailbox;
use crate::cursor::parse_remote_id;
use crate::folders::Tree;
use crate::gmail;
use crate::marks::of_server;
use crate::session::{Session, has_code};
use crate::sync::{Copies, Copy, copies_opened};
use crate::uidset::{UidSet, chunks};

pub(crate) type Results = [Option<Result<Applied>>];

/// A Message of the group.
struct Mail {
    /// The place of its result.
    at: usize,
    uid: u32,
    message_id: Option<String>,
    /// A copy in another bin went.
    deleted: bool,
    /// Why a copy in another bin is perhaps still there.
    unsure: Option<Error>,
}

/// The Messages whose ids name one mailbox.
struct Home<'a> {
    path: &'a str,
    uidvalidity: u32,
    mails: Vec<Mail>,
}

/// Removes every copy of each Message in Trash and Spam: one result for each id, in the same order.
/// `Gone` when the id named one of these copies; `Unchanged` when it names a copy in another
/// folder, which stays. A Message without a copy in the two goes out of the folder inside Trash
/// that its id names, and only out of that one.
///
/// After an error of the account or of the connection, a Message without an end gets this error:
/// the queue sends it again.
pub(crate) async fn delete_all(session: &mut Session, remote_ids: &[&str]) -> Vec<Result<Applied>> {
    let mut results = vec![None; remote_ids.len()];
    let stop = run(session, remote_ids, &mut results).await.err();
    let stop = stop.map(of_server);
    results
        .into_iter()
        .map(|result| result.or_else(|| stop.clone().map(Err)))
        .map(|result| result.expect("only a stop leaves a delete out"))
        .collect()
}

async fn run(session: &mut Session, remote_ids: &[&str], results: &mut Results) -> Result<()> {
    if !session.has("UIDPLUS") {
        results.fill(Some(Err(Error::Rejected(
            "This mail server cannot delete one message forever. Delete it on the website of the provider.".into(),
        ))));
        return Ok(());
    }
    let Tree {
        mailboxes, no_mail, ..
    } = session.tree().await?;
    let namespaces = session.namespaces().await?;
    let (mut own, others): (Vec<_>, Vec<_>) =
        mailboxes.into_iter().partition(|f| namespaces.own(f));
    let shared: Vec<_> = others
        .iter()
        .filter(|f| matches!(f.role, Some(FolderRole::Trash | FolderRole::Spam)))
        .collect();
    // A place that holds no mail can be between Trash and a Folder in it.
    own.extend(no_mail);
    let Bins { special, in_trash } = Bins::of(&own);
    let bins: Vec<&str> = special.iter().map(String::as_str).collect();
    let is_in_trash = |path: &str| in_trash.iter().any(|f| f == path);

    let mut labeled = Vec::new();
    let mut homes: Vec<Home> = Vec::new();
    for (at, remote_id) in remote_ids.iter().enumerate() {
        if session.gmail()
            && let Some(id) = gmail::id(remote_id)
        {
            labeled.push((at, id));
            continue;
        }
        let Some((path, uidvalidity, uid)) = parse_remote_id(remote_id) else {
            results[at] = Some(Ok(Applied::Unknown));
            continue;
        };
        let mail = Mail {
            at,
            uid,
            message_id: None,
            deleted: false,
            unsure: None,
        };
        let same = |home: &&mut Home| home.path == path && home.uidvalidity == uidvalidity;
        match homes.iter_mut().find(same) {
            Some(home) => home.mails.push(mail),
            None => homes.push(Home {
                path,
                uidvalidity,
                mails: vec![mail],
            }),
        }
    }
    if !labeled.is_empty() {
        gmail::delete_all(session, &labeled, &bins, results).await?;
    }

    for home in &mut homes {
        let in_bin = bins.contains(&home.path) || is_in_trash(home.path);
        let looked = home.look(session, in_bin, results).await;
        home.keep(session, looked, results)?;
    }
    for bin in &bins {
        empty_of_copies(session, bin, &mut homes, results).await?;
    }
    for home in &mut homes {
        let in_trash = is_in_trash(home.path);
        if in_trash {
            home.leave_trash_first(results);
        }
        if in_trash || bins.contains(&home.path) {
            // The copies that the ids name go last: after a failure an id still names its Message.
            let removed = home.remove(session, results).await;
            home.keep(session, removed, results)?;
        } else {
            let shared = shared.iter().any(|f| f.remote_id == home.path);
            home.stay(shared, results);
        }
    }
    Ok(())
}

impl Home<'_> {
    /// An error that is only about this mailbox is the answer for its Messages that have none.
    fn keep(&self, session: &Session, ended: Result<()>, results: &mut Results) -> Result<()> {
        let error = match ended {
            Ok(()) => return Ok(()),
            Err(error) if stops_account(&error) || !session.usable() => return Err(error),
            Err(error) => error,
        };
        let result = match error {
            Error::NotFound(_) => Ok(Applied::Unknown),
            error => Err(of_server(error)),
        };
        for mail in &self.mails {
            results[mail.at].get_or_insert_with(|| result.clone());
        }
        Ok(())
    }

    /// Reads the Message-IDs, which name the copies in the bins.
    async fn look(
        &mut self,
        session: &mut Session,
        in_bin: bool,
        results: &mut Results,
    ) -> Result<()> {
        open_mailbox(session, self.path, self.uidvalidity, true).await?;
        let uids: UidSet = self.mails.iter().map(|mail| mail.uid).collect();
        let answer = session
            .uid_list(
                &uids.to_string(),
                "(UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])",
            )
            .await?;
        // Another client can change flags meanwhile: such a line has no header.
        let mut named: HashMap<u32, Option<Vec<u8>>> = HashMap::new();
        for message in answer.messages {
            let header = named.entry(message.uid).or_default();
            *header = header.take().or(message.header);
        }
        for mail in &mut self.mails {
            match named.get(&mail.uid) {
                None => results[mail.at] = Some(Ok(Applied::Unknown)),
                // Without its Message-ID the copy in the trash stays unseen.
                Some(None) if !in_bin => {
                    results[mail.at] = Some(Err(retry(
                        "The server sent a message that Hyperbox cannot read",
                    )));
                }
                Some(header) => {
                    mail.message_id = header.as_deref().and_then(headers::message_id);
                }
            }
        }
        Ok(())
    }

    /// This mailbox is inside Trash. A Message that was in Trash or Spam too left only these.
    fn leave_trash_first(&self, results: &mut Results) {
        for mail in self.mails.iter().filter(|mail| mail.deleted) {
            results[mail.at].get_or_insert(Ok(Applied::Unchanged));
        }
    }

    /// Removes the copies in this mailbox, which is a bin or inside Trash.
    async fn remove(&mut self, session: &mut Session, results: &mut Results) -> Result<()> {
        self.mails.retain(|mail| results[mail.at].is_none());
        if self.mails.is_empty() {
            return Ok(());
        }
        let mailbox = open_mailbox(session, self.path, self.uidvalidity, true).await?;
        let ids: Vec<&str> = (self.mails.iter())
            .filter_map(|mail| mail.message_id.as_deref())
            .collect();
        let copies = copies_opened(session, &mailbox, &ids).await?;
        let copies = by_message_id(copies.unwrap_or_default());
        let of = |mail: &Mail| -> &[u32] {
            let copies = mail.message_id.as_ref().and_then(|id| copies.get(id));
            copies.map_or(&[], Vec::as_slice)
        };
        // One without a Message-ID, or the server cannot search for one.
        let unseen: UidSet = (self.mails.iter())
            .filter(|mail| !of(mail).contains(&mail.uid))
            .map(|mail| mail.uid)
            .collect();
        let present = match unseen.is_empty() {
            true => BTreeSet::new(),
            false => session.uid_present(&unseen.to_string()).await?,
        };
        let mut leaving = Vec::new();
        for mail in &self.mails {
            let mut uids = of(mail).to_vec();
            if !uids.contains(&mail.uid) {
                if !present.contains(&mail.uid) {
                    results[mail.at] = Some(Ok(Applied::Unknown));
                    continue;
                }
                uids.push(mail.uid);
            }
            leaving.push((mail.at, uids));
        }
        let all = leaving.iter().flat_map(|(_, uids)| uids).copied().collect();
        let mut removal = Removal::default();
        let ended = removal.run(session, &all).await;
        for (at, uids) in leaving {
            results[at] = removal.end(&uids).map(|end| end.map(|()| Applied::Gone));
        }
        ended
    }

    /// The Messages of a mailbox that is not a bin of the person: what they have here stays.
    fn stay(&mut self, shared: bool, results: &mut Results) {
        for mail in &mut self.mails {
            results[mail.at].get_or_insert_with(|| match mail.unsure.take() {
                _ if mail.deleted => Ok(Applied::Unchanged),
                Some(error) => Err(error),
                None if shared => Err(Error::Rejected(
                    "Hyperbox deletes forever only in your own trash, and this message is in the trash of a shared folder. Delete it on the website of the provider.".into(),
                )),
                None => Ok(Applied::Unchanged),
            });
        }
    }
}

/// Removes from `bin` the copies of the Messages that have their home in another mailbox.
async fn empty_of_copies(
    session: &mut Session,
    bin: &str,
    homes: &mut [Home<'_>],
    results: &mut Results,
) -> Result<()> {
    let mut asked: HashMap<String, Vec<&mut Mail>> = HashMap::new();
    for home in homes.iter_mut().filter(|home| home.path != bin) {
        for mail in &mut home.mails {
            if results[mail.at].is_none()
                && let Some(id) = mail.message_id.clone()
            {
                asked.entry(id).or_default().push(mail);
            }
        }
    }
    if asked.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = asked.keys().map(String::as_str).collect();
    let found = match find_copies(session, bin, &ids).await {
        Ok(Copies::Found(copies)) => by_message_id(copies),
        Ok(unsure) => {
            let error = match unsure {
                Copies::Refused => Error::Rejected(
                    "Hyperbox cannot find this message in the trash of this mail server. Delete it on the website of the provider.".into(),
                ),
                _ => retry("The server did not open Trash or Spam"),
            };
            for mail in asked.into_values().flatten() {
                mail.unsure = Some(error.clone());
            }
            return Ok(());
        }
        Err(error) if stops_account(&error) || !session.usable() => return Err(error),
        Err(error) => {
            for mail in asked.into_values().flatten() {
                results[mail.at] = Some(Err(of_server(error.clone())));
            }
            return Ok(());
        }
    };
    let mut removal = Removal::default();
    let ended = removal
        .run(session, &found.values().flatten().copied().collect())
        .await;
    for (id, uids) in &found {
        for mail in asked.get_mut(id).into_iter().flatten() {
            match removal.end(uids) {
                Some(Ok(())) => mail.deleted = true,
                Some(Err(error)) => results[mail.at] = Some(Err(error)),
                None => {
                    if let Err(error) = &ended {
                        results[mail.at] = Some(Err(of_server(error.clone())));
                    }
                }
            }
        }
    }
    match ended {
        Err(error) if stops_account(&error) || !session.usable() => Err(error),
        _ => Ok(()),
    }
}

/// The messages in `path` with one of the Message-IDs. The mailbox stays open to change it.
async fn find_copies(session: &mut Session, path: &str, ids: &[&str]) -> Result<Copies> {
    let Some(mailbox) = session.try_select(path).await? else {
        return Ok(Copies::Unopened);
    };
    Ok(match copies_opened(session, &mailbox, ids).await? {
        Some(copies) => Copies::Found(copies),
        None => Copies::Refused,
    })
}

fn by_message_id(copies: Vec<Copy>) -> HashMap<String, Vec<u32>> {
    let mut uids: HashMap<String, Vec<u32>> = HashMap::new();
    for copy in copies {
        uids.entry(copy.message_id).or_default().push(copy.uid);
    }
    uids
}

/// What became of the messages that leave the open mailbox.
#[derive(Default)]
pub(crate) struct Removal {
    gone: HashSet<u32>,
    stay: HashMap<u32, Error>,
}

impl Removal {
    /// [`Session::delete`] in parts of a safe size, and a look after each that the messages are
    /// gone. The ones that stay lose the mark `\Deleted` again: another app removes what has the
    /// mark. A part that the server refuses goes again in two halves until the refused message is
    /// alone.
    ///
    /// `Err`: an error that is not about these messages. The ones that are left have no end.
    pub(crate) async fn run(&mut self, session: &mut Session, uids: &UidSet) -> Result<()> {
        let uids: Vec<u32> = uids.iter().collect();
        let mut parts: Vec<Vec<u32>> = chunks(&uids).map(<[u32]>::to_vec).collect();
        parts.reverse();
        while let Some(mut part) = parts.pop() {
            let set: UidSet = part.iter().copied().collect();
            let refused = match session.delete(&set).await {
                Ok(()) => None,
                Err(error) if stops_account(&error) || !session.usable() => return Err(error),
                Err(error) => Some(error),
            };
            let looked = session.uid_present(&set.to_string()).await;
            let there = match &looked {
                Ok(there) => there.iter().copied().collect(),
                Err(_) => set,
            };
            if !there.is_empty()
                && session.usable()
                && let Err(e) = session
                    .uid_store(&there, "-FLAGS.SILENT", &["\\Deleted"])
                    .await
            {
                log::warn!("IMAP: messages that stay keep the mark \\Deleted: {e}");
            }
            looked.map_err(of_server)?;
            part.retain(|uid| {
                let stays = there.contains(*uid);
                if !stays {
                    self.gone.insert(*uid);
                }
                stays
            });
            let error = match refused {
                _ if part.is_empty() => continue,
                // The server cannot do it now, and the next messages would get the same answer.
                Some(error) if !matches!(error, Error::Rejected(_)) => return Err(error),
                Some(error) => error,
                // Without the right to delete here, a server can answer OK and do nothing
                // (RFC 4314 §4).
                None => {
                    self.refuse(part, &Error::Rejected(
                        "This mail server does not let Hyperbox delete mail from this folder. Delete it on the website of the provider.".into(),
                    ));
                    continue;
                }
            };
            // The server gives this answer for each message.
            if matches!(&error, Error::Rejected(text) if has_code(text, &["NOPERM"])) {
                parts.push(part);
                self.refuse(parts.concat(), &error);
                return Ok(());
            }
            if part.len() == 1 {
                self.refuse(part, &error);
            } else {
                let second = part.split_off(part.len() / 2);
                parts.extend([second, part]);
            }
        }
        Ok(())
    }

    fn refuse(&mut self, uids: Vec<u32>, error: &Error) {
        self.stay
            .extend(uids.into_iter().map(|uid| (uid, error.clone())));
    }

    /// The end of a Message with these copies. `None`: nobody knows what became of one of them.
    pub(crate) fn end(&self, uids: &[u32]) -> Option<Result<()>> {
        if let Some(error) = uids.iter().find_map(|uid| self.stay.get(uid)) {
            return Some(Err(error.clone()));
        }
        uids.iter()
            .all(|uid| self.gone.contains(uid))
            .then_some(Ok(()))
    }
}

pub(crate) fn retry(message: &str) -> Error {
    Error::Server {
        message: message.into(),
        retry_after: None,
    }
}
