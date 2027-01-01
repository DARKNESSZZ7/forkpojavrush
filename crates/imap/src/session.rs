//! One IMAP connection: framing, tags, literals, sign-in and the few commands the source uses.
//! Responses are parsed with `imap-proto`.
//!
//! Errors: a tagged NO or BAD is [`Error::Rejected`], or [`Error::Server`] when the server says
//! it is busy (`UNAVAILABLE`, `INUSE`, `LIMIT`, `SERVERBUG`); a NO to the sign-in is
//! [`Error::Auth`]; a greeting BYE is [`Error::Server`]; a lost connection is [`Error::Offline`].
//! `[THROTTLED]` (a tagged NO, an untagged BYE or the greeting) is [`Error::Server`] with a
//! `retry_after`, and holds every connection of the account (module `limits`).
//!
//! Every command passes the account's limits first, and every answer line counts its bytes.

use std::borrow::{Borrow, Cow};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use hyperbox_core::contract::model::Flags;
use hyperbox_core::contract::source::{DeltaKind, FolderRights, MailCapabilities, PushKind};
use hyperbox_core::contract::{Error, Result};
use hyperbox_net::{Lane, Pass};
use imap_proto::rfc4315::UidSetMember;
use imap_proto::{
    AttributeValue, BodyStructure, Capability, MailboxDatum, NameAttribute, Outcome, Response,
    ResponseCode, SectionPath, Status, StatusAttribute,
};
use rustls::ClientConfig;

use crate::folders::{Tree, is_no_mailbox};
use crate::limits::{Limits, SearchForm, THROTTLE_SECS};
use crate::namespace::Namespaces;
use crate::net::Conn;
use crate::rights::folder_rights;
use crate::settings::{Secret, Security, Server, bearer_failure, plain};
use crate::subscriptions::Subscriptions;
use crate::uidset::{self, UidSet};

/// How many bytes the client reads for one command, its untagged answers included. A server
/// that sends more (a stream of unsolicited lines, a huge literal) gets a [`Error::Server`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Budget {
    /// Commands with short answers: sign-in, SELECT, STORE, MOVE, APPEND…
    Small = 1 << 20,
    /// LIST, SEARCH, and FETCH of flags, dates, sizes and headers.
    Listing = 128 << 20,
    /// FETCH of whole messages and body parts.
    Bodies = 512 << 20,
}

/// How many commands go together before their answers are read, so that neither side waits with
/// a full buffer for the other one to read.
const TOGETHER: usize = 100;

/// A command line built from atoms and strings. Strings that cannot be quoted go as literals.
pub(crate) struct Command {
    /// The command name, for error messages. Arguments are never shown: they can hold secrets.
    name: &'static str,
    parts: Vec<Part>,
    budget: Budget,
    /// A NO to this command is a refused sign-in.
    sign_in: bool,
}

enum Part {
    Text(String),
    Literal(Vec<u8>),
}

impl Command {
    pub(crate) fn new(name: &'static str) -> Self {
        Self {
            name,
            parts: vec![Part::Text(name.to_owned())],
            budget: Budget::Small,
            sign_in: false,
        }
    }

    /// `UID SEARCH`; add the criteria, then run it with [`Session::uid_search`].
    pub(crate) fn search() -> Self {
        Self::new("UID SEARCH").budget(Budget::Listing)
    }

    pub(crate) fn budget(mut self, budget: Budget) -> Self {
        self.budget = budget;
        self
    }

    /// Adds IMAP syntax as it is: a sequence set, a parenthesized list, a keyword.
    pub(crate) fn raw(mut self, text: impl AsRef<str>) -> Self {
        self.text(" ").text(text.as_ref());
        self
    }

    /// Adds a string: quoted when it is plain 7-bit text, else a literal.
    pub(crate) fn string(mut self, value: &str) -> Self {
        let quotable = value
            .bytes()
            .all(|b| (0x01..0x80).contains(&b) && b != b'\r' && b != b'\n');
        if !quotable {
            return self.literal(value.as_bytes());
        }
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        self.text(" \"").text(&escaped).text("\"");
        self
    }

    /// Adds the name of a mailbox. Every command that names one takes it from here, so none is
    /// ever sent for a row without mail.
    pub(crate) fn mailbox(self, id: &str) -> Result<Self> {
        if is_no_mailbox(id) {
            return Err(Error::Rejected(format!(
                "{}: this folder holds no mail",
                self.name
            )));
        }
        Ok(self.string(id))
    }

    /// Adds bytes as a literal (`{n}`, then the bytes after the server's go-ahead).
    pub(crate) fn literal(mut self, bytes: &[u8]) -> Self {
        self.text(&format!(" {{{}}}\r\n", bytes.len()));
        self.parts.push(Part::Literal(bytes.to_vec()));
        self
    }

    fn text(&mut self, text: &str) -> &mut Self {
        match self.parts.last_mut() {
            Some(Part::Text(t)) => t.push_str(text),
            _ => self.parts.push(Part::Text(text.to_owned())),
        }
        self
    }
}

/// What EXAMINE or SELECT says about a mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mailbox {
    pub(crate) uidvalidity: u32,
    pub(crate) uidnext: u32,
    pub(crate) exists: u32,
    /// `None` when the server or this mailbox has no CONDSTORE (`NOMODSEQ`).
    pub(crate) highest_modseq: Option<u64>,
    /// SELECT opened it only to read.
    pub(crate) read_only: bool,
}

/// A mailbox in the LIST answer.
#[derive(Debug, Clone)]
pub(crate) struct Listed {
    pub(crate) path: String,
    pub(crate) delimiter: Option<String>,
    pub(crate) attributes: Vec<NameAttribute<'static>>,
}

/// One message in a FETCH answer. Only messages with a UID are kept.
#[derive(Debug, Default)]
pub(crate) struct Fetched {
    pub(crate) uid: u32,
    pub(crate) flags: Option<Flags>,
    /// `\Deleted`: the message waits for an expunge. Read together with `flags`.
    pub(crate) marked: bool,
    pub(crate) internal_date: Option<i64>,
    pub(crate) size: Option<u32>,
    pub(crate) gmail_id: Option<u64>,
    pub(crate) gmail_thread: Option<u64>,
    pub(crate) gmail_labels: Option<Vec<String>>,
    /// `BODY[]`: the whole message.
    pub(crate) body: Option<Vec<u8>>,
    /// `BODY[HEADER.FIELDS (…)]`.
    pub(crate) header: Option<Vec<u8>>,
    /// `BODY[<part>]`.
    pub(crate) part: Option<Vec<u8>>,
    pub(crate) structure: Option<BodyStructure<'static>>,
}

/// A FETCH answer: the messages, and the UIDs a QRESYNC server reports as gone (`VANISHED`).
#[derive(Debug, Default)]
pub(crate) struct FetchAnswer {
    pub(crate) messages: Vec<Fetched>,
    pub(crate) vanished: Vec<u32>,
    /// A line of the answer could not be read: a UID that is not here can still exist.
    pub(crate) incomplete: bool,
}

pub(crate) struct Session {
    conn: Conn,
    next_tag: u32,
    capabilities: Vec<String>,
    pub(crate) use_gmail: bool,
    gmail_folders: Option<Vec<hyperbox_core::contract::source::RemoteFolder>>,
    namespaces: Option<Namespaces>,
    qresync: bool,
    /// The mailbox of the last successful SELECT or EXAMINE. STATUS is not used on it
    /// (RFC 3501 §6.3.10).
    selected: Option<String>,
    /// What SELECT said about `selected`. `None` after EXAMINE: that one cannot change mail.
    writable: Option<Mailbox>,
    /// The last STATUS answer of each mailbox, for a server whose EXAMINE has no UIDNEXT.
    statuses: HashMap<String, Mailbox>,
    /// The last command got a FETCH or VANISHED line that could not be read.
    unreadable: bool,
    /// The answer to a search with `RETURN (ALL COUNT)`: the tag of the search, the UIDs and their
    /// number.
    extended: Option<(String, UidSet, u32)>,
    /// The server refused the last command.
    refusal: Option<Refusal>,
    pub(crate) last_used: Instant,
    /// When the pool last handed it out, on the wall clock (seconds) and the monotonic one:
    /// a suspend stops only the monotonic clock (`ImapSource::went_quiet`).
    pub(crate) handed_out: Option<(u64, Instant)>,
    limits: Arc<Limits>,
    /// Who waits for this connection's commands now.
    pub(crate) lane: Lane,
}

impl Session {
    /// False after an answer that was too large: its connection gives no more answers.
    pub(crate) fn usable(&self) -> bool {
        self.conn.usable()
    }

    /// Connects, starts TLS, signs in, and turns on QRESYNC when the server has it.
    pub(crate) async fn open(
        server: &Server,
        user: &str,
        secret: Secret,
        tls: Arc<ClientConfig>,
        limits: Arc<Limits>,
    ) -> Result<Self> {
        let (mut session, preauth) = Self::reach(server, tls, limits).await?;
        if !preauth {
            session.sign_in(server, user, secret).await?;
            session.capability().await?;
        }
        if session.has("COMPRESS=DEFLATE") {
            session = session.compress().await?;
        }
        if session.has("QRESYNC") && session.has("ENABLE") {
            let enable = Command::new("ENABLE").raw("QRESYNC");
            let answer = session.run(enable, is_capabilities).await?;
            session.qresync = answer.iter().any(|r| {
                matches!(r, Response::Capabilities(c)
                    if c.iter().any(|c| matches!(c, Capability::Atom(a) if a.eq_ignore_ascii_case("QRESYNC"))))
            });
        }
        Ok(session)
    }

    /// RFC 4978, after the sign-in. A NO or BAD (a server that offers it and then refuses)
    /// keeps the plain connection.
    async fn compress(mut self) -> Result<Self> {
        match self
            .run(Command::new("COMPRESS").raw("DEFLATE"), |_| false)
            .await
        {
            Ok(_) => {
                self.conn = self.conn.compress();
                Ok(self)
            }
            Err(Error::Rejected(_)) if self.usable() => Ok(self),
            Err(e) => Err(e),
        }
    }

    /// Connects and starts TLS, with no sign-in (setup's look at a server's certificate).
    /// `true` when the server greeted with PREAUTH.
    pub(crate) async fn reach(
        server: &Server,
        tls: Arc<ClientConfig>,
        limits: Arc<Limits>,
    ) -> Result<(Self, bool)> {
        let mut session = Self {
            conn: Conn::open(server, tls, Some(b"imap")).await?,
            next_tag: 1,
            capabilities: Vec::new(),
            use_gmail: false,
            gmail_folders: None,
            namespaces: None,
            qresync: false,
            selected: None,
            writable: None,
            statuses: HashMap::new(),
            unreadable: false,
            extended: None,
            refusal: None,
            last_used: Instant::now(),
            handed_out: None,
            limits,
            lane: Lane::Sync,
        };
        let preauth = session.greeting().await?;
        if server.security == Security::StartTls {
            session.capability().await?;
            if !session.has("STARTTLS") {
                return Err(Error::Rejected(format!(
                    "{}: the server does not offer STARTTLS",
                    server.host
                )));
            }
            session.run(Command::new("STARTTLS"), |_| false).await?;
            let Self {
                conn,
                next_tag,
                last_used,
                handed_out,
                limits,
                lane,
                ..
            } = session;
            session = Self {
                conn: conn.start_tls().await?,
                next_tag,
                capabilities: Vec::new(),
                qresync: false,
                use_gmail: false,
                gmail_folders: None,
                namespaces: None,
                selected: None,
                writable: None,
                statuses: HashMap::new(),
                unreadable: false,
                extended: None,
                refusal: None,
                last_used,
                handed_out,
                limits,
                lane,
            };
        }
        session.capability().await?;
        Ok((session, preauth))
    }

    pub(crate) fn gmail(&self) -> bool {
        self.use_gmail && self.has("X-GM-EXT-1")
    }

    pub(crate) fn has(&self, capability: &str) -> bool {
        self.capabilities
            .iter()
            .any(|c| c.eq_ignore_ascii_case(capability))
    }

    /// QRESYNC is on: CHANGEDSINCE fetches can ask for `VANISHED`.
    pub(crate) fn qresync(&self) -> bool {
        self.qresync
    }

    pub(crate) fn condstore(&self) -> bool {
        self.qresync || self.has("CONDSTORE")
    }

    pub(crate) fn search_refused(&self, form: SearchForm) -> bool {
        self.limits.search_refused(form)
    }

    pub(crate) fn set_search_refused(&self, form: SearchForm) {
        self.limits.set_search_refused(form);
    }

    /// What this signed-in connection offers (contract v14b). Without CONDSTORE the source can
    /// only diff each mailbox, and it checks STATUS first (`sync::scan`).
    pub(crate) fn mail_capabilities(&self) -> MailCapabilities {
        let delta = if self.qresync {
            DeltaKind::Qresync
        } else if self.condstore() {
            DeltaKind::Modseq
        } else {
            DeltaKind::FullDiff
        };
        MailCapabilities {
            moves: self.has("MOVE") || self.has("UIDPLUS"),
            // OBJECTID would allow it, but outside Gmail mode a remote id is a mailbox UID.
            object_ids: self.gmail(),
            delta,
            // The connection cap of the profile limits how many; NOTIFY needs one.
            push: if self.has("IDLE") {
                PushKind::Idle { many: true }
            } else {
                PushKind::None
            },
            server_search: true,
            draft_mirror: true,
            body_on_demand: true,
            hide_folder: true,
            create_folder: true,
        }
    }

    /// Reads the greeting. Returns true for PREAUTH.
    async fn greeting(&mut self) -> Result<bool> {
        self.conn.set_budget(Budget::Small as usize);
        let line = self.read().await?;
        match Response::parse(&line) {
            Ok((_, Response::Data { status, outcome })) => match status {
                Status::Ok => Ok(false),
                Status::PreAuth => Ok(true),
                _ => {
                    let text = info(&outcome);
                    let throttled = is_throttled(text);
                    if throttled {
                        let pass = self.limits.admit(self.lane).await;
                        self.limits.throttled(pass).await;
                    }
                    Err(Error::Server {
                        message: format!("the server refused the connection: {text}"),
                        retry_after: throttled.then_some(THROTTLE_SECS),
                    })
                }
            },
            _ => Err(unexpected(&line)),
        }
    }

    async fn capability(&mut self) -> Result<()> {
        let answer = self
            .run(Command::new("CAPABILITY"), is_capabilities)
            .await?;
        for response in answer {
            if let Response::Capabilities(list) = response {
                self.capabilities = list
                    .iter()
                    .map(|c| match c {
                        Capability::Imap4rev1 => "IMAP4rev1".to_owned(),
                        Capability::Auth(m) => format!("AUTH={m}"),
                        Capability::Atom(a) => a.to_string(),
                    })
                    .collect();
            }
        }
        Ok(())
    }

    pub(crate) async fn sign_in(
        &mut self,
        server: &Server,
        user: &str,
        secret: Secret,
    ) -> Result<()> {
        match secret {
            Secret::Token(token, sasl) => {
                let (mechanism, response) = sasl.initial_response(user, server, &token);
                self.authenticate(mechanism, &[&response], sasl.abort())
                    .await
            }
            Secret::Password(password) if self.has("AUTH=PLAIN") && !self.limits.login_only() => {
                let plain = plain(user, &password);
                let refused = match self.authenticate("PLAIN", &[&plain], "").await {
                    Err(e @ (Error::Auth(_) | Error::Rejected(_))) if self.takes_login() => e,
                    result => return result,
                };
                // A server can offer PLAIN, refuse a correct password there and take it with
                // LOGIN. When LOGIN fails too (or the server hung up), the refusal stands.
                match self.login(user, &password).await {
                    Ok(()) => {
                        log::info!("IMAP: the server refused PLAIN and took LOGIN");
                        self.limits.set_login_only();
                        Ok(())
                    }
                    Err(Error::Auth(login)) => Err(Error::Auth(match refused {
                        Error::Auth(plain) | Error::Rejected(plain) => format!("{plain}; {login}"),
                        _ => login,
                    })),
                    Err(_) => Err(refused),
                }
            }
            Secret::Password(_) if !self.takes_login() => Err(Error::Rejected(
                "the server allows no password sign-in on this connection".into(),
            )),
            Secret::Password(password) => self.login(user, &password).await,
        }
    }

    fn takes_login(&self) -> bool {
        self.has("AUTH=LOGIN") || !self.has("LOGINDISABLED")
    }

    /// SASL LOGIN when the server offers it, else the LOGIN command: Dovecot handles that
    /// command as PLAIN, so it cannot help after a refused PLAIN. Only one of them, because
    /// each refused try can count toward a lock of the account.
    async fn login(&mut self, user: &str, password: &str) -> Result<()> {
        if self.has("AUTH=LOGIN") {
            return self.authenticate("LOGIN", &[user, password], "").await;
        }
        let mut login = Command::new("LOGIN").string(user).string(password);
        login.sign_in = true;
        self.run(login, |_| false).await.map(drop)
    }

    /// SASL with the client's responses in order. A single one goes with the command when the
    /// server takes an initial response; LOGIN has two, one for each challenge. A server that
    /// answers a failure with a challenge (as XOAUTH2 and OAUTHBEARER do) gets `abort`, then
    /// says NO; an OAUTHBEARER challenge's status is in the error.
    async fn authenticate(
        &mut self,
        mechanism: &'static str,
        responses: &[&str],
        abort: &str,
    ) -> Result<()> {
        let tag = self.tag();
        self.conn.set_budget(Budget::Small as usize);
        let pass = self.limits.admit(self.lane).await;
        let mut failure = None;
        let (initial, mut pending) = match responses {
            [only] if self.has("SASL-IR") => (format!(" {}", BASE64.encode(only)), [].iter()),
            _ => (String::new(), responses.iter()),
        };
        self.write(format!("{tag} AUTHENTICATE {mechanism}{initial}\r\n"))
            .await?;
        loop {
            let line = self.read().await?;
            match Response::parse(&line) {
                Ok((_, Response::Continue(Outcome { information, .. }))) => {
                    let reply = match pending.next() {
                        Some(response) => BASE64.encode(response),
                        None => {
                            failure = information.as_deref().and_then(bearer_failure);
                            abort.to_owned()
                        }
                    };
                    self.write(format!("{reply}\r\n")).await?;
                }
                Ok((
                    _,
                    Response::Done {
                        tag: t,
                        status,
                        outcome,
                    },
                )) if t.0 == tag => {
                    if is_throttled(info(&outcome)) {
                        self.limits.throttled(pass).await;
                    }
                    return check("AUTHENTICATE", status, &outcome, true)
                        .map_err(ReplyError::into_error)
                        .map_err(|e| match (e, failure) {
                            (Error::Auth(m), Some(f)) => Error::Auth(format!("{m} ({f})")),
                            (e, _) => e,
                        });
                }
                Ok(_) => {}
                Err(_) if line.starts_with(tag.as_bytes()) => return Err(unexpected(&line)),
                Err(_) => {}
            }
        }
    }

    /// The mailboxes of the account. A row without mail is not one (`folders::Tree`).
    pub(crate) async fn list(
        &mut self,
    ) -> Result<Vec<hyperbox_core::contract::source::RemoteFolder>> {
        Ok(self.tree().await?.mailboxes)
    }

    /// The mailboxes of the account, and the rows without mail above them.
    pub(crate) async fn tree(&mut self) -> Result<Tree> {
        let answer = self.run(list_all(), is_listed).await?;
        Ok(self.tree_of(answer))
    }

    /// [`Self::tree`], and the subscriptions in the same round trip. `None` for them when the
    /// server refuses to tell them.
    pub(crate) async fn tree_with_subscriptions(
        &mut self,
    ) -> Result<(Tree, Option<Subscriptions>)> {
        let subscribed = if self.has("LIST-EXTENDED") {
            Command::new("LIST").raw("(SUBSCRIBED)")
        } else {
            Command::new("LSUB")
        };
        let subscribed = subscribed.string("").string("*");
        // With a selection option a server can leave out mailboxes and roles, so the plain LIST
        // gives the tree.
        let mut groups = self
            .grouped(vec![list_all(), subscribed], is_listed)
            .await?;
        let subscribed = groups.pop().and_then(Result::ok);
        let answer = groups.pop().unwrap_or_else(|| Ok(Vec::new()))?;
        let paths = |lines| listed_lines(lines).into_iter().map(|l| l.path).collect();
        Ok((self.tree_of(answer), subscribed.map(paths)))
    }

    fn tree_of(&mut self, answer: Vec<Response<'static>>) -> Tree {
        let listed = listed_lines(answer);
        if self.gmail() {
            let tree = crate::folders::gmail_folders(listed);
            self.gmail_folders = Some(tree.mailboxes.clone());
            tree
        } else {
            crate::folders::folders(listed)
        }
    }

    pub(crate) async fn subscribe(&mut self, path: &str, on: bool) -> Result<()> {
        let command = Command::new(if on { "SUBSCRIBE" } else { "UNSUBSCRIBE" });
        self.run(command.mailbox(path)?, |_| false).await?;
        Ok(())
    }

    /// Subscribes to these mailboxes, and gives the answer for each.
    pub(crate) async fn subscribe_many(&mut self, paths: &[String]) -> Result<Vec<Result<()>>> {
        let mut answers = Vec::new();
        for part in paths.chunks(TOGETHER) {
            let command = |path: &String| Command::new("SUBSCRIBE").mailbox(path);
            let commands = part.iter().map(command).collect::<Result<_>>()?;
            let part = self.grouped(commands, |_| false).await?;
            answers.extend(part.into_iter().map(|answer| answer.map(drop)));
        }
        Ok(answers)
    }

    /// The server tells what the user may do in a mailbox.
    pub(crate) fn tells_rights(&self) -> bool {
        self.has("ACL") || self.has("LIST-MYRIGHTS")
    }

    /// What the user may do in these mailboxes. One that the server refuses to answer for, or
    /// answers for in a form that cannot be read, is left out.
    pub(crate) async fn rights(&mut self, ids: &[String]) -> Result<HashMap<String, FolderRights>> {
        let mine = |r: &Response<'_>| matches!(r, Response::MyRights(_));
        let mut answers = Vec::new();
        let mut ask_each = !self.has("LIST-MYRIGHTS");
        if !ask_each {
            // One command for all of them. Its LIST lines are not read: with a RETURN option a
            // server can leave out the roles (RFC 6154 §2).
            let list = Command::new("LIST")
                .string("")
                .string("*")
                .raw("RETURN (MYRIGHTS)")
                .budget(Budget::Listing);
            match self.run(list, mine).await {
                Ok(lines) => answers = lines,
                Err(e) if self.refusal.is_none() || !self.usable() => return Err(e),
                Err(_) => ask_each = true,
            }
        }
        if ask_each {
            for part in ids.chunks(TOGETHER) {
                let ask = |id: &String| Command::new("MYRIGHTS").mailbox(id);
                let commands = part.iter().map(ask).collect::<Result<_>>()?;
                answers.extend(self.together(commands, mine).await?);
            }
        }
        let rights = answers.into_iter().filter_map(|r| match r {
            Response::MyRights(mine) => {
                let name = unquote(&mine.mailbox);
                let id = ids.iter().find(|id| same_mailbox(id, &name))?;
                Some((id.clone(), folder_rights(&mine.rights)?))
            }
            _ => None,
        });
        Ok(rights.collect())
    }

    pub(crate) async fn gmail_folders(
        &mut self,
    ) -> Result<&[hyperbox_core::contract::source::RemoteFolder]> {
        if self.gmail_folders.is_none() {
            self.list().await?;
        }
        Ok(self.gmail_folders.as_deref().unwrap_or_default())
    }

    /// Makes an empty mailbox (RFC 3501 6.3.3).
    pub(crate) async fn create(&mut self, path: &str) -> Result<()> {
        let command = Command::new("CREATE").mailbox(path)?;
        self.run(command, |_| false).await?;
        Ok(())
    }

    /// Gives a mailbox another path (RFC 3501 6.3.5). The mailboxes inside it go with it.
    pub(crate) async fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        if self.selected.is_some() {
            // Some servers refuse it for an open mailbox, and an open path names another mailbox
            // after it.
            self.examine("INBOX").await?;
        }
        let command = Command::new("RENAME").string(from).string(to);
        self.run(command, |_| false).await?;
        self.statuses.clear();
        Ok(())
    }

    /// Deletes a mailbox with the mail in it (RFC 3501 6.3.4). The mailboxes inside it stay.
    pub(crate) async fn delete_mailbox(&mut self, path: &str) -> Result<()> {
        // Some servers refuse it for an open mailbox, or close the connection after it.
        let open = self.selected.as_deref();
        if open.is_some_and(|open| !same_mailbox(open, "INBOX")) {
            self.examine("INBOX").await?;
        }
        let command = Command::new("DELETE").mailbox(path)?;
        self.run(command, |_| false).await?;
        self.statuses.clear();
        Ok(())
    }

    /// The delimiter of the server; `None` when it has one level of mailboxes.
    pub(crate) async fn delimiter(&mut self) -> Result<Option<String>> {
        let list = Command::new("LIST").string("").string("");
        let answer = self.run(list, is_listed).await?;
        let delimiter = answer.into_iter().find_map(|r| match r {
            Response::MailboxData(MailboxDatum::List(l)) => l.delimiter.map(Cow::into_owned),
            _ => None,
        });
        Ok(delimiter.filter(|d| !d.is_empty()))
    }

    /// The namespaces of the server, asked once for each connection. A server that has none, or
    /// that refuses to tell them, gives the default.
    pub(crate) async fn namespaces(&mut self) -> Result<&Namespaces> {
        if self.namespaces.is_none() && self.has("NAMESPACE") {
            match self.run(Command::new("NAMESPACE"), |_| false).await {
                Ok(_) => {}
                Err(Error::Rejected(_)) if self.usable() => {}
                Err(e) => return Err(e),
            }
            if self.namespaces.is_none() {
                log::warn!("NAMESPACE: the IMAP server gave no answer that can be read");
            }
        }
        Ok(self.namespaces.get_or_insert_default())
    }

    /// Opens a mailbox read-only.
    pub(crate) async fn examine(&mut self, path: &str) -> Result<Mailbox> {
        let mailbox = self.open_mailbox("EXAMINE", path).await;
        self.examined(path, mailbox.map_err(ReplyError::into_error)?)
            .await
    }

    /// [`Self::examine`], or `None` when the server refuses to open this one mailbox: there is
    /// no read right, or the mailbox is broken or busy. A server that limits the account and a
    /// connection that ends stay errors.
    pub(crate) async fn try_examine(&mut self, path: &str) -> Result<Option<Mailbox>> {
        match self.open_mailbox("EXAMINE", path).await {
            Ok(mailbox) => self.examined(path, mailbox).await.map(Some),
            Err(e) if e.is_refusal() && self.usable() => Ok(None),
            Err(e) => Err(e.into_error()),
        }
    }

    /// Gives `error` back when it is the server's refusal of the last command, in a mailbox that
    /// it opened: only this mailbox cannot be read. Every other error is an `Err`: a limit of
    /// the account, a lost connection, an answer that is too large. A `BAD` counts only while a
    /// basic search still works, because Exchange answers `BAD User is authenticated but not
    /// connected.` to every command of a session that failed.
    pub(crate) async fn refused(&mut self, error: Error) -> Result<Error> {
        let of_command = matches!(
            error,
            Error::Rejected(_)
                | Error::Server {
                    retry_after: None,
                    ..
                }
        );
        if !of_command || !self.usable() {
            return Err(error);
        }
        let refused = match self.refusal {
            None => false,
            Some(Refusal::No) => true,
            Some(Refusal::Bad) => match self.simple_search_works().await {
                Ok(works) => works || self.refusal == Some(Refusal::No),
                Err(_) if self.refusal == Some(Refusal::No) => true,
                Err(e) => return Err(e),
            },
        };
        if refused { Ok(error) } else { Err(error) }
    }

    async fn examined(&mut self, path: &str, mut mailbox: Mailbox) -> Result<Mailbox> {
        if mailbox.uidnext == 0 {
            mailbox.uidnext = self.missing_uidnext(path, &mailbox).await?;
        }
        Ok(mailbox)
    }

    /// UIDNEXT for a server that leaves it out of EXAMINE (Mailo): one above the highest UID,
    /// or the value of the last STATUS when that is higher (the newest messages are expunged).
    /// 0 when the server does not tell.
    async fn missing_uidnext(&mut self, path: &str, mailbox: &Mailbox) -> Result<u32> {
        let from_status = self
            .statuses
            .get(path)
            .filter(|s| s.uidvalidity == mailbox.uidvalidity)
            .map_or(0, |s| s.uidnext);
        if mailbox.exists == 0 {
            return Ok(from_status.max(1));
        }
        let highest = match self.highest_uid().await {
            Ok(highest) => highest,
            Err(Error::Rejected(_)) if self.usable() => return Ok(from_status),
            Err(e) => return Err(e),
        };
        Ok(highest
            .map_or(0, |uid| uid.saturating_add(1))
            .max(from_status))
    }

    /// The UID of the last message of the open mailbox. `None` when the server names none.
    async fn highest_uid(&mut self) -> Result<Option<u32>> {
        let command = Command::new("UID FETCH").raw("* (UID)");
        let answer = self
            .run(command, |r| matches!(r, Response::Fetch(..)))
            .await?;
        Ok(answer
            .into_iter()
            .filter_map(|r| match r {
                Response::Fetch(_, attributes) => fetched(attributes).map(|f| f.uid),
                _ => None,
            })
            .max())
    }

    /// Whether the server counts messages in the open mailbox and names not even the last one.
    /// Then an answer without messages does not say that they are gone.
    pub(crate) async fn hides_mail(&mut self, mailbox: Mailbox) -> Result<bool> {
        Ok(mailbox.exists > 0 && self.highest_uid().await?.is_none())
    }

    /// Opens a mailbox to change it.
    pub(crate) async fn select(&mut self, path: &str) -> Result<Mailbox> {
        self.open_mailbox("SELECT", path)
            .await
            .map_err(ReplyError::into_error)
    }

    /// [`Self::select`], without a command when that mailbox is open to change it.
    pub(crate) async fn keep_selected(&mut self, path: &str) -> Result<Mailbox> {
        match self.writable {
            Some(mailbox) if self.selected.as_deref() == Some(path) => Ok(mailbox),
            _ => self.select(path).await,
        }
    }

    /// [`Self::select`], or `None` in the cases of [`Self::try_examine`].
    pub(crate) async fn try_select(&mut self, path: &str) -> Result<Option<Mailbox>> {
        match self.open_mailbox("SELECT", path).await {
            Ok(mailbox) => Ok(Some(mailbox)),
            Err(e) if e.is_refusal() && self.usable() => Ok(None),
            Err(e) => Err(e.into_error()),
        }
    }

    /// `STATUS <path> (MESSAGES UIDNEXT UIDVALIDITY)` without opening the mailbox. `None` when
    /// the server refuses it or leaves out an item: then only EXAMINE can tell. A
    /// HIGHESTMODSEQ that the server adds unasked is kept, so a change in it is seen. `None`
    /// for the selected mailbox too: STATUS must not check it for new mail (RFC 3501
    /// §6.3.10), and its answer can come from this connection's old view.
    pub(crate) async fn status(&mut self, path: &str) -> Result<Option<Mailbox>> {
        if self
            .selected
            .as_deref()
            .is_some_and(|s| same_mailbox(s, path))
        {
            return Ok(None);
        }
        let command = Command::new("STATUS")
            .mailbox(path)?
            .raw("(MESSAGES UIDNEXT UIDVALIDITY)");
        let answer = match self
            .run_checked(command, |r| {
                matches!(r, Response::MailboxData(MailboxDatum::Status { .. }))
            })
            .await
        {
            Ok(answer) => answer,
            Err(e) if e.is_refusal() && self.usable() => return Ok(None),
            Err(e) => return Err(e.into_error()),
        };
        let same = |name: &str| same_mailbox(&unquote(name), path);
        let Some(items) = answer.iter().find_map(|r| match r {
            Response::MailboxData(MailboxDatum::Status { mailbox, status }) if same(mailbox) => {
                Some(status)
            }
            _ => None,
        }) else {
            return Ok(None);
        };
        let (mut uidvalidity, mut uidnext, mut exists, mut highest_modseq) =
            (None, None, None, None);
        for item in items {
            match *item {
                StatusAttribute::UidValidity(v) => uidvalidity = Some(v),
                StatusAttribute::UidNext(n) => uidnext = Some(n),
                StatusAttribute::Messages(n) => exists = Some(n),
                StatusAttribute::HighestModSeq(m) => highest_modseq = Some(m),
                _ => {}
            }
        }
        let status = match (uidvalidity, uidnext, exists) {
            (Some(uidvalidity), Some(uidnext), Some(exists)) if uidvalidity != 0 => Some(Mailbox {
                uidvalidity,
                uidnext,
                exists,
                highest_modseq,
                read_only: false,
            }),
            _ => None,
        };
        if let Some(status) = status {
            self.statuses.insert(path.to_owned(), status);
        }
        Ok(status)
    }

    async fn open_mailbox(
        &mut self,
        verb: &'static str,
        path: &str,
    ) -> std::result::Result<Mailbox, ReplyError> {
        // A failed SELECT or EXAMINE leaves no mailbox selected (RFC 3501 §6.3.1).
        self.selected = None;
        self.writable = None;
        let mut command = Command::new(verb).mailbox(path)?;
        if self.condstore() {
            command = command.raw("(CONDSTORE)");
        }
        let answer = self
            .run_checked(command, |r| {
                matches!(
                    r,
                    Response::MailboxData(MailboxDatum::Exists(_)) | Response::Data { .. }
                )
            })
            .await?;
        self.selected = Some(path.to_owned());
        let mut mailbox = Mailbox {
            uidvalidity: 0,
            uidnext: 0,
            exists: 0,
            highest_modseq: None,
            read_only: false,
        };
        let mut has_count = false;
        for response in &answer {
            match response {
                Response::MailboxData(MailboxDatum::Exists(n)) => {
                    mailbox.exists = *n;
                    has_count = true;
                }
                Response::Data { outcome, .. } => match outcome.code {
                    Some(ResponseCode::UidValidity(v)) => mailbox.uidvalidity = v,
                    Some(ResponseCode::UidNext(n)) => mailbox.uidnext = n,
                    Some(ResponseCode::HighestModSeq(m)) => mailbox.highest_modseq = Some(m),
                    Some(ResponseCode::ReadOnly) => mailbox.read_only = true,
                    _ => {}
                },
                _ => {}
            }
        }
        if !has_count {
            return Err(ReplyError::Busy(
                "the server did not return the mailbox message count".into(),
            ));
        }
        if mailbox.uidvalidity == 0 {
            return Err(ReplyError::Busy(format!(
                "{verb} {path}: the server gave no UIDVALIDITY"
            )));
        }
        if verb == "SELECT" {
            self.writable = Some(mailbox);
        }
        Ok(mailbox)
    }

    /// `UID FETCH <set> <items> [<modifiers>]`. Answers for UIDs outside `set` (unsolicited
    /// ones, or the highest UID that `n:*` matches when no UID is `n` or above) are dropped.
    /// A long set takes several commands.
    pub(crate) async fn uid_fetch(
        &mut self,
        set: &str,
        items: &str,
        modifiers: Option<&str>,
        budget: Budget,
    ) -> Result<FetchAnswer> {
        let mut answer = FetchAnswer::default();
        for part in uidset::parts(set) {
            let more = self.fetch_part(part, items, modifiers, budget).await?;
            answer.messages.extend(more.messages);
            answer.vanished.extend(more.vanished);
            answer.incomplete |= more.incomplete;
        }
        Ok(answer)
    }

    async fn fetch_part(
        &mut self,
        set: &str,
        items: &str,
        modifiers: Option<&str>,
        budget: Budget,
    ) -> Result<FetchAnswer> {
        let mut command = Command::new("UID FETCH").raw(set).raw(items).budget(budget);
        if let Some(m) = modifiers {
            command = command.raw(m);
        }
        let wanted = Wanted::parse(set);
        let keep = |r: &Response<'_>| match r {
            Response::Fetch(_, attributes) => attributes
                .iter()
                .any(|a| matches!(a, AttributeValue::Uid(uid) if wanted.contains(*uid))),
            Response::Vanished { .. } => true,
            _ => false,
        };
        let mut answer = FetchAnswer::default();
        for response in self.run(command, keep).await? {
            match response {
                Response::Fetch(_, attributes) => {
                    if let Some(f) = fetched(attributes).filter(|f| wanted.contains(f.uid)) {
                        answer.messages.push(f);
                    }
                }
                Response::Vanished { uids, .. } => {
                    answer
                        .vanished
                        .extend(uids.into_iter().flatten().filter(|&u| wanted.contains(u)));
                }
                _ => {}
            }
        }
        answer.incomplete = self.unreadable;
        Ok(answer)
    }

    /// [`Self::uid_fetch`] of a listing in which every message of `set` counts: one whose line
    /// could not be read is in the answer too, with only its UID.
    pub(crate) async fn uid_list(&mut self, set: &str, items: &str) -> Result<FetchAnswer> {
        let mut answer = self.uid_fetch(set, items, None, Budget::Listing).await?;
        if answer.incomplete {
            let read: BTreeSet<u32> = answer.messages.iter().map(|f| f.uid).collect();
            let present = self.uid_present(set).await?;
            answer
                .messages
                .extend(present.difference(&read).map(|&uid| Fetched {
                    uid,
                    ..Fetched::default()
                }));
        }
        Ok(answer)
    }

    /// Runs a search made with [`Command::search`] and returns the UIDs. A completed search
    /// without a `* SEARCH` line found nothing: iCloud leaves the empty line out.
    pub(crate) async fn uid_search(&mut self, search: Command) -> Result<Vec<u32>> {
        Ok(self
            .search_lines(search)
            .await
            .map_err(ReplyError::into_error)?
            .unwrap_or_default())
    }

    /// Runs a search made with [`Command::search`]. Returns `Ok(None)` only when the server
    /// answers `BAD` on a usable connection and a basic `UID SEARCH UNSEEN` probe on the same
    /// mailbox still succeeds, confirming this search form is unsupported. A `NO`, or a `BAD`
    /// where basic search also fails (such as Exchange's `BAD User is authenticated but not
    /// connected.`), returns an error so passing session failures never turn search off.
    pub(crate) async fn try_uid_search(&mut self, search: Command) -> Result<Option<Vec<u32>>> {
        let answer = self.search_lines(search).await;
        self.known_search(answer).await
    }

    /// [`Self::try_uid_search`] for `HEADER Message-ID`. Yandex answers this key with
    /// `NO [UNAVAILABLE]` every time, so `Ok(None)` also comes after several busy answers in a
    /// row, each with a basic search that works.
    pub(crate) async fn try_message_id_search(
        &mut self,
        search: Command,
    ) -> Result<Option<Vec<u32>>> {
        match self.search_lines(search).await {
            Err(ReplyError::Busy(message)) if self.usable() => {
                if self.simple_search_works().await? && self.limits.message_id_search_busy() {
                    Ok(None)
                } else {
                    Err(ReplyError::Busy(message).into_error())
                }
            }
            answer => {
                if answer.is_ok() {
                    self.limits.message_id_search_worked();
                }
                self.known_search(answer).await
            }
        }
    }

    async fn known_search(
        &mut self,
        answer: std::result::Result<Option<Vec<u32>>, ReplyError>,
    ) -> Result<Option<Vec<u32>>> {
        match answer {
            Ok(uids) => Ok(Some(uids.unwrap_or_default())),
            Err(ReplyError::Bad(message)) if self.usable() => {
                if self.simple_search_works().await? {
                    Ok(None)
                } else {
                    Err(Error::Server {
                        message,
                        retry_after: None,
                    })
                }
            }
            Err(e) => Err(e.into_error()),
        }
    }

    /// Probes whether a simple `UID SEARCH UNSEEN` works on the selected mailbox.
    async fn simple_search_works(&mut self) -> Result<bool> {
        match self.search_lines(Command::search().raw("UNSEEN")).await {
            Ok(_) => Ok(true),
            Err(ReplyError::Bad(_)) if self.usable() => Ok(false),
            Err(ReplyError::Other(Error::Rejected(_))) if self.usable() => Ok(false),
            Err(e) => Err(e.into_error()),
        }
    }

    /// All UIDs of the open mailbox that a search with these `keys` finds, sorted. The answer is
    /// complete or an error. ESEARCH (RFC 4731) names thousands of UIDs in one short line.
    pub(crate) async fn uid_search_all(
        &mut self,
        keys: &'static str,
        exists: u32,
    ) -> Result<Vec<u32>> {
        if self.has("ESEARCH") {
            let search = Command::search().raw("RETURN (ALL COUNT)").raw(keys);
            match self.search_lines(search).await {
                Ok(_) => {
                    // More mail than this does not come in one round trip, so such a set has UIDs
                    // that nobody has.
                    let most = u64::from(exists) + 10_000;
                    let asked = format!("h{}", self.next_tag - 1);
                    if let Some((tag, uids, count)) = self.extended.take()
                        && tag == asked
                        && uids.count() == u64::from(count)
                        && u64::from(count) <= most
                    {
                        return Ok(uids.iter().collect());
                    }
                }
                Err(ReplyError::Bad(_)) if self.usable() => {}
                Err(e) => return Err(e.into_error()),
            }
        }
        let uids = self.uid_search(Command::search().raw(keys)).await?;
        if self.unreadable {
            return Err(unreadable_answer());
        }
        let uids: UidSet = uids.into_iter().collect();
        Ok(uids.iter().collect())
    }

    /// The UIDs of `set` that still exist. A search without its result line, or a server that
    /// refuses `UID SEARCH UID` with `BAD` while basic search works, falls back to a FETCH,
    /// whose answer names each message, so a lost line never reads as an expunge. A long set
    /// takes several commands.
    pub(crate) async fn uid_present(&mut self, set: &str) -> Result<BTreeSet<u32>> {
        let mut present = BTreeSet::new();
        for part in uidset::parts(set) {
            present.extend(self.present_part(part).await?);
        }
        Ok(present)
    }

    async fn present_part(&mut self, set: &str) -> Result<BTreeSet<u32>> {
        if !self.limits.search_refused(SearchForm::Uid) {
            let search = Command::search().raw(format!("UID {set}"));
            match self.search_lines(search).await {
                Ok(Some(uids)) => return Ok(uids.into_iter().collect()),
                Ok(None) => {}
                Err(ReplyError::Bad(message)) if self.usable() => {
                    if self.simple_search_works().await? {
                        log::info!(
                            "IMAP: the server refused UID SEARCH UID; falling back to UID FETCH"
                        );
                        self.limits.set_search_refused(SearchForm::Uid);
                    } else {
                        return Err(Error::Server {
                            message,
                            retry_after: None,
                        });
                    }
                }
                Err(e) => return Err(e.into_error()),
            }
        }
        let answer = self.uid_fetch(set, "(UID)", None, Budget::Listing).await?;
        Ok(answer.messages.iter().map(|f| f.uid).collect())
    }

    /// The UIDs of the `* SEARCH` lines, or `None` when the server sent none.
    async fn search_lines(
        &mut self,
        search: Command,
    ) -> std::result::Result<Option<Vec<u32>>, ReplyError> {
        let answer = self
            .run_checked(search, |r| {
                matches!(r, Response::MailboxData(MailboxDatum::Search(_)))
            })
            .await?;
        let mut results = answer
            .into_iter()
            .filter_map(|r| match r {
                Response::MailboxData(MailboxDatum::Search(uids)) => Some(uids),
                _ => None,
            })
            .peekable();
        Ok(results
            .peek()
            .is_some()
            .then(|| results.flatten().collect()))
    }

    /// `UID STORE <set> <+FLAGS.SILENT|-FLAGS.SILENT> (<flags>)`.
    pub(crate) async fn uid_store(
        &mut self,
        set: &UidSet,
        change: &str,
        flags: &[impl Borrow<str>],
    ) -> Result<()> {
        let list = format!("({})", flags.join(" "));
        let command = Command::new("UID STORE")
            .raw(set.to_string())
            .raw(change)
            .raw(list);
        self.run(command, |_| false).await.map(drop)
    }

    /// UID COPY of messages of the selected mailbox. Returns the new UIDs, when the server names
    /// them (UIDPLUS).
    pub(crate) async fn uid_copy(&mut self, set: &UidSet, to: &str) -> Result<Option<Landed>> {
        self.transfer("UID COPY", set, to).await
    }

    /// UID MOVE (RFC 6851). Returns what [`Session::uid_copy`] returns.
    pub(crate) async fn uid_move(&mut self, set: &UidSet, to: &str) -> Result<Option<Landed>> {
        self.transfer("UID MOVE", set, to).await
    }

    async fn transfer(
        &mut self,
        verb: &'static str,
        set: &UidSet,
        to: &str,
    ) -> Result<Option<Landed>> {
        let command = Command::new(verb).raw(set.to_string()).mailbox(to)?;
        let answer = self.run(command, is_copyuid).await?;
        Ok(copyuid(&answer, set))
    }

    /// Removes messages from the selected mailbox: `\Deleted`, then UID EXPUNGE (UIDPLUS).
    /// Never a plain EXPUNGE: it also removes other messages marked `\Deleted`.
    pub(crate) async fn delete(&mut self, set: &UidSet) -> Result<()> {
        if !self.has("UIDPLUS") {
            return Err(Error::Rejected(
                "the server cannot expunge one message (no UIDPLUS)".into(),
            ));
        }
        self.uid_store(set, "+FLAGS.SILENT", &["\\Deleted"]).await?;
        let command = Command::new("UID EXPUNGE").raw(set.to_string());
        self.run(command, |_| false).await.map(drop)
    }

    /// A plain EXPUNGE of the selected mailbox: it removes every message marked `\Deleted`
    /// there, also another client's. Only for the Drafts folder of a server without UIDPLUS.
    pub(crate) async fn expunge_marked(&mut self) -> Result<()> {
        self.run(Command::new("EXPUNGE"), |_| false).await.map(drop)
    }

    /// `APPEND <mailbox> (<flags>) {n}` with the message as the literal.
    pub(crate) async fn append(&mut self, path: &str, raw: &[u8], flags: Flags) -> Result<()> {
        self.append_uid(path, raw, flags).await.map(drop)
    }
    pub(crate) async fn append_uid(
        &mut self,
        path: &str,
        raw: &[u8],
        flags: Flags,
    ) -> Result<Option<(u32, u32)>> {
        let names = [
            (flags.seen, "\\Seen"),
            (flags.starred, "\\Flagged"),
            (flags.answered, "\\Answered"),
            (flags.draft, "\\Draft"),
        ];
        let list: Vec<&str> = names
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, n)| *n)
            .collect();
        let command = Command::new("APPEND")
            .mailbox(path)?
            .raw(format!("({})", list.join(" ")))
            .literal(raw);
        fn location(response: &Response<'_>) -> Option<(u32, u32)> {
            if let Response::Data {
                outcome:
                    Outcome {
                        code: Some(ResponseCode::AppendUid(epoch, uids)),
                        ..
                    },
                ..
            } = response
                && let [UidSetMember::Uid(uid)] = uids.as_slice()
                && *uid > 0
                && *epoch > 0
            {
                return Some((*epoch, *uid));
            }
            None
        }
        let answer = self.run(command, |r| location(r).is_some()).await?;
        Ok(answer.iter().find_map(location))
    }

    /// RFC 5465 with IDLE: this connection reports a change in any folder.
    pub(crate) fn notifies(&self) -> bool {
        self.has("NOTIFY") && self.has("IDLE")
    }

    /// A dedicated read-only session, dropped when the user leaves the folder.
    pub(crate) async fn watch(
        &mut self,
        folder: &str,
        changed: &(dyn Fn() + Send + Sync),
    ) -> Result<()> {
        if !self.has("IDLE") {
            return Ok(());
        }
        self.examine(folder).await?;
        // Close the gap between the caller's first header read and this EXAMINE.
        changed();
        loop {
            self.idle(&mut |_| {
                changed();
                false
            })
            .await?;
        }
    }

    /// One session for every personal folder (RFC 5465), with no folder selected: a change
    /// comes as `STATUS <folder>`. A change that the client cannot map to a folder reports
    /// every watched one, so the engine syncs; it is never lost. A NO or BAD to NOTIFY SET is
    /// [`Error::Rejected`]: the caller watches with IDLE per folder.
    pub(crate) async fn notify(
        &mut self,
        folders: &[String],
        changed: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<()> {
        let all = || folders.iter().for_each(|folder| changed(folder));
        loop {
            let set = Command::new("NOTIFY")
                .raw("SET (personal (MessageNew MessageExpunge FlagChange MailboxName))");
            self.run(set, |_| false).await?;
            // Close the gap to the caller's last read, and to the events an overflow dropped.
            all();
            let mut overflow = false;
            while !overflow {
                self.idle(&mut |event| {
                    match event {
                        Event::Folder(name) => {
                            match folders.iter().find(|f| same_mailbox(f, &name)) {
                                Some(folder) => changed(folder),
                                // Not watched: the engine syncs the account.
                                None => changed(&name),
                            }
                        }
                        Event::Overflow => overflow = true,
                        Event::Selected | Event::Unknown => all(),
                    }
                    overflow
                })
                .await?;
            }
            // After an overflow the server sends no more events until a new NOTIFY SET.
        }
    }

    /// One IDLE command until its renewal after 25 minutes, or until `event` returns true.
    async fn idle(&mut self, event: &mut (dyn FnMut(Event) -> bool + Send)) -> Result<()> {
        let tag = self.tag();
        self.conn.set_budget(Budget::Small as usize);
        self.limits.admit(self.lane).await;
        self.send(&tag, Command::new("IDLE"))
            .await
            .map_err(ReplyError::into_error)?;
        let renewal = tokio::time::Instant::now() + std::time::Duration::from_secs(25 * 60);
        let mut active = false;
        let mut ending = false;
        loop {
            if active && !ending {
                match tokio::time::timeout_at(renewal, self.conn.readable()).await {
                    Ok(result) => result?,
                    Err(_) => {
                        self.conn.write(b"DONE\r\n").await?;
                        ending = true;
                    }
                }
            }
            let line = self.read().await?;
            let stop = match Response::parse(&line) {
                Ok((_, Response::Continue(_))) if !active => {
                    active = true;
                    false
                }
                Ok((
                    _,
                    Response::Expunge(_)
                    | Response::Vanished { .. }
                    | Response::Fetch(_, _)
                    | Response::MailboxData(MailboxDatum::Exists(_)),
                )) => event(Event::Selected),
                Ok((_, Response::MailboxData(MailboxDatum::Status { mailbox, .. }))) => {
                    event(Event::Folder(unquote(&mailbox)))
                }
                // NOTIFY MailboxName: a folder was made, renamed or deleted.
                Ok((_, Response::MailboxData(MailboxDatum::List { .. }))) => event(Event::Unknown),
                Ok((
                    _,
                    Response::Data {
                        status: Status::Bye,
                        ..
                    },
                )) => {
                    return Err(Error::Offline(
                        "The server closed the folder connection.".into(),
                    ));
                }
                Ok((
                    _,
                    Response::Done {
                        tag: t,
                        status,
                        outcome,
                    },
                )) if t.0 == tag => {
                    check("IDLE", status, &outcome, false).map_err(ReplyError::into_error)?;
                    if !ending {
                        return Err(Error::Offline(
                            "The server ended folder notifications.".into(),
                        ));
                    }
                    return Ok(());
                }
                Ok((_, Response::Data { outcome, .. }))
                    if code(info(&outcome)) == Some("NOTIFICATIONOVERFLOW") =>
                {
                    event(Event::Overflow)
                }
                Ok((_, Response::Data { .. } | Response::MailboxData(_))) => false,
                Err(_) if line.starts_with(b"* ") => event(Event::Unknown),
                _ => return Err(unexpected(&line)),
            };
            if stop && !ending {
                self.conn.write(b"DONE\r\n").await?;
                ending = true;
            }
        }
    }

    pub(crate) async fn noop(&mut self) -> Result<()> {
        self.run(Command::new("NOOP"), |_| false).await.map(drop)
    }

    /// Sends a command and collects the untagged answers that `keep` wants until its tagged
    /// end. Other untagged answers (unsolicited EXISTS, EXPUNGE, FETCH…) are dropped.
    async fn run(
        &mut self,
        command: Command,
        keep: impl Fn(&Response<'_>) -> bool,
    ) -> Result<Vec<Response<'static>>> {
        self.run_checked(command, keep)
            .await
            .map_err(ReplyError::into_error)
    }

    /// [`Self::exchange`], with the command named in the text of a lost connection. Only the
    /// name: the arguments can hold a password.
    async fn run_checked(
        &mut self,
        command: Command,
        keep: impl Fn(&Response<'_>) -> bool,
    ) -> std::result::Result<Vec<Response<'static>>, ReplyError> {
        let name = command.name;
        self.refusal = None;
        self.exchange(command, keep).await.map_err(|e| {
            self.refusal = match &e {
                ReplyError::Bad(_) => Some(Refusal::Bad),
                e if e.is_refusal() => Some(Refusal::No),
                _ => None,
            };
            match e {
                ReplyError::Other(Error::Offline(text)) => {
                    ReplyError::Other(Error::Offline(format!("{name}: {text}")))
                }
                e => e,
            }
        })
    }

    async fn exchange(
        &mut self,
        command: Command,
        keep: impl Fn(&Response<'_>) -> bool,
    ) -> std::result::Result<Vec<Response<'static>>, ReplyError> {
        let tag = self.tag();
        let (name, sign_in) = (command.name, command.sign_in);
        self.unreadable = false;
        self.extended = None;
        self.conn.set_budget(command.budget as usize);
        let pass = self.limits.admit(self.lane).await;
        self.send(&tag, command).await?;
        let mut answer = Vec::new();
        loop {
            let line = self.read().await?;
            match Response::parse(&line) {
                Ok((
                    _,
                    Response::Done {
                        tag: t,
                        status,
                        outcome,
                    },
                )) if t.0 == tag => {
                    if is_throttled(info(&outcome)) {
                        self.limits.throttled(pass).await;
                    }
                    check(name, status, &outcome, sign_in)?;
                    self.last_used = Instant::now();
                    // The tagged OK can carry a response code (COPYUID); `keep` sees it as an
                    // untagged OK.
                    let ok = Response::Data {
                        status: Status::Ok,
                        outcome,
                    };
                    if keep(&ok) {
                        answer.push(ok.into_owned());
                    }
                    return Ok(answer);
                }
                Ok((_, Response::Continue(_))) => return Err(unexpected(&line).into()),
                Ok((
                    _,
                    Response::Data {
                        status: Status::Bye,
                        outcome,
                    },
                )) => {
                    return Err(self.closed(name, info(&outcome), Some(pass)).await.into());
                }
                Ok((_, response)) if keep(&response) => answer.push(response.into_owned()),
                Ok(_) => {}
                // Some servers send untagged lines that `imap-proto` does not know. The caller
                // must hear of one that names messages: a missing line reads as missing mail.
                Err(_) if line.starts_with(b"* ") => {
                    if let Some(namespaces) = Namespaces::parse(&line) {
                        self.namespaces = Some(namespaces);
                    } else if let Some(found) = extended_search(&line) {
                        self.extended = Some(found);
                    } else if names_messages(&line) {
                        log::warn!("{name}: a line of the IMAP server could not be read");
                        self.unreadable = true;
                    }
                }
                Err(_) => return Err(unexpected(&line).into()),
            }
        }
    }

    /// Sends the commands together and reads all the answers. A command that the server refuses
    /// has no lines in them.
    async fn together(
        &mut self,
        commands: Vec<Command>,
        keep: impl Fn(&Response<'_>) -> bool,
    ) -> Result<Vec<Response<'static>>> {
        let groups = self.grouped(commands, keep).await?;
        Ok(groups
            .into_iter()
            .filter_map(Result::ok)
            .flatten()
            .collect())
    }

    /// Sends the commands together and gives the answer of each, or its refusal. A server answers
    /// in the order of the commands when a line does not tell which one it belongs to (RFC 3501
    /// 5.5), so a line is of the first command without its tagged end.
    async fn grouped(
        &mut self,
        commands: Vec<Command>,
        keep: impl Fn(&Response<'_>) -> bool,
    ) -> Result<Vec<Result<Vec<Response<'static>>>>> {
        let mut groups: Vec<_> = commands.iter().map(|_| Ok(Vec::new())).collect();
        let mut open = Vec::new();
        let mut text = Vec::new();
        let mut last_pass = None;
        self.conn.set_budget(Budget::Listing as usize);
        for (i, command) in commands.into_iter().enumerate() {
            let [Part::Text(line)] = command.parts.as_slice() else {
                // A literal waits for the go-ahead of the server, so it goes alone.
                match self.run(command, &keep).await {
                    Ok(lines) => groups[i] = Ok(lines),
                    Err(e) if self.refusal.is_some() && self.usable() => groups[i] = Err(e),
                    Err(e) => return Err(e),
                }
                continue;
            };
            last_pass = Some(self.limits.admit(self.lane).await);
            let tag = self.tag();
            text.extend_from_slice(format!("{tag} {line}\r\n").as_bytes());
            open.push((tag, command.name, i));
        }
        self.conn.write(&text).await?;
        while !open.is_empty() {
            let line = self.read().await?;
            match Response::parse(&line) {
                Ok((
                    _,
                    Response::Done {
                        tag,
                        status,
                        outcome,
                    },
                )) if open.iter().any(|(open, ..)| *open == tag.0) => {
                    let at = open.iter().position(|(open, ..)| *open == tag.0);
                    let (_, name, i) = open.remove(at.expect("the guard found it"));
                    if let Err(e) = check(name, status, &outcome, false) {
                        groups[i] = Err(e.into_error());
                    }
                    if is_throttled(info(&outcome))
                        && let Some(pass) = last_pass.take()
                    {
                        self.limits.throttled(pass).await;
                    }
                }
                Ok((
                    _,
                    Response::Data {
                        status: Status::Bye,
                        outcome,
                    },
                )) => {
                    return Err(self.closed(open[0].1, info(&outcome), last_pass).await);
                }
                Ok((_, response)) if keep(&response) => {
                    if let Ok(lines) = &mut groups[open[0].2] {
                        lines.push(response.into_owned());
                    }
                }
                Ok(_) => {}
                Err(_) if line.starts_with(b"* ") => {}
                Err(_) => return Err(unexpected(&line)),
            }
        }
        self.last_used = Instant::now();
        Ok(groups)
    }

    /// The error of an untagged BYE. A throttled one holds the account.
    async fn closed(&self, name: &str, text: &str, pass: Option<Pass>) -> Error {
        if !is_throttled(text) {
            return Error::Offline(format!("the server closed the connection: {text}"));
        }
        if let Some(pass) = pass {
            self.limits.throttled(pass).await;
        }
        Error::Server {
            message: format!("{name}: the server closed the connection: {text}"),
            retry_after: Some(THROTTLE_SECS),
        }
    }

    async fn send(&mut self, tag: &str, command: Command) -> std::result::Result<(), ReplyError> {
        let mut line = format!("{tag} ").into_bytes();
        for part in command.parts {
            match part {
                Part::Text(t) => line.extend_from_slice(t.as_bytes()),
                Part::Literal(bytes) => {
                    self.conn.write(&line).await?;
                    line.clear();
                    self.wait_for_continue(tag, command.name).await?;
                    line.extend_from_slice(&bytes);
                }
            }
        }
        line.extend_from_slice(b"\r\n");
        self.conn.write(&line).await.map_err(Into::into)
    }

    async fn wait_for_continue(
        &mut self,
        tag: &str,
        name: &str,
    ) -> std::result::Result<(), ReplyError> {
        loop {
            let line = self.read().await?;
            match Response::parse(&line) {
                Ok((_, Response::Continue(_))) => return Ok(()),
                Ok((
                    _,
                    Response::Done {
                        tag: t,
                        status,
                        outcome,
                    },
                )) if t.0 == tag => {
                    check(name, status, &outcome, false)?;
                    return Err(unexpected(&line).into());
                }
                _ => {}
            }
        }
    }

    /// One answer line with its literals, counted in the account's byte budget.
    async fn read(&mut self) -> Result<Vec<u8>> {
        let line = read_raw(&mut self.conn).await?;
        self.limits.received(line.len()).await;
        Ok(line)
    }

    async fn write(&mut self, line: String) -> Result<()> {
        self.conn.write(line.as_bytes()).await
    }

    fn tag(&mut self) -> String {
        let tag = format!("h{}", self.next_tag);
        self.next_tag += 1;
        tag
    }
}

/// The error of an answer that names messages in a form that the client cannot read.
pub(crate) fn unreadable_answer() -> Error {
    Error::Server {
        message: "The mail server named its messages only in part.".into(),
        retry_after: None,
    }
}

/// Reads `* ESEARCH (TAG "h7") UID COUNT 3 ALL 1:2,9` (RFC 4731). An empty result has no `ALL`.
fn extended_search(line: &[u8]) -> Option<(String, UidSet, u32)> {
    let line = std::str::from_utf8(line).ok()?.trim_end();
    let head = line.get(..10)?;
    if !head.eq_ignore_ascii_case("* ESEARCH ") {
        return None;
    }
    let (tag, rest) = line[10..].trim_start().strip_prefix('(')?.split_once(')')?;
    let (word, tag) = tag.split_once(' ')?;
    let mut words = rest.split_ascii_whitespace();
    if !word.eq_ignore_ascii_case("TAG") || !words.next()?.eq_ignore_ascii_case("UID") {
        return None;
    }
    let (mut uids, mut count) = (UidSet::default(), None);
    while let Some(key) = words.next() {
        let value = words.next()?;
        if key.eq_ignore_ascii_case("ALL") {
            uids = UidSet::parse(value)?;
        } else if key.eq_ignore_ascii_case("COUNT") {
            count = value.parse().ok();
        }
    }
    Some((tag.trim().trim_matches('"').to_owned(), uids, count?))
}

/// True for a `* <number> FETCH`, `* VANISHED` or `* SEARCH` line.
fn names_messages(line: &[u8]) -> bool {
    let mut words = line[2..].split(u8::is_ascii_whitespace);
    match words.next() {
        Some(word) if word.eq_ignore_ascii_case(b"VANISHED") => true,
        Some(word) if word.eq_ignore_ascii_case(b"SEARCH") => true,
        Some(word) if word.iter().all(u8::is_ascii_digit) => words
            .next()
            .is_some_and(|kind| kind.eq_ignore_ascii_case(b"FETCH")),
        _ => false,
    }
}

/// What an IDLE line says.
enum Event {
    /// EXISTS, EXPUNGE, VANISHED or FETCH in the selected folder.
    Selected,
    /// A NOTIFY `STATUS` for this folder.
    Folder(String),
    /// The server dropped events (RFC 5465 `NOTIFICATIONOVERFLOW`).
    Overflow,
    /// A line that names no folder the client knows.
    Unknown,
}

/// Reads one response with its literals (`{n}` at a line end, then n bytes).
async fn read_raw(conn: &mut Conn) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    loop {
        let start = buf.len();
        conn.read_line(&mut buf).await?;
        match literal_len(&buf[start..]) {
            Some(len) => conn.read_exact(&mut buf, len).await?,
            None => return Ok(buf),
        }
    }
}

/// The length of a literal that ends this line: `{12}\r\n` or `{12+}\r\n`.
fn literal_len(line: &[u8]) -> Option<usize> {
    let line = line.strip_suffix(b"\n")?;
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let line = line.strip_suffix(b"}")?;
    let open = line.iter().rposition(|&b| b == b'{')?;
    let digits = &line[open + 1..];
    let digits = digits.strip_suffix(b"+").unwrap_or(digits);
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// The UIDs a fetch asked for: a set, or `n:*`.
struct Wanted {
    set: UidSet,
    from: Option<u32>,
}

impl Wanted {
    fn parse(set: &str) -> Self {
        let (set, from) = match set.strip_suffix(":*") {
            Some(open) => {
                let (prefix, lower) = open.rsplit_once(',').unwrap_or(("", open));
                (prefix, lower.parse().ok())
            }
            None => (set, None),
        };
        Self {
            set: UidSet::parse(set).unwrap_or_default(),
            from,
        }
    }

    fn contains(&self, uid: u32) -> bool {
        self.from.is_some_and(|from| uid >= from) || self.set.contains(uid)
    }
}

fn fetched(attributes: Vec<AttributeValue<'_>>) -> Option<Fetched> {
    let mut f = Fetched::default();
    for attribute in attributes {
        match attribute {
            AttributeValue::Uid(uid) => f.uid = uid,
            AttributeValue::GmailMsgId(id) => f.gmail_id = Some(id),
            AttributeValue::GmailThrId(id) => f.gmail_thread = Some(id),
            AttributeValue::GmailLabels(labels) => {
                f.gmail_labels = Some(labels.iter().map(|label| unquote(label)).collect());
            }
            AttributeValue::Flags(list) => {
                f.flags = Some(flags(&list));
                f.marked = list.iter().any(|f| f.eq_ignore_ascii_case("\\Deleted"));
            }
            AttributeValue::InternalDate(date) => f.internal_date = internal_date(&date),
            AttributeValue::Rfc822Size(size) => f.size = Some(size),
            AttributeValue::BodyStructure(s) => f.structure = Some(s.into_owned()),
            AttributeValue::BodySection {
                section,
                data: Some(data),
                ..
            } => {
                let data = data.into_owned();
                match section {
                    None => f.body = Some(data),
                    Some(SectionPath::Full(_)) => f.header = Some(data),
                    Some(SectionPath::Part(..)) => f.part = Some(data),
                }
            }
            _ => {}
        }
    }
    // Gmail reports a draft's `\Draft` only as a label when the message is fetched through
    // another mailbox (All Mail): a draft that Hyperbox had saved showed as a sent message.
    if let (Some(flags), Some(labels)) = (f.flags.as_mut(), &f.gmail_labels)
        && labels.iter().any(|label| {
            label.eq_ignore_ascii_case("\\Draft") || label.eq_ignore_ascii_case("\\Drafts")
        })
    {
        flags.draft = true;
    }
    (f.uid != 0).then_some(f)
}

/// IMAP system flags to [`Flags`].
pub(crate) fn flags(list: &[Cow<'_, str>]) -> Flags {
    let has = |name: &str| list.iter().any(|f| f.eq_ignore_ascii_case(name));
    Flags {
        seen: has("\\Seen"),
        starred: has("\\Flagged"),
        answered: has("\\Answered"),
        draft: has("\\Draft"),
    }
}

/// `17-Jul-1996 02:44:25 -0700` to Unix seconds.
pub(crate) fn internal_date(text: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let mut words = text.split_whitespace();
    let mut date = words.next()?.split('-');
    let (time, zone) = (words.next()?, words.next()?);
    let day: i64 = date.next()?.parse().ok()?;
    let month_name = date.next()?.to_ascii_lowercase();
    let month = MONTHS.iter().position(|m| *m == month_name)? as i64 + 1;
    let year: i64 = date.next()?.parse().ok()?;
    let mut hms = time.split(':').map(|p| p.parse::<i64>().ok());
    let (h, m, s) = (hms.next()??, hms.next()??, hms.next()??);
    let sign = match zone.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let zone: i64 = zone.get(1..)?.parse().ok()?;
    // Bounds keep the arithmetic below from overflowing on a bad date.
    let valid = (1..=9999).contains(&year)
        && (1..=31).contains(&day)
        && (0..24).contains(&h)
        && (0..60).contains(&m)
        && (0..=60).contains(&s)
        && (0..2400).contains(&zone);
    if !valid {
        return None;
    }
    let offset = sign * ((zone / 100) * 3600 + (zone % 100) * 60);
    Some(days_from_civil(year, month, day) * 86_400 + h * 3600 + m * 60 + s - offset)
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn info<'a>(outcome: &'a Outcome<'_>) -> &'a str {
    outcome.information.as_deref().unwrap_or("")
}

/// How the server refused the last command: a `NO` (a busy one too) or a `BAD`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Refusal {
    No,
    Bad,
}

/// Keeps a tagged `BAD` apart from `NO` inside `session` so callers that learn unsupported
/// command forms (`UID SEARCH`) never turn search off on a passing operational `NO`.
enum ReplyError {
    Bad(String),
    Busy(String),
    Other(Error),
}

impl From<Error> for ReplyError {
    fn from(error: Error) -> Self {
        Self::Other(error)
    }
}

impl ReplyError {
    /// The server refused this one command, for good or for now. A limit of the account
    /// ([`THROTTLE_SECS`]) is not a refusal.
    fn is_refusal(&self) -> bool {
        matches!(
            self,
            Self::Bad(_) | Self::Busy(_) | Self::Other(Error::Rejected(_))
        )
    }

    fn into_error(self) -> Error {
        match self {
            Self::Bad(message) => Error::Rejected(message),
            Self::Busy(message) => Error::Server {
                message,
                retry_after: None,
            },
            Self::Other(error) => error,
        }
    }
}

/// A tagged end: OK, or the error for NO and BAD. A NO to a sign-in is [`Error::Auth`] (a
/// wrong or expired credential); a BAD never is.
fn check(
    name: &str,
    status: Status,
    outcome: &Outcome<'_>,
    sign_in: bool,
) -> std::result::Result<(), ReplyError> {
    let text = info(outcome);
    let message = format!("{name}: {text}");
    match status {
        Status::Ok => Ok(()),
        _ if is_throttled(text) => Err(ReplyError::Other(Error::Server {
            message,
            retry_after: Some(THROTTLE_SECS),
        })),
        _ if is_busy(text) => Err(ReplyError::Busy(message)),
        Status::No if sign_in => Err(ReplyError::Other(Error::Auth(message))),
        Status::Bad => Err(ReplyError::Bad(message)),
        _ => Err(ReplyError::Other(Error::Rejected(message))),
    }
}

/// An OK with COPYUID: untagged (MOVE, RFC 6851 4.3) or tagged (COPY, RFC 4315 3).
fn is_copyuid(response: &Response<'_>) -> bool {
    matches!(
        response,
        Response::Data {
            status: Status::Ok,
            outcome: Outcome {
                code: Some(ResponseCode::CopyUid(..)),
                ..
            },
        }
    )
}

/// Where COPYUID says that messages are now (RFC 4315).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Landed {
    pub(crate) uidvalidity: u32,
    /// Each old UID with its new one.
    pub(crate) uids: Vec<(u32, u32)>,
}

/// The COPYUID of an answer to a command for the `asked` messages. `None` when it is missing or
/// when it does not name each message once: a wrong pair would name another message.
fn copyuid(answer: &[Response<'_>], asked: &UidSet) -> Option<Landed> {
    let mut codes = answer.iter().filter_map(|r| match r {
        Response::Data {
            outcome:
                Outcome {
                    code: Some(ResponseCode::CopyUid(uidvalidity, source, destination)),
                    ..
                },
            ..
        } => Some((*uidvalidity, source, destination)),
        _ => None,
    });
    let (uidvalidity, source, destination) = codes.next()?;
    if uidvalidity == 0 || codes.next().is_some() {
        return None;
    }
    let most = asked.iter().count();
    let (source, destination) = (listed(source, most)?, listed(destination, most)?);
    let distinct = |uids: &[u32]| uids.iter().collect::<BTreeSet<_>>().len() == uids.len();
    let valid = source.len() == destination.len()
        && source.iter().all(|&uid| asked.contains(uid))
        && distinct(&source)
        && distinct(&destination);
    valid.then(|| Landed {
        uidvalidity,
        uids: source.into_iter().zip(destination).collect(),
    })
}

/// The UIDs of a COPYUID set in its order, or `None` when there are more than `most`: a range of
/// a broken server can name four billion. A range always counts up.
fn listed(set: &[UidSetMember], most: usize) -> Option<Vec<u32>> {
    let mut uids = Vec::new();
    for member in set {
        let (a, b) = match member {
            UidSetMember::Uid(uid) => (*uid, *uid),
            UidSetMember::UidRange(range) => (*range.start(), *range.end()),
        };
        let (first, last) = (a.min(b), a.max(b));
        if first == 0 || (last - first) as usize >= most - uids.len() {
            return None;
        }
        uids.extend(first..=last);
    }
    Some(uids)
}

fn is_capabilities(response: &Response<'_>) -> bool {
    matches!(response, Response::Capabilities(_))
}

fn list_all() -> Command {
    Command::new("LIST")
        .string("")
        .string("*")
        .budget(Budget::Listing)
}

/// A line of LIST or of LSUB: the parser gives both as the same.
fn is_listed(r: &Response<'_>) -> bool {
    matches!(r, Response::MailboxData(MailboxDatum::List(_)))
}

fn listed_lines(answer: Vec<Response<'static>>) -> Vec<Listed> {
    let lines = answer.into_iter().filter_map(|r| match r {
        Response::MailboxData(MailboxDatum::List(l)) => Some(Listed {
            path: unquote(&l.name),
            delimiter: l.delimiter.map(Cow::into_owned),
            attributes: l.name_attributes,
        }),
        _ => None,
    });
    lines.collect()
}

/// INBOX is case-insensitive; other names are compared as they are.
pub(crate) fn same_mailbox(a: &str, b: &str) -> bool {
    a == b || (a.eq_ignore_ascii_case("INBOX") && b.eq_ignore_ascii_case("INBOX"))
}

/// `imap-proto` gives a quoted mailbox name with its escapes; `\\` and `\"` are one character.
pub(crate) fn unquote(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        match (c, chars.clone().next()) {
            ('\\', Some(next @ ('\\' | '"'))) => {
                out.push(next);
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out
}

/// The response code at the start of a status text: `LIMIT` of `[LIMIT] too many`.
fn code(text: &str) -> Option<&str> {
    let code = text.trim_start().strip_prefix('[')?;
    code.split([']', ' ']).next()
}

/// Response codes (RFC 5530) that mean "try again later".
fn is_busy(text: &str) -> bool {
    code(text).is_some_and(|code| {
        ["UNAVAILABLE", "INUSE", "LIMIT", "SERVERBUG"]
            .iter()
            .any(|c| code.eq_ignore_ascii_case(c))
    })
}

/// The server limits this account's traffic (Microsoft, Gmail): wait before the next command.
fn is_throttled(text: &str) -> bool {
    code(text).is_some_and(|code| code.eq_ignore_ascii_case("THROTTLED"))
}

/// `error`, the text of a refused command (see [`check`]), says that the mailbox does not exist.
pub(crate) fn says_nonexistent(error: &str) -> bool {
    has_code(error, &["NONEXISTENT"])
}

/// `error`, the text of a refused command (see [`check`]), has one of the response `codes`.
pub(crate) fn has_code(error: &str, codes: &[&str]) -> bool {
    let code = error.split_once(": ").and_then(|(_, text)| code(text));
    code.is_some_and(|code| codes.iter().any(|c| code.eq_ignore_ascii_case(c)))
}

fn unexpected(line: &[u8]) -> Error {
    let text = String::from_utf8_lossy(&line[..line.len().min(120)]);
    Error::Server {
        message: format!("unexpected answer from the server: {}", text.trim_end()),
        retry_after: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pairs of a COPYUID in the answer to a command for the `asked` UIDs.
    fn pairs(code: &str, asked: std::ops::RangeInclusive<u32>) -> Option<Vec<(u32, u32)>> {
        let line = format!("* OK [COPYUID {code}] done\r\n");
        let (_, answer) = Response::parse(line.as_bytes()).ok()?;
        copyuid(&[answer], &asked.collect()).map(|landed| landed.uids)
    }

    #[test]
    fn copyuid_pairs_the_uids_in_their_order() {
        let all = Some(vec![(1, 10), (2, 11), (3, 12)]);
        assert_eq!(pairs("9 1:3 10:12", 1..=3), all);
        assert_eq!(pairs("9 1,2:3 10:11,12", 1..=3), all);
        // A range has no direction (RFC 3501), but the order of a list counts.
        assert_eq!(pairs("9 3:1 12:10", 1..=3), all);
        assert_eq!(
            pairs("9 3,1 10,12", 1..=3),
            Some(vec![(3, 10), (1, 12)]),
            "fewer than asked"
        );
    }

    #[test]
    fn a_copyuid_that_does_not_fit_gives_no_pair() {
        for code in [
            "0 1:3 10:12",
            "9 1:3 10:11",
            "9 1:2 10:12",
            "9 1:3 10:13",
            "9 1:3 10,10,11",
            "9 1,1,2 10:12",
            "9 2:4 10:12",
            "9 0:2 10:12",
            "9 1:4294967295 1:4294967295",
            "9 1:3 1:4294967295",
            "9 1:3 4294967295:1",
            "9 1:3 1:2,4294967290:4294967295",
        ] {
            assert_eq!(pairs(code, 1..=3), None, "{code}");
        }
        let two = "* OK [COPYUID 9 1:2 10:11] done\r\n";
        let answers = [two; 2].map(|line| Response::parse(line.as_bytes()).unwrap().1);
        assert_eq!(copyuid(&answers, &(1..=2).collect()), None);
    }

    #[test]
    fn copyuid_survives_garbage() {
        for input in crate::fuzz::inputs(b"* OK [COPYUID 0123456789:,*] \r\n", 5000) {
            let mut line = b"* OK [COPYUID ".to_vec();
            line.extend(&input);
            line.extend(b"] done\r\n");
            if let Ok((_, answer)) = Response::parse(&line)
                && let Some(landed) = copyuid(&[answer], &(1..=9).collect())
            {
                assert!(landed.uids.len() <= 9);
                assert!(landed.uids.iter().all(|(old, _)| (1..=9).contains(old)));
            }
        }
    }

    #[test]
    fn survives_garbage_from_the_server() {
        let alphabet =
            b"* 1 FETCH (UID BODY[] {5}\r\n) \"\\-:+09Jan VANISHED OK NO [UIDVALIDITY 9]";
        for input in crate::fuzz::inputs(alphabet, 5000) {
            let _ = literal_len(&input);
            let text = String::from_utf8_lossy(&input);
            let _ = internal_date(&text);
            if let Ok((_, Response::Fetch(_, attributes))) = Response::parse(&input) {
                let _ = fetched(attributes);
            }
        }
        assert_eq!(
            internal_date("99999999999-Jan-99999999999 99:99:99 +9999"),
            None
        );
        assert_eq!(
            literal_len(b"* 1 FETCH (BODY[] {99999999999999999999999}\r\n"),
            None
        );
    }

    #[test]
    fn reads_an_extended_search() {
        let read = |line: &str| {
            extended_search(line.as_bytes()).map(|(tag, uids, n)| (tag, uids.to_string(), n))
        };
        let found = |uids: &str, n| Some(("h7".to_owned(), uids.to_owned(), n));
        assert_eq!(
            read("* ESEARCH (TAG \"h7\") UID COUNT 3 ALL 1:2,9\r\n"),
            found("1:2,9", 3)
        );
        assert_eq!(
            read("* esearch (tag \"h7\") uid all 4 count 1\r\n"),
            found("4", 1)
        );
        assert_eq!(read("* ESEARCH (TAG \"h7\") UID COUNT 0\r\n"), found("", 0));
        for bad in [
            "* ESEARCH (TAG \"h7\") COUNT 1 ALL 4\r\n",
            "* ESEARCH (TAG \"h7\") UID ALL 4\r\n",
            "* ESEARCH (TAG \"h7\") UID COUNT 1 ALL 4:*\r\n",
            "* ESEARCH UID COUNT 1 ALL 4\r\n",
            "* SEARCH 4\r\n",
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
        for input in crate::fuzz::inputs(b"* ESEARCH (TAG \"h7\") UID COUNT ALL 19:,", 5000) {
            let _ = extended_search(&input);
        }
    }

    #[test]
    fn a_gmail_draft_label_is_the_draft_flag() {
        let parse = |line: &[u8]| match Response::parse(line) {
            Ok((_, Response::Fetch(_, attributes))) => fetched(attributes).unwrap(),
            other => panic!("{other:?}"),
        };
        let through_all_mail = parse(
            b"* 1 FETCH (UID 7 FLAGS (\\Seen) X-GM-LABELS (\"\\\\Draft\" \"\\\\Important\"))\r\n",
        );
        assert!(through_all_mail.flags.unwrap().draft);
        let not_a_draft =
            parse(b"* 1 FETCH (UID 8 FLAGS (\\Seen) X-GM-LABELS (\"\\\\Inbox\"))\r\n");
        assert!(!not_a_draft.flags.unwrap().draft);
        let no_labels = parse(b"* 1 FETCH (UID 9 FLAGS (\\Seen \\Draft))\r\n");
        assert!(no_labels.flags.unwrap().draft);
    }

    #[test]
    fn parses_internal_dates() {
        assert_eq!(internal_date("01-Jan-1970 00:00:00 +0000"), Some(0));
        assert_eq!(
            internal_date("17-Jul-1996 02:44:25 -0700"),
            Some(837_596_665)
        );
        assert_eq!(
            internal_date(" 9-Nov-2026 10:00:00 +0200"),
            Some(1_794_211_200)
        );
        assert_eq!(internal_date("yesterday"), None);
    }

    #[test]
    fn finds_literals_at_line_ends() {
        assert_eq!(literal_len(b"* 1 FETCH (BODY[] {12}\r\n"), Some(12));
        assert_eq!(literal_len(b"a LOGIN {5+}\r\n"), Some(5));
        assert_eq!(literal_len(b"* OK done\r\n"), None);
    }

    #[test]
    fn quotes_plain_strings_and_sends_others_as_literals() {
        let c = Command::new("LOGIN").string("lina").string("pa\"ss\\");
        assert!(matches!(&c.parts[..], [Part::Text(t)] if t == r#"LOGIN "lina" "pa\"ss\\""#));
        let c = Command::new("LOGIN").string("lina").string("pässword");
        assert!(matches!(&c.parts[..],
            [Part::Text(t), Part::Literal(l)] if t == "LOGIN \"lina\" {9}\r\n" && l == "pässword".as_bytes()));
    }

    #[test]
    fn knows_busy_codes() {
        assert!(is_busy("[UNAVAILABLE] try later"));
        assert!(is_busy(" [inuse] locked"));
        assert!(!is_busy("[ALERT] no"));
        assert!(!is_busy("no such message"));
        assert!(!is_busy("[THROTTLED] slow down"));
        assert!(is_throttled("[THROTTLED] slow down"));
        assert!(is_throttled("[throttled]"));
        assert!(!is_throttled("[UNAVAILABLE] THROTTLED"));
        assert!(!is_throttled("THROTTLED"));
        assert!(!is_throttled("["));
    }
}
