//! `Action::Move` and `Action::Trash` for many Messages: one `UID MOVE` for a set of UIDs that go
//! from one mailbox to one other.
//!
//! COPYUID gives each Message its new id. Without it, or when the connection ends before the
//! answer, the target is searched for the same email: Message-ID, size and date. So a second try
//! never makes a second copy, and an id is never a guess.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use hyperbox_core::contract::model::FolderRole;
use hyperbox_core::contract::source::{Action, Applied, Change, Changes, RemoteFolder, SyncCursor};
use hyperbox_core::contract::{Error, Result};
use hyperbox_mime::headers;

mod removal;

use crate::actions::{not_found, open_mailbox};
use crate::cursor::{moved_id, parse_remote_id, remote_id_of};
use crate::folders::is_no_mailbox;
use crate::gmail;
use crate::limits::SearchForm;
use crate::marks::{CopyMarks, Members, entry, of_server};
use crate::session::{Budget, Fetched, Landed, Mailbox, Session, has_code, same_mailbox};
use crate::sync::{Copies, copies_in, copies_opened};
use crate::uidset::{UidSet, chunks};

/// What tells an email from another one with the same Message-ID.
const LOOK_ITEMS: &str =
    "(UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])";

/// So many emails refused one after the other for the quota: the others get the same answer.
const QUOTA_REFUSALS: usize = 3;

type Results = [Option<Result<Applied>>];

/// An email, wherever its copy is. A server keeps the size and the date of a copy.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Identity {
    message_id: String,
    size: u32,
    date: i64,
}

/// What the moves know since the last sync.
#[derive(Default)]
pub(crate) struct Recent {
    /// A sync was complete, so the state had each copy of its Messages.
    complete: bool,
    /// A move looked in each mailbox for the copy that names its Message, with no sync before it.
    /// The next moves leave this to the sync: after a restart, thousands can wait for it.
    looked: bool,
    /// Messages of a sync that goes on. Their other copies can come in its next pages.
    fresh: HashSet<String>,
    /// New ids of moved Messages without another copy.
    alone: HashSet<String>,
    /// Messages that got a copy.
    copied: HashSet<String>,
    /// Where the copies of a Message with several ones went, by the id that each had.
    landed: Arc<HashMap<String, String>>,
    /// Messages of a move without an end, by the id that they had: the email, and where it went.
    cut: HashMap<String, (Identity, String)>,
}

impl Recent {
    /// After a page of a sync, from the start of the state or `since` an earlier one. The last
    /// page knows what the moves before it did. A long sync has many pages, and a move between
    /// two of them must not search each mailbox for the emails that an earlier sync knew.
    pub(crate) fn synced(&mut self, since: Option<&SyncCursor>, page: &Changes) {
        if !page.more {
            *self = Self {
                complete: true,
                cut: std::mem::take(&mut self.cut),
                ..Self::default()
            };
            return;
        }
        self.complete &= since.is_some();
        for change in &page.changes {
            if let Change::Summary(mail) = change {
                self.fresh.insert(mail.remote_id.clone());
            }
        }
    }

    /// The mailboxes have other paths.
    pub(crate) fn repath(&mut self, moved: &HashMap<&str, &str>) {
        let new = |id: &String| moved_id(id, moved).unwrap_or_else(|| id.clone());
        for ids in [&mut self.fresh, &mut self.alone, &mut self.copied] {
            *ids = ids.iter().map(new).collect();
        }
        let landed = self.landed.iter().map(|(old, id)| (new(old), new(id)));
        self.landed = Arc::new(landed.collect());
        let cut = std::mem::take(&mut self.cut).into_iter();
        self.cut = cut
            .map(|(id, (email, to))| {
                let to = moved.get(to.as_str()).map_or(to, |to| (*to).to_owned());
                (new(&id), (email, to))
            })
            .collect();
    }

    /// The new ids of the copies that moved since the last complete sync, by the id before.
    pub(crate) fn landed(&self) -> Arc<HashMap<String, String>> {
        Arc::clone(&self.landed)
    }

    /// The id before the moves of each copy that has one ([`Self::landed`]).
    pub(crate) fn origins(&self) -> HashMap<&str, &str> {
        let landed = self.landed.iter();
        landed.map(|(old, new)| (&**new, &**old)).collect()
    }

    pub(crate) fn is_alone(&self, remote_id: &str) -> bool {
        self.alone.contains(remote_id) && !self.copied.contains(remote_id)
    }

    /// The state of the last sync has all copies of the Message.
    pub(crate) fn trusts(&self, remote_id: &str) -> bool {
        self.complete && !self.copied.contains(remote_id) && !self.fresh.contains(remote_id)
    }
}

/// What a move asks, the same for each Message of a group.
#[derive(Clone, Copy, PartialEq)]
enum Ask<'a> {
    Move {
        add: &'a [String],
        remove: &'a [String],
    },
    Trash,
}

/// Which copies a move takes, and what it does when a mailbox in `remove` refuses
/// `UID SEARCH HEADER Message-ID`.
#[derive(Clone, Copy, PartialEq)]
enum Takes {
    /// `Action::Move`: the copies in `remove`. The refusal rejects the action, because the caller
    /// explicitly named the folder to leave.
    Named,
    /// `Action::Trash`: the copies in `remove`, the person's own mailboxes. It skips a mailbox
    /// that cannot be searched, and still moves the copy that the id names.
    Own,
    /// `Action::Trash` when the id names a copy that is not the person's own. That copy goes only
    /// when they have no other one, so a mailbox that cannot be searched rejects the action.
    OwnElseHome,
}

#[derive(Debug, Clone, PartialEq)]
struct Place {
    path: String,
    /// `None` for a copy that a search found a moment ago.
    uidvalidity: Option<u32>,
    uid: u32,
}

impl Place {
    fn id(&self) -> Option<String> {
        Some(remote_id_of(&self.path, self.uidvalidity?, self.uid))
    }
}

/// A Message of the moves.
struct Mail<'a> {
    /// Its place in the results.
    at: usize,
    remote_id: &'a str,
    ask: Ask<'a>,
    /// The copy that names it.
    own: Place,
    /// An interrupted move took it here from the mailbox of its id.
    landed: bool,
    message_id: Option<String>,
    identity: Option<Identity>,
    /// Another app deleted the own copy and expunges it later.
    marked: bool,
    /// Its own copy leaves its mailbox.
    leaves: bool,
    /// The copies that go. The own one is the first.
    copies: Vec<Place>,
    /// The new mailboxes. The first ones get the copies that go, the others get a new copy.
    targets: Vec<&'a str>,
    /// Another copy stays, or can be there: the id of the Message now is not known.
    elsewhere: bool,
    /// The target can have this copy already, from an interrupted move or from before it.
    twin: bool,
    /// The last sync does not say where its other copies are, so the server must.
    unknown: bool,
    /// Where the own copy is after the move.
    moved: Option<Place>,
    /// The other copies that moved: the id before and after.
    others: Vec<(String, String)>,
}

impl Mail<'_> {
    /// Another email of its first mailbox is not its copy: it left that one already.
    fn left(&self, path: &str) -> bool {
        self.landed && parse_remote_id(self.remote_id).is_some_and(|(first, ..)| first == path)
    }

    /// The one copy that names the Message after its move.
    fn has_one_place(&self) -> bool {
        match self.leaves {
            true => self.targets.len() == 1,
            false => self.targets.is_empty(),
        }
    }

    fn moves(&self) -> usize {
        self.copies.len().min(self.targets.len())
    }

    /// What became of the `remote_id`: `Unchanged` when its own copy stays; `Renamed` when the
    /// new place of this copy is known and no other copy is left; `Unknown` when the source
    /// cannot tell which copy names the Message now.
    fn applied(&self) -> Applied {
        if !self.leaves && !self.landed {
            return Applied::Unchanged;
        }
        match self.new_id() {
            Some(id) if self.has_one_place() && !self.elsewhere => Applied::Renamed(id),
            _ => Applied::Unknown,
        }
    }

    /// The id of the own copy where it is now, when it left the mailbox of its `remote_id`.
    fn new_id(&self) -> Option<String> {
        let place = match self.leaves {
            true => self.moved.as_ref()?,
            false if self.landed => &self.own,
            false => return None,
        };
        place.id()
    }
}

/// What the moves of one call need to know of the account, read once.
#[derive(Default)]
struct Account {
    folders: Option<Arc<[RemoteFolder]>>,
}

impl Account {
    async fn folders(&mut self, session: &mut Session) -> Result<Arc<[RemoteFolder]>> {
        if self.folders.is_none() {
            self.folders = Some(session.list().await?.into());
        }
        Ok(self.folders.clone().expect("set above"))
    }
}

/// The mailboxes of a trash.
struct Bins {
    trash: Vec<String>,
    /// Every own mailbox loses its copy. The copies of a team or of another person stay.
    /// Removing from a virtual mailbox can delete the Message for good on some servers.
    own: Vec<String>,
    shared: Vec<String>,
}

impl Bins {
    /// `None` when the account has no trash.
    async fn find(session: &mut Session, account: &mut Account) -> Result<Option<Self>> {
        let folders = account.folders(session).await?;
        let Some(trash) = folders.iter().find(|f| f.role == Some(FolderRole::Trash)) else {
            return Ok(None);
        };
        let namespaces = session.namespaces().await?;
        let (own, shared): (Vec<_>, Vec<_>) = folders
            .iter()
            .filter(|f| f.remote_id != trash.remote_id && !is_virtual(f.role))
            .partition(|f| namespaces.own(f));
        let paths = |folders: Vec<&RemoteFolder>| {
            let paths = folders.into_iter().map(|f| f.remote_id.clone());
            paths.collect()
        };
        Ok(Some(Self {
            trash: vec![trash.remote_id.clone()],
            own: paths(own),
            shared: paths(shared),
        }))
    }
}

/// Virtual mailboxes only show mail that is somewhere else.
fn is_virtual(role: Option<FolderRole>) -> bool {
    matches!(
        role,
        Some(FolderRole::All | FolderRole::Starred | FolderRole::Important)
    )
}

/// Moves many Messages: one result for each `Move` or `Trash` of `actions`, in the same order.
/// After an error of the account or of the connection, a Message whose move has no end gets this
/// error: the queue sends it again.
///
/// Puts each Message in the `add` mailboxes and takes its copies out of the `remove` ones. A copy
/// that leaves a mailbox moves to a new one when it can (UID MOVE), so the server keeps one copy;
/// other new mailboxes get a UID COPY of the Message's own copy, unless they have one.
///
/// The source never picks a destination and never deletes a Message: a move that would leave
/// the Message in no mailbox is `Rejected` before any change.
pub(crate) async fn move_all(
    session: &mut Session,
    copies: &mut CopyMarks,
    actions: &[&Action],
) -> Vec<Result<Applied>> {
    let mut results = vec![None; actions.len()];
    let stop = run(session, copies, actions, &mut results).await.err();
    let stop = stop.map(of_server);
    results
        .into_iter()
        .map(|result| result.or_else(|| stop.clone().map(Err)))
        .map(|result| result.expect("only a stop leaves a move out"))
        .collect()
}

async fn run(
    session: &mut Session,
    copies: &mut CopyMarks,
    actions: &[&Action],
    results: &mut Results,
) -> Result<()> {
    let mut account = Account::default();
    let (mut labeled, mut homes) = (Vec::new(), Vec::new());
    for (at, action) in actions.iter().enumerate() {
        let (remote_id, ask) = match action {
            Action::Move {
                remote_id,
                add,
                remove,
            } => (remote_id, Ask::Move { add, remove }),
            Action::Trash { remote_id } => (remote_id, Ask::Trash),
            Action::SetFlags { .. } | Action::Delete { .. } => unreachable!("no move"),
        };
        if let Ask::Move { add, .. } = ask
            && add.iter().any(|to| is_no_mailbox(to))
        {
            let error = Error::Rejected("a folder that holds no mail takes none".into());
            results[at] = Some(Err(error));
            continue;
        }
        if session.gmail()
            && let Some(id) = gmail::id(remote_id)
        {
            entry::<_, Vec<_>>(&mut labeled, ask).push((id, at));
        } else if let Some((path, uidvalidity, uid)) = parse_remote_id(remote_id) {
            let asked: &mut Vec<_> = entry(&mut homes, (path, uidvalidity));
            asked.push((uid, at, remote_id.as_str(), ask));
        } else {
            results[at] = Some(Ok(Applied::Unknown));
        }
    }

    let mut bins = None;
    if labeled.iter().any(|(ask, _)| *ask == Ask::Trash)
        || homes
            .iter()
            .any(|(_, a)| a.iter().any(|a| a.3 == Ask::Trash))
    {
        let trashes = || actions.iter().enumerate();
        let trashes = trashes().filter(|(_, a)| matches!(a, Action::Trash { .. }));
        let error = match Bins::find(session, &mut account).await {
            Ok(Some(found)) => {
                bins = Some(found);
                None
            }
            Ok(None) => Some(Error::Rejected("the account has no trash folder".into())),
            Err(e) => Some(only_here(session, e).await?),
        };
        if let Some(error) = error {
            for (at, _) in trashes {
                results[at] = Some(Err(error.clone()));
            }
            labeled.retain(|(ask, _)| *ask != Ask::Trash);
            for (_, asked) in &mut homes {
                asked.retain(|a| a.3 != Ask::Trash);
            }
        }
    }
    let bins = bins.as_ref();

    for (ask, ids) in labeled {
        let (add, remove) = match ask {
            Ask::Move { add, remove } => (add, remove),
            Ask::Trash => (&*bins.expect("found above").trash, &[][..]),
        };
        gmail::move_labels(session, ids, add, remove, results).await?;
    }

    if !homes.is_empty() {
        copies.read();
    }
    let mut mails = Vec::new();
    for ((path, uidvalidity), asked) in homes {
        let places: Vec<usize> = asked.iter().map(|a| a.1).collect();
        if asked.is_empty() {
            continue;
        }
        if let Err(e) = look(
            session,
            copies,
            path,
            uidvalidity,
            asked,
            &mut mails,
            results,
        )
        .await
        {
            let error = only_here(session, e).await?;
            fill(results, places, &Err(error));
        }
    }
    let mut groups = Vec::new();
    for mail in mails {
        if results[mail.at].is_none() {
            let group: &mut Vec<_> = entry(&mut groups, (mail.own.path.clone(), mail.ask));
            group.push(mail);
        }
    }
    for ((path, ask), mut mails) in groups {
        let done = Group::new(&path, ask, bins)
            .run(session, copies, &mut account, &mut mails, results)
            .await;
        for mail in &mails {
            remember(copies, mail, &results[mail.at], done.is_err());
        }
        if let Err(e) = done {
            let error = only_here(session, e).await?;
            fill(results, mails.iter().map(|m| m.at), &Err(error));
        }
    }
    Ok(())
}

/// What a later move needs of this one.
fn remember(copies: &mut CopyMarks, mail: &Mail, result: &Option<Result<Applied>>, ended: bool) {
    let recent = &mut copies.recent;
    if !mail.others.is_empty() {
        Arc::make_mut(&mut recent.landed).extend(mail.others.iter().cloned());
    }
    match result {
        Some(Ok(applied)) => {
            recent.cut.remove(mail.remote_id);
            if let (Applied::Unknown, Some(new)) = (applied, mail.new_id()) {
                Arc::make_mut(&mut recent.landed).insert(mail.remote_id.to_owned(), new);
            }
            if let Applied::Renamed(new) = applied {
                recent.alone.insert(new.clone());
            } else if !mail.targets.is_empty() {
                recent.copied.insert(mail.remote_id.to_owned());
            }
        }
        Some(Err(Error::Rejected(_))) => {
            recent.cut.remove(mail.remote_id);
        }
        // The server can have done it.
        Some(Err(_)) | None => {
            if (result.is_some() || ended)
                && mail.leaves
                && let (Some(identity), Some(target)) = (&mail.identity, mail.targets.first())
            {
                let cut = (identity.clone(), (*target).to_owned());
                recent.cut.insert(mail.remote_id.to_owned(), cut);
            }
        }
    }
}

/// Gives the error back when it is about a mailbox or a command: other moves can still work.
/// Every other error is an `Err`. See [`Session::refused`].
async fn only_here(session: &mut Session, error: Error) -> Result<Error> {
    session.refused(error).await.map_err(of_server)
}

/// Puts `result` in the `places` that have none.
fn fill(results: &mut Results, places: impl IntoIterator<Item = usize>, result: &Result<Applied>) {
    for at in places {
        results[at].get_or_insert_with(|| result.clone());
    }
}

/// Finds the copies that the ids of a mailbox name, and reads what tells them from other emails.
///
/// A Message that is gone (its mailbox, its UIDVALIDITY or its UID) may have moved already: by an
/// interrupted move of this source, which finds it in the target, by this app before a restart,
/// or by another client. Its id now is `Unknown` then, so the engine holds the Message with its
/// Message-ID header and finds it again in the next sync. An error would drop the move and the
/// actions after it.
async fn look<'a>(
    session: &mut Session,
    copies: &CopyMarks,
    path: &str,
    uidvalidity: u32,
    asked: Vec<(u32, usize, &'a str, Ask<'a>)>,
    mails: &mut Vec<Mail<'a>>,
    results: &mut Results,
) -> Result<()> {
    let uids: UidSet = asked.iter().map(|(uid, ..)| *uid).collect();
    let mut found = match open_mailbox(session, path, uidvalidity, true).await {
        Ok(_) => headers_of(session, &uids).await?,
        Err(Error::NotFound(_)) => HashMap::new(),
        Err(
            error @ (Error::Rejected(_)
            | Error::Server {
                retry_after: None, ..
            }),
        ) if session.usable() => {
            fill(results, asked.iter().map(|a| a.1), &Err(error));
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let mut lost: Vec<(&str, Vec<_>)> = Vec::new();
    for (uid, at, remote_id, ask) in asked {
        let cut = copies.recent.cut.get(remote_id);
        let fetched = match found.remove(&uid) {
            Some(Ok(fetched)) => fetched,
            Some(Err(error)) => {
                results[at] = Some(Err(error));
                continue;
            }
            None => {
                match cut {
                    Some((identity, target)) => {
                        entry(&mut lost, target).push((identity, at, remote_id, ask));
                    }
                    None => results[at] = Some(Ok(Applied::Unknown)),
                }
                continue;
            }
        };
        let own = Place {
            path: path.to_owned(),
            uidvalidity: Some(uidvalidity),
            uid,
        };
        let message_id = fetched.header.as_deref().and_then(headers::message_id);
        mails.push(Mail {
            at,
            remote_id,
            ask,
            own,
            landed: false,
            identity: identity_of(message_id.clone(), &fetched),
            message_id,
            marked: fetched.marked,
            leaves: false,
            copies: Vec::new(),
            targets: Vec::new(),
            // Its header could not be read, so nobody can look for its copies.
            elsewhere: fetched.header.is_none(),
            twin: cut.is_some(),
            unknown: false,
            moved: None,
            others: Vec::new(),
        });
    }
    for (target, lost) in lost {
        let identities: Vec<&Identity> = lost.iter().map(|(identity, ..)| *identity).collect();
        let landed = new_places(session, target, &identities).await?;
        for (identity, at, remote_id, ask) in lost {
            let Some(own) = landed.get(identity) else {
                results[at] = Some(Ok(Applied::Unknown));
                continue;
            };
            mails.push(Mail {
                at,
                remote_id,
                ask,
                own: own.clone(),
                landed: true,
                identity: Some(identity.clone()),
                message_id: Some(identity.message_id.clone()),
                marked: false,
                leaves: false,
                copies: Vec::new(),
                targets: Vec::new(),
                elsewhere: false,
                twin: true,
                unknown: false,
                moved: None,
                others: Vec::new(),
            });
        }
    }
    Ok(())
}

fn identity_of(message_id: Option<String>, fetched: &Fetched) -> Option<Identity> {
    Some(Identity {
        message_id: message_id?,
        size: fetched.size?,
        date: fetched.internal_date?,
    })
}

/// Reads the emails of the open mailbox. One that the server cannot read has its refusal, and one
/// that is gone is not in the answer.
async fn headers_of(session: &mut Session, uids: &UidSet) -> Result<HashMap<u32, Result<Fetched>>> {
    let uids: Vec<u32> = uids.iter().collect();
    let mut parts: Vec<&[u32]> = chunks(&uids).collect();
    parts.reverse();
    let mut found = HashMap::new();
    while let Some(part) = parts.pop() {
        let set: UidSet = part.iter().copied().collect();
        match session.uid_list(&set.to_string(), LOOK_ITEMS).await {
            Ok(answer) => {
                let here = answer.messages.into_iter().filter(|m| set.contains(m.uid));
                for fetched in here {
                    // Another client can change flags meanwhile: such a line has no header.
                    let known = found
                        .entry(fetched.uid)
                        .or_insert_with(|| Ok(Fetched::default()));
                    if let Ok(known) = known
                        && (known.uid == 0 || fetched.header.is_some())
                    {
                        *known = fetched;
                    }
                }
            }
            Err(e) => match only_here(session, e).await? {
                error @ Error::Rejected(_) if part.len() == 1 => {
                    found.insert(part[0], Err(error));
                }
                Error::Rejected(_) => {
                    let (first, second) = part.split_at(part.len() / 2);
                    parts.extend([second, first]);
                }
                error => {
                    let left = parts.into_iter().chain([part]).flatten();
                    found.extend(left.map(|&uid| (uid, Err(error.clone()))));
                    break;
                }
            },
        }
    }
    Ok(found)
}

/// The places of each of the emails in a mailbox. A mailbox that cannot be searched has none.
async fn landed_in(
    session: &mut Session,
    path: &str,
    identities: &HashSet<&Identity>,
) -> Result<HashMap<Identity, Vec<Place>>> {
    let mut places: HashMap<_, Vec<_>> = HashMap::new();
    if identities.is_empty() || session.search_refused(SearchForm::Header) {
        return Ok(places);
    }
    let Some(mailbox) = session.try_examine(path).await? else {
        return Ok(places);
    };
    let ids: Vec<&str> = identities.iter().map(|i| i.message_id.as_str()).collect();
    let found = copies_opened(session, &mailbox, &ids)
        .await?
        .unwrap_or_default();
    let mut ids: HashMap<u32, String> = (found.into_iter())
        .filter(|copy| !copy.marked)
        .map(|copy| (copy.uid, copy.message_id))
        .collect();
    if ids.is_empty() {
        return Ok(places);
    }
    let set: UidSet = ids.keys().copied().collect();
    let items = "(UID INTERNALDATE RFC822.SIZE)";
    let answer = session
        .uid_fetch(&set.to_string(), items, None, Budget::Listing)
        .await?;
    for fetched in &answer.messages {
        let identity = identity_of(ids.remove(&fetched.uid), fetched);
        if let Some(identity) = identity.filter(|identity| identities.contains(identity)) {
            places.entry(identity).or_default().push(Place {
                path: path.to_owned(),
                uidvalidity: Some(mailbox.uidvalidity),
                uid: fetched.uid,
            });
        }
    }
    Ok(places)
}

fn times<'a>(identities: impl Iterator<Item = &'a Identity>) -> HashMap<&'a Identity, usize> {
    let mut times = HashMap::new();
    for identity in identities {
        *times.entry(identity).or_default() += 1;
    }
    times
}

/// The place of each email of a move that is over: the one that is in the target once, and that
/// is once in `identities`. Every other pair would be a guess. A server that does not tell is no
/// error, because the move is done.
async fn new_places(
    session: &mut Session,
    target: &str,
    identities: &[&Identity],
) -> Result<HashMap<Identity, Place>> {
    let seen = times(identities.iter().copied());
    let places = match landed_in(session, target, &seen.keys().copied().collect()).await {
        Ok(places) => places,
        Err(e) => {
            only_here(session, e).await?;
            return Ok(HashMap::new());
        }
    };
    let once = places
        .into_iter()
        .filter(|(identity, _)| seen[identity] == 1);
    let once = once.filter_map(|(identity, places)| match <[Place; 1]>::try_from(places) {
        Ok([place]) => Some((identity, place)),
        Err(_) => None,
    });
    Ok(once.collect())
}

/// Messages with their own copies in one mailbox, and one thing to do.
struct Group<'a> {
    home: &'a str,
    add: &'a [String],
    remove: &'a [String],
    takes: Takes,
}

impl<'a> Group<'a> {
    fn new(home: &'a str, ask: Ask<'a>, bins: Option<&'a Bins>) -> Self {
        let (add, remove, takes) = match ask {
            Ask::Move { add, remove } => (add, remove, Takes::Named),
            Ask::Trash => {
                let bins = bins.expect("a trash without them has its result");
                let takes = match bins.shared.iter().any(|path| path == home) {
                    true => Takes::OwnElseHome,
                    false => Takes::Own,
                };
                (&*bins.trash, &*bins.own, takes)
            }
        };
        Self {
            home,
            add,
            remove,
            takes,
        }
    }

    async fn run<'m>(
        &self,
        session: &mut Session,
        copies: &mut CopyMarks,
        account: &mut Account,
        mails: &mut [Mail<'m>],
        results: &mut Results,
    ) -> Result<()>
    where
        'a: 'm,
    {
        let targets = unique(self.add, |p| p != self.home && !self.remove.contains(p));
        let leaving = unique(self.remove, |p| !self.add.contains(p));
        for mail in &mut *mails {
            mail.leaves = leaving.contains(&self.home);
            mail.targets.clone_from(&targets);
            if mail.leaves {
                mail.copies.push(mail.own.clone());
            }
            if targets.is_empty() && leaving.is_empty() {
                results[mail.at] = Some(Ok(mail.applied()));
            }
        }
        self.find_copies(session, copies, &leaving, mails, results)
            .await?;
        if self.takes == Takes::OwnElseHome {
            take_home(session, mails, results).await?;
        }
        empty_first(session, mails, results).await?;
        let recent = &mut copies.recent;
        self.stay_somewhere(session, recent, account, &leaving, mails, results)
            .await?;
        // A plain EXPUNGE also removes other messages marked \Deleted in the mailbox, so a copy
        // leaves a mailbox only by MOVE or by UID EXPUNGE (UIDPLUS). Check before any change.
        let (uidplus, can_move) = (session.has("UIDPLUS"), session.has("MOVE"));
        for mail in &*mails {
            let (moves, copies) = (mail.moves(), mail.copies.len());
            if !uidplus && (copies > moves || (moves > 0 && !can_move)) {
                let error =
                    "the server cannot take one message out of a mailbox (no MOVE or UIDPLUS)";
                fill(results, [mail.at], &Err(Error::Rejected(error.into())));
            }
        }
        self.change(session, mails, results).await?;
        for mail in &*mails {
            fill(results, [mail.at], &Ok(mail.applied()));
        }
        Ok(())
    }

    /// The emails stay in their own mailbox, and only copies in other ones go.
    fn only_removes(&self) -> bool {
        self.takes == Takes::Named
            && self.add.is_empty()
            && !self.remove.iter().any(|p| p == self.home)
    }

    /// The other copies of each Message: the ones that go, and whether one stays.
    async fn find_copies(
        &self,
        session: &mut Session,
        known: &CopyMarks,
        leaving: &[&str],
        mails: &mut [Mail<'_>],
        results: &mut Results,
    ) -> Result<()> {
        let mut claimed = HashSet::new();
        let mut unknown = Vec::new();
        for (i, mail) in mails.iter_mut().enumerate() {
            if results[mail.at].is_some() {
                continue;
            }
            // A state from before the move can name a copy that is gone since. That is safe only
            // for a copy that goes: a new mailbox must not wait for it.
            let safe = mail.has_one_place() && (mail.leaves || mail.landed);
            let copies = (safe && !session.search_refused(SearchForm::Header))
                .then(|| known.complete(mail.remote_id))
                .flatten();
            let Some(copies) = copies else {
                unknown.push(i);
                continue;
            };
            for (path, uidvalidity, uid) in copies {
                if path == self.home {
                    mail.elsewhere |= !mail.leaves;
                } else if mail.left(&path) {
                    mail.elsewhere = true;
                } else if leaving.contains(&path.as_str()) {
                    if claimed.insert((path.clone(), uid)) {
                        let uidvalidity = Some(uidvalidity);
                        mail.copies.push(Place {
                            path,
                            uidvalidity,
                            uid,
                        });
                    }
                } else {
                    mail.twin |= mail.targets.contains(&path.as_str());
                    mail.elsewhere = true;
                }
            }
        }
        let searched = by_message_id(mails, unknown.iter().copied());
        for &i in &unknown {
            mails[i].unknown = true;
            mails[i].twin = true;
        }
        for members in searched.values().filter(|members| members.len() > 1) {
            for &i in members {
                mails[i].elsewhere = true;
            }
        }
        if searched.is_empty() {
            return Ok(());
        }
        let ids: Vec<&str> = searched.keys().map(String::as_str).collect();
        for path in leaving.iter().filter(|path| **path != self.home) {
            match copies_in(session, path, &ids).await? {
                Copies::Found(mut found) => {
                    if self.only_removes() {
                        removal::of_the_same_email(session, &mut found, &searched, mails, results)
                            .await?;
                    }
                    for copy in found {
                        if !claimed.insert(((*path).to_owned(), copy.uid)) {
                            continue;
                        }
                        let members = &searched[&copy.message_id];
                        match members.iter().find(|&&i| !mails[i].left(path)) {
                            Some(&i) => mails[i].copies.push(Place {
                                path: (*path).to_owned(),
                                uidvalidity: None,
                                uid: copy.uid,
                            }),
                            None => members.iter().for_each(|&i| mails[i].elsewhere = true),
                        }
                    }
                }
                Copies::Unopened => {}
                Copies::Refused => {
                    for &i in searched.values().flatten() {
                        if self.takes == Takes::Own {
                            mails[i].elsewhere = true;
                        } else {
                            let error =
                                "the server cannot search for copies in a mailbox being left";
                            results[mails[i].at] = Some(Err(Error::Rejected(error.into())));
                        }
                    }
                    break;
                }
            }
        }
        Ok(())
    }

    /// Each Message must stay somewhere: in a new mailbox, in its own mailbox, or in a copy
    /// outside the mailboxes it leaves (virtual mailboxes do not count). Then looks for a copy
    /// that stays beside the moved one, which would name the Message.
    async fn stay_somewhere(
        &self,
        session: &mut Session,
        recent: &mut Recent,
        account: &mut Account,
        leaving: &[&str],
        mails: &mut [Mail<'_>],
        results: &mut Results,
    ) -> Result<()> {
        let homeless = |m: &Mail| m.leaves && m.targets.is_empty();
        let left = open_places(mails, results, homeless);
        if !left.is_empty() {
            let kept = self
                .outside(session, account, leaving, mails, &left, false)
                .await?;
            for i in left {
                if !kept.contains(&i) {
                    let error = "the move has no destination: the message would be in no mailbox";
                    results[mails[i].at] = Some(Err(Error::Rejected(error.into())));
                }
            }
        }
        let renamed =
            |m: &Mail| (m.leaves || m.landed) && m.has_one_place() && !m.elsewhere && m.unknown;
        let left = open_places(mails, results, renamed);
        let leave_it = recent.looked && !recent.complete;
        if !left.is_empty() && !leave_it && !session.search_refused(SearchForm::Header) {
            recent.looked = true;
            for i in self
                .outside(session, account, leaving, mails, &left, true)
                .await?
            {
                mails[i].elsewhere = true;
            }
        }
        if leave_it || session.search_refused(SearchForm::Header) {
            for i in left {
                mails[i].elsewhere |= mails[i].message_id.is_some();
            }
        }
        Ok(())
    }

    /// Those of `asked` with a copy in a mailbox that they do not leave, other than their own one.
    /// Virtual mailboxes, and copies that wait for their expunge, count only with `every_copy`. A
    /// mailbox that does not open is skipped. The search ends when the server refuses it.
    async fn outside(
        &self,
        session: &mut Session,
        account: &mut Account,
        leaving: &[&str],
        mails: &[Mail<'_>],
        asked: &[usize],
        every_copy: bool,
    ) -> Result<HashSet<usize>> {
        let mut found = HashSet::new();
        let mut searched = by_message_id(mails, asked.iter().copied());
        for folder in account.folders(session).await?.iter() {
            let path = folder.remote_id.as_str();
            // The own mailbox of a Message that leaves a shared one is not in `leaving`.
            let leaves = path == self.home && asked.iter().all(|&i| mails[i].leaves);
            if leaving.contains(&path) || leaves || (!every_copy && is_virtual(folder.role)) {
                continue;
            }
            if searched.is_empty() {
                break;
            }
            let ids: Vec<&str> = searched.keys().map(String::as_str).collect();
            let copies = match copies_in(session, path, &ids).await? {
                Copies::Found(copies) => copies,
                Copies::Unopened => continue,
                Copies::Refused => break,
            };
            for copy in copies.iter().filter(|copy| every_copy || !copy.marked) {
                let Some(members) = searched.get(&copy.message_id) else {
                    continue;
                };
                let own = |i: &usize| {
                    let own = &mails[*i].own;
                    own.path == path && own.uid == copy.uid
                };
                if !members.iter().any(own) {
                    found.extend(searched.remove(&copy.message_id).expect("got above"));
                }
            }
        }
        Ok(found)
    }

    /// The commands, in an order that keeps each Message somewhere: the own copy waits no longer
    /// for an expunge, new copies are made from it, the copies move, and the ones that are left
    /// go. A Message with an error in one step has no part in the next ones.
    async fn change(
        &self,
        session: &mut Session,
        mails: &mut [Mail<'_>],
        results: &mut Results,
    ) -> Result<()> {
        let mut steps = [const { Steps::new() }; 5];
        for (i, mail) in mails.iter().enumerate() {
            if results[mail.at].is_some() {
                continue;
            }
            // The person wants it here again.
            if mail.marked && self.add.iter().any(|path| path == self.home) {
                steps[0].add(Do::Keep, "", &mail.own, i);
            }
            let moves = mail.moves();
            for target in &mail.targets[moves..] {
                steps[1].add(Do::Copy, target, &mail.own, i);
            }
            for (n, (copy, target)) in mail.copies.iter().zip(&mail.targets).enumerate() {
                let own = n == 0 && mail.leaves;
                steps[if own { 2 } else { 3 }].add(Do::Move, target, copy, i);
            }
            for copy in &mail.copies[moves..] {
                let what = match self.only_removes() {
                    true => Do::Remove,
                    false => Do::Delete,
                };
                steps[4].add(what, "", copy, i);
            }
        }
        for (step, Steps(commands)) in steps.into_iter().enumerate() {
            for ((what, target, path, uidvalidity), mut members) in commands {
                members.retain(|(_, i)| results[mails[*i].at].is_none());
                if members.is_empty() {
                    continue;
                }
                // The own copy is the only one that must be there.
                let own = step < 3;
                let mailbox = open_copies(session, &path, uidvalidity).await;
                let mailbox = match mailbox {
                    Ok(mailbox) => mailbox,
                    Err(e) => {
                        let error = match e {
                            e @ Error::NotFound(_) => e,
                            e => only_here(session, e).await?,
                        };
                        for (_, i) in members {
                            let gone = matches!(error, Error::NotFound(_));
                            match own {
                                true if gone => results[mails[i].at] = Some(Ok(Applied::Unknown)),
                                true => results[mails[i].at] = Some(Err(error.clone())),
                                false if what == Do::Remove && !gone => {
                                    results[mails[i].at] = Some(Err(error.clone()));
                                }
                                false => mails[i].elsewhere = true,
                            }
                        }
                        continue;
                    }
                };
                let source = Source {
                    path: &path,
                    read_only: mailbox.read_only,
                };
                let mut done = Done::default();
                let ended = match what {
                    Do::Move if !session.has("MOVE") => {
                        source
                            .copy_and_delete(session, &target, &members, mails, &mut done)
                            .await
                    }
                    _ => {
                        let uids: Vec<u32> = members.iter().map(|(uid, _)| *uid).collect();
                        source.send(session, what, &target, uids, &mut done).await
                    }
                };
                for (uid, i) in &members {
                    let mail = &mut mails[*i];
                    match done.0.remove(uid) {
                        Some(End::Done(place)) if step == 2 => mail.moved = place,
                        Some(End::Done(Some(place))) if what == Do::Move => {
                            let old = remote_id_of(&path, mailbox.uidvalidity, *uid);
                            mail.others.extend(place.id().map(|new| (old, new)));
                        }
                        Some(End::Done(_)) => {}
                        Some(End::Gone) if own => results[mail.at] = Some(Ok(Applied::Unknown)),
                        Some(End::Gone) => {}
                        Some(End::Failed(error)) => results[mail.at] = Some(Err(error)),
                        None => debug_assert!(ended.is_err(), "each email has an end"),
                    }
                }
                if ended.is_err() && step == 2 {
                    // The rest of the set goes again, but these ones have their new id.
                    for (_, i) in &members {
                        let mail = &mails[*i];
                        if mail.moved.is_some() && mail.has_one_place() && mail.copies.len() == 1 {
                            fill(results, [mail.at], &Ok(mail.applied()));
                        }
                    }
                }
                ended?;
                if step == 2 {
                    find_moved(session, &target, &members, mails, results).await?;
                }
            }
        }
        Ok(())
    }
}

/// The items that pass, in their first order, without repeats.
fn unique(items: &[String], pass: impl Fn(&String) -> bool) -> Vec<&str> {
    let mut seen = HashSet::new();
    let items = items.iter().filter(|item| pass(item) && seen.insert(*item));
    items.map(String::as_str).collect()
}

/// The places of the Messages without a result that pass.
fn open_places(
    mails: &[Mail<'_>],
    results: &Results,
    pass: impl Fn(&Mail<'_>) -> bool,
) -> Vec<usize> {
    let mails = mails.iter().enumerate();
    let mails = mails.filter(|(_, mail)| results[mail.at].is_none() && pass(mail));
    mails.map(|(i, _)| i).collect()
}

/// The Messages of `places` by Message-ID.
fn by_message_id(
    mails: &[Mail<'_>],
    places: impl Iterator<Item = usize>,
) -> HashMap<String, Vec<usize>> {
    let mut ids: HashMap<String, Vec<usize>> = HashMap::new();
    for i in places {
        if let Some(id) = &mails[i].message_id {
            ids.entry(id.clone()).or_default().push(i);
        }
    }
    ids
}

/// The trash of a copy in a shared mailbox: it goes only when the person has no own copy.
async fn take_home(
    session: &mut Session,
    mails: &mut [Mail<'_>],
    results: &mut Results,
) -> Result<()> {
    let alone = open_places(mails, results, |mail| mail.copies.is_empty());
    let searched = by_message_id(mails, alone.iter().copied());
    // An own copy in the trash: the server did this delete before, and its answer was lost.
    if let Some(trash) = alone.first().and_then(|&i| mails[i].targets.first())
        && !searched.is_empty()
    {
        let ids: Vec<&str> = searched.keys().map(String::as_str).collect();
        match copies_in(session, trash, &ids).await? {
            Copies::Found(found) => {
                for &i in found
                    .iter()
                    .filter_map(|c| searched.get(&c.message_id))
                    .flatten()
                {
                    results[mails[i].at] = Some(Ok(mails[i].applied()));
                }
            }
            Copies::Unopened | Copies::Refused => {
                let error = "the server cannot search for a copy in the trash";
                let places = searched.values().flatten().map(|&i| mails[i].at);
                fill(results, places, &Err(Error::Rejected(error.into())));
            }
        }
    }
    for i in alone {
        let mail = &mut mails[i];
        if results[mail.at].is_none() {
            mail.leaves = true;
            mail.copies.push(mail.own.clone());
        }
    }
    Ok(())
}

/// The targets that get a copy, the ones without the Message first. The Undo of a delete names
/// each former folder, also a shared one that kept its copy, and that one gets no second copy.
/// Only when more copies move than there are empty targets, a filled one takes a copy too.
async fn empty_first(
    session: &mut Session,
    mails: &mut [Mail<'_>],
    results: &Results,
) -> Result<()> {
    let asked = open_places(mails, results, |mail| {
        mail.targets.len() > mail.copies.len() && mail.message_id.is_some()
    });
    let Some(&first) = asked.first() else {
        return Ok(());
    };
    let searched = by_message_id(mails, asked.iter().copied());
    let ids: Vec<&str> = searched.keys().map(String::as_str).collect();
    let mut filled: HashSet<(usize, &str)> = HashSet::new();
    // The targets are the same for the group.
    for target in mails[first].targets.clone() {
        if let Copies::Found(found) = copies_in(session, target, &ids).await? {
            for copy in found.iter().filter(|copy| !copy.marked) {
                let members = searched.get(&copy.message_id).into_iter().flatten();
                filled.extend(members.map(|&i| (i, target)));
            }
        }
    }
    for i in asked {
        let mail = &mut mails[i];
        let (full, mut empty): (Vec<_>, Vec<_>) =
            (mail.targets.iter().copied()).partition(|target| filled.contains(&(i, target)));
        let others = mail.copies.len().saturating_sub(empty.len());
        // A copy stays there.
        mail.elsewhere |= full.len() > others;
        empty.extend(full.into_iter().take(others));
        mail.targets = empty;
    }
    Ok(())
}

/// Opens the mailbox of copies for a change, and says if the server lets nobody change it.
async fn open_copies(
    session: &mut Session,
    path: &str,
    uidvalidity: Option<u32>,
) -> Result<Mailbox> {
    let mailbox = session.keep_selected(path).await.map_err(of_server)?;
    if uidvalidity.is_some_and(|known| known != mailbox.uidvalidity) {
        return Err(not_found());
    }
    Ok(mailbox)
}

/// After a move without a complete COPYUID: the new place of the emails that need one.
async fn find_moved(
    session: &mut Session,
    target: &str,
    members: &Members,
    mails: &mut [Mail<'_>],
    results: &Results,
) -> Result<()> {
    let needs = |mail: &Mail| {
        let renamed = mail.has_one_place() && !mail.elsewhere;
        renamed && mail.moved.is_none() && results[mail.at].is_none()
    };
    let members = members.iter().map(|(_, i)| *i);
    let lost: Vec<usize> = members.filter(|&i| needs(&mails[i])).collect();
    let identities = lost.iter().filter_map(|&i| mails[i].identity.clone());
    let identities: Vec<Identity> = identities.collect();
    let landed = new_places(session, target, &identities.iter().collect::<Vec<_>>()).await?;
    for i in lost {
        let mail = &mut mails[i];
        mail.moved = mail
            .identity
            .as_ref()
            .and_then(|id| landed.get(id).cloned());
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Do {
    /// Takes `\Deleted` off.
    Keep,
    Copy,
    Move,
    /// Takes away a copy that is left after the copies moved.
    Delete,
    /// Takes away a copy, which is the whole action: a refusal leaves no mark.
    Remove,
}

/// What to do, the target, and the mailbox of the copies with its UIDVALIDITY.
type Step = (Do, String, String, Option<u32>);

/// The emails of each command of a step.
struct Steps(Vec<(Step, Members)>);

impl Steps {
    const fn new() -> Self {
        Self(Vec::new())
    }

    fn add(&mut self, what: Do, target: &str, copy: &Place, mail: usize) {
        let key = (what, target.to_owned(), copy.path.clone(), copy.uidvalidity);
        entry(&mut self.0, key).push((copy.uid, mail));
    }
}

/// What a command did to an email.
#[derive(Debug, Clone)]
enum End {
    /// It is done, with the new place when the server gave it.
    Done(Option<Place>),
    /// The email was not there any more.
    Gone,
    Failed(Error),
}

#[derive(Default)]
struct Done(HashMap<u32, End>);

/// The open mailbox that copies leave.
struct Source<'a> {
    path: &'a str,
    read_only: bool,
}

impl Source<'_> {
    /// A move on a server without MOVE. A copy that an interrupted move made already is used, so
    /// that there is no second one. Only an email with a copy goes.
    async fn copy_and_delete(
        &self,
        session: &mut Session,
        target: &str,
        members: &Members,
        mails: &[Mail<'_>],
        done: &mut Done,
    ) -> Result<()> {
        // A copy of an email that cannot go would be a second one, so ask for a change of its
        // flags first. A server can also be wrong when it says that the mailbox is read-only.
        let mut writable = Done::default();
        if self.read_only {
            let uids = members.iter().map(|(uid, _)| *uid).collect();
            self.send(session, Do::Keep, "", uids, &mut writable)
                .await?;
        }
        let members: Members = (members.iter().copied())
            .filter(|(uid, _)| match writable.0.remove(uid) {
                Some(failed @ End::Failed(_)) => {
                    done.0.insert(*uid, failed);
                    false
                }
                _ => true,
            })
            .collect();
        let asked = members.iter().filter(|(_, i)| mails[*i].twin);
        let asked = asked.filter_map(|(uid, i)| Some((*uid, mails[*i].identity.as_ref()?)));
        let asked: Vec<(u32, &Identity)> = asked.collect();
        let seen = times(
            members
                .iter()
                .filter_map(|(_, i)| mails[*i].identity.as_ref()),
        );
        let identities: HashSet<&Identity> = asked.iter().map(|(_, identity)| *identity).collect();
        // Without an answer, a COPY could be the second one.
        let twins = landed_in(session, target, &identities).await;
        let mut twins = twins.map_err(of_server)?;
        let mut copied = Done::default();
        for (uid, identity) in asked {
            // Equal emails take one twin each, and nobody can tell which one is whose.
            if let Some(places) = twins.get_mut(identity) {
                let one = places.len() == 1 && seen[identity] == 1;
                if let Some(place) = places.pop() {
                    copied.0.insert(uid, End::Done(one.then_some(place)));
                }
            }
        }
        let left = members.iter().map(|(uid, _)| *uid);
        let left: Vec<u32> = left.filter(|uid| !copied.0.contains_key(uid)).collect();
        if !identities.is_empty() {
            session.select(self.path).await?;
        }
        self.send(session, Do::Copy, target, left, &mut copied)
            .await?;
        let mut places = HashMap::new();
        for (uid, end) in copied.0 {
            match end {
                End::Done(place) => {
                    places.insert(uid, place);
                }
                end => {
                    done.0.insert(uid, end);
                }
            }
        }
        let uids = places.keys().copied().collect();
        let ended = self.send(session, Do::Delete, "", uids, done).await;
        for (uid, place) in places {
            if let Some(End::Done(new)) = done.0.get_mut(&uid) {
                *new = place;
            }
        }
        ended
    }

    /// Sends one command for all `uids`, in parts of a safe size, and puts an end for each in
    /// `done`. When the server refuses a part, the emails that are still there go again in two
    /// halves until the refused one is alone. An error that is not about this command ends it:
    /// the emails that are left have no end.
    async fn send(
        &self,
        session: &mut Session,
        what: Do,
        target: &str,
        mut uids: Vec<u32>,
        done: &mut Done,
    ) -> Result<()> {
        uids.sort_unstable();
        let mut parts: Vec<Vec<u32>> = chunks(&uids).map(<[u32]>::to_vec).collect();
        parts.reverse();
        let (mut searched_target, mut over_quota) = (false, 0);
        while let Some(mut part) = parts.pop() {
            let set: UidSet = part.iter().copied().collect();
            let error = match self.command(session, what, target, &set).await {
                Ok(landed) => {
                    if what == Do::Remove {
                        removal::take_out_what_stays(session, &mut part, done).await?;
                    }
                    self.sort_out(session, what, target, part, landed, done)
                        .await?;
                    over_quota = 0;
                    continue;
                }
                Err(e) => match only_here(session, e).await {
                    Ok(e) => e,
                    Err(e) => return Err(e),
                },
            };
            if matches!(what, Do::Move | Do::Delete | Do::Remove) {
                // A MOVE can take some of its emails and then answer NO.
                let there = present(session, &set).await?;
                part.retain(|uid| {
                    let left = there.contains(uid);
                    if !left {
                        done.0.insert(*uid, End::Done(None));
                    }
                    left
                });
            }
            if what == Do::Remove {
                removal::unmark(session, &part).await;
            }
            let Error::Rejected(text) = &error else {
                parts.push(part);
                fail(parts, &error, done);
                return Ok(());
            };
            let more = part.len() > 1 || !parts.is_empty();
            let mut hopeless = more && self.is_hopeless(what, text);
            if more
                && !hopeless
                && !target.is_empty()
                && !std::mem::replace(&mut searched_target, true)
            {
                hopeless = match session.list().await {
                    Ok(folders) => {
                        !folders.is_empty()
                            && !folders.iter().any(|f| same_mailbox(&f.remote_id, target))
                    }
                    Err(e) => {
                        only_here(session, e).await?;
                        false
                    }
                };
            }
            if part.len() == 1 && has_code(text, &["OVERQUOTA"]) {
                over_quota += 1;
                hopeless |= over_quota == QUOTA_REFUSALS;
            }
            if hopeless {
                parts.push(part);
                fail(parts, &error, done);
                return Ok(());
            }
            if part.len() == 1 {
                done.0.insert(part[0], End::Failed(error));
            } else if !part.is_empty() {
                let second = part.split_off(part.len() / 2);
                parts.extend([second, part]);
            }
        }
        Ok(())
    }

    async fn command(
        &self,
        session: &mut Session,
        what: Do,
        target: &str,
        set: &UidSet,
    ) -> Result<Option<Landed>> {
        match what {
            Do::Keep => {
                let flags = ["\\Deleted"];
                session.uid_store(set, "-FLAGS.SILENT", &flags).await?;
                Ok(None)
            }
            Do::Copy => session.uid_copy(set, target).await,
            Do::Move => session.uid_move(set, target).await,
            Do::Delete | Do::Remove => session.delete(set).await.map(|()| None),
        }
    }

    /// The server gives this answer for each email.
    fn is_hopeless(&self, what: Do, text: &str) -> bool {
        let codes = ["TRYCREATE", "NONEXISTENT", "NOPERM"];
        (self.read_only && what != Do::Copy) || has_code(text, &codes)
    }

    /// The end of each email of a command that worked. The ones that COPYUID leaves out did not
    /// move.
    async fn sort_out(
        &self,
        session: &mut Session,
        what: Do,
        target: &str,
        part: Vec<u32>,
        landed: Option<Landed>,
        done: &mut Done,
    ) -> Result<()> {
        let Some(landed) = landed else {
            done.0
                .extend(part.into_iter().map(|uid| (uid, End::Done(None))));
            return Ok(());
        };
        for (uid, new) in landed.uids {
            let place = Place {
                path: target.to_owned(),
                uidvalidity: Some(landed.uidvalidity),
                uid: new,
            };
            done.0.insert(uid, End::Done(Some(place)));
        }
        let left = part.into_iter().filter(|uid| !done.0.contains_key(uid));
        let left: UidSet = left.collect();
        if left.is_empty() {
            return Ok(());
        }
        let there = present(session, &left).await?;
        let did = if what == Do::Copy { "copied" } else { "moved" };
        for uid in left.iter() {
            let end = match there.contains(&uid) {
                true => End::Failed(Error::Server {
                    message: format!("the server {did} only some of the messages"),
                    retry_after: None,
                }),
                // Nobody knows its new id yet, or another app took it before.
                false if what == Do::Move => End::Done(None),
                false => End::Gone,
            };
            done.0.insert(uid, end);
        }
        Ok(())
    }
}

/// Those of `uids` that the open mailbox still has. Without an answer nobody knows what happened
/// to them, so the refusal ends the step as an error of the server.
async fn present(session: &mut Session, uids: &UidSet) -> Result<std::collections::BTreeSet<u32>> {
    session
        .uid_present(&uids.to_string())
        .await
        .map_err(of_server)
}

fn fail(parts: Vec<Vec<u32>>, error: &Error, done: &mut Done) {
    let uids = parts.into_iter().flatten();
    done.0
        .extend(uids.map(|uid| (uid, End::Failed(error.clone()))));
}
