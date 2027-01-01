//! One native alert per account for the mail its "Notify me about" choice covers. Keep only
//! the message identities in the current alert, so a sync can withdraw read or archived mail
//! without loading bodies. A mail with a sign-in code has an alert of its own that shows the code.
//! Calendar reminders: one per event occurrence (`reminders`).
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::original_message::qobject::{
    hyperbox_app_copy_text as copy_text, hyperbox_app_owns_clipboard as owns_clipboard,
};
use cxx_qt::CxxQtThread;
use cxx_qt_lib::QString;
use hyperbox_core::contract::model::{
    AccountId, CODE_LIFETIME_MS, MessageId, ThreadId, ThreadRow, Timestamp,
};
use hyperbox_core::contract::store::NoticeMessage;
use hyperbox_desktop::notifications::{
    self as desktop, Category, NoticeEvent, NoticeId, Notifier, debug,
};
use hyperbox_desktop::sound::Sound;
use hyperbox_sync::{AccountState, CalendarOutcome, Event, OutboxId, OutboxState};
use jiff::tz::TimeZone;
use tokio::sync::{broadcast, mpsc, watch};

use super::calendar_watch::{self as watch_cal, Clock, Kind, Seen};
use super::reminders::{self, Upcoming};
use super::{Preferences, Scope, qobject::DesktopNotifications};
use crate::service::service;

/// Why the account's new mail gets no notification now: its preferences, or the account is out
/// of the unified mailboxes.
fn mail_blocked(prefs: &Preferences, account: AccountId) -> Option<&'static str> {
    prefs.blocked(account).or_else(|| {
        service()
            .account(account)
            .is_some_and(|a| !crate::mailbox::in_unified(&a))
            .then_some("the account is out of the Unified Inbox")
    })
}

/// The mail that "Notify me about" covers.
fn covered(mut rows: Vec<NoticeMessage>, scope: Scope) -> Vec<NoticeMessage> {
    match scope {
        Scope::All => {}
        Scope::People => rows.retain(|r| !r.automated),
        Scope::Nothing => rows.clear(),
    }
    rows
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Mail(AccountId),
    /// The newest sign-in code of one sender, by a hash of the sender's address.
    Code(AccountId, u64),
    /// "Remind me if no reply" fired for this thread.
    NoReply(AccountId, i64),
    SignIn(AccountId),
    Failed(AccountId, OutboxId),
    Background,
    /// A reminder for one event occurrence (the store's id): C1, C1a, C1b, C2.
    Event(i64),
    /// C2b: 2+ missed reminders at once.
    Missed,
    /// C8: many calendar changes for one account at once.
    Updates(AccountId),
    /// A booking change (booking.md H-6), by a hash of the booking id; 0 is "Booking cannot
    /// reach your calendar".
    Booking(u64),
    /// A new version of Hyperbox: one at a time, updated in place as the update moves on.
    AppUpdate,
}

/// What the app asks the worker for, besides the settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Request {
    /// The window closed for the first time and Hyperbox runs on in the background.
    StillRunning,
    /// A new version: its text, and the label of the button that takes the next step.
    AppUpdate {
        title: String,
        body: String,
        button: Option<String>,
    },
}

impl Key {
    fn calendar(self) -> bool {
        matches!(
            self,
            Key::Event(_) | Key::Missed | Key::Updates(_) | Key::Booking(_)
        )
    }

    /// The sound of a new notice; the app's own notices are silent.
    fn sound(self) -> Option<Sound> {
        match self {
            Key::Mail(_) | Key::Code(..) | Key::NoReply(..) => Some(Sound::NewMail),
            Key::Failed(..) => Some(Sound::Failed),
            Key::Event(_) | Key::Missed | Key::Updates(_) | Key::Booking(_) => {
                Some(Sound::Calendar)
            }
            Key::SignIn(_) | Key::Background | Key::AppUpdate => None,
        }
    }
}

fn hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn booking_key(id: &str) -> u64 {
    hash(id).max(1)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Notice {
    title: String,
    body: String,
    // New mail opens the thread it names. A catch-up summary opens the account's Inbox.
    thread: Option<i64>,
    event: Option<EventTarget>,
}

/// Where a calendar notification's click and its buttons go.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EventTarget {
    account: AccountId,
    /// The local date that the calendar opens on.
    date: String,
    join: Option<String>,
    kind: Notifies,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Notifies {
    /// C1–C2: closes when the event ends.
    Reminder,
    /// C4: Yes, Maybe, No answer it; closes when it is answered (CR9).
    Invitation { etag: String, series: bool },
    /// C5: opens the event card.
    Change,
    /// C6, C8: the event is gone; the click opens its day.
    Day,
}

const JOIN: &str = "join";
/// The button of a sign-in code.
const COPY: &str = "copy";
/// The app update's button: "Update now" or "Restart to update".
const UPDATE: &str = "update";
const ANSWERS: [(&str, &str); 3] = [
    ("accepted", "Yes"),
    ("tentative", "Maybe"),
    ("declined", "No"),
];

/// How long the compositor has to refuse a copy.
const COPY_ANSWER: Duration = Duration::from_millis(300);

/// Puts the code on the clipboard. The notification has the focus then, not Hyperbox, and GNOME
/// refuses such a copy a moment later without an error: the copy goes another way then.
fn copy_code(qt: &CxxQtThread<DesktopNotifications>, code: String) {
    let text = QString::from(code.as_str());
    let _ = qt.queue(move |_| copy_text(&text));
    let qt = qt.clone();
    service().spawn(async move {
        tokio::time::sleep(COPY_ANSWER).await;
        let _ = qt.queue(move |_| {
            if !owns_clipboard() {
                crate::platform::current().copy_refused(&code);
            }
        });
    });
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn line(value: &str) -> String {
    value
        .chars()
        .take(320)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn text_or(value: &str, fallback: &str) -> String {
    let value = line(value);
    if value.is_empty() {
        fallback.into()
    } else {
        value
    }
}

fn sender(row: &NoticeMessage) -> String {
    text_or(
        row.from.name.as_deref().unwrap_or_default(),
        &line(&row.from.email),
    )
}

type Arrivals = BTreeMap<MessageId, Option<Timestamp>>;

/// `rows` are the ones the account's scope covers; `people` is true for "Mail from people".
fn mail_notice(
    rows: &mut [NoticeMessage],
    arrivals: &Arrivals,
    account: Option<&str>,
    people: bool,
    now: Timestamp,
) -> Option<Notice> {
    let received =
        |row: &NoticeMessage| arrivals.get(&row.id).copied().flatten().unwrap_or(row.date);
    // People first (N2), each part newest first: the first row is the one N1 and N2 name.
    rows.sort_unstable_by_key(|r| (r.automated, std::cmp::Reverse((received(r), r.id))));
    let first = rows.first()?;
    let count = rows.len();
    // A catch-up only when every message came in over an hour ago: the alert keeps the mail it
    // named until it is read, so a new message joins old ones and still names its sender.
    let overdue = rows.iter().all(|r| received(r) < now.saturating_sub(3600));
    let (mut title, body, thread) = if overdue {
        let title = match (count, people) {
            (1, true) => "1 new message from a person".into(),
            (_, true) => format!("{count} new messages from people"),
            (1, false) => "1 new message".into(),
            (_, false) => format!("{count} new messages"),
        };
        (title, "While you were offline.".into(), None)
    } else {
        // Geary's look (owner, 2026-11-21): the newest names the notification and a click
        // opens it; the others are a count.
        let mut body = text_or(&first.subject, "No subject");
        match count - 1 {
            0 => {}
            1 => body.push_str("\n(1 other new message)"),
            others => body.push_str(&format!("\n({others} other new messages)")),
        }
        (sender(first), body, Some(first.thread.0))
    };
    if let Some(name) = account {
        title.push_str(" · ");
        title.push_str(&line(name));
    }
    Some(Notice {
        title,
        body,
        thread,
        event: None,
    })
}

/// The code on show in a notification, and the mail it came in.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SentCode {
    message: MessageId,
    code: String,
    /// When the code is too old to type.
    until_ms: i64,
}

/// The newest code of each sender in `rows` that can still be typed, and every Message of `rows`
/// that has a code. `threads` are the Threads of `rows`: a Thread's code is its newest Message's.
fn code_notices(
    rows: &[NoticeMessage],
    threads: &[ThreadRow],
    account: Option<&str>,
    now_ms: i64,
) -> (Vec<(u64, Notice, SentCode)>, HashSet<MessageId>) {
    let codes: HashMap<ThreadId, (&str, Timestamp)> = threads
        .iter()
        .filter_map(|t| Some((t.id, (t.code.as_deref()?, t.date))))
        .collect();
    let mut found: Vec<(&NoticeMessage, &str)> = rows
        .iter()
        .filter_map(|r| {
            let &(code, date) = codes.get(&r.thread)?;
            (date == r.date).then_some((r, code))
        })
        .collect();
    let held = found.iter().map(|(r, _)| r.id).collect();
    found.sort_unstable_by_key(|(r, _)| std::cmp::Reverse((r.date, r.id)));
    let mut senders = HashSet::new();
    let notices = found
        .into_iter()
        .filter_map(|(row, code)| {
            let from = hash(&row.from.email.to_lowercase());
            let until_ms = row
                .date
                .saturating_mul(1000)
                .saturating_add(CODE_LIFETIME_MS);
            if !senders.insert(from) || until_ms <= now_ms {
                return None;
            }
            let mut title = format!("{code} · {}", sender(row));
            if let Some(name) = account {
                title.push_str(" · ");
                title.push_str(&line(name));
            }
            // The title has the code already.
            let body = if row.subject.contains(code) {
                "Your sign-in code".into()
            } else {
                text_or(&row.subject, "Your sign-in code")
            };
            let notice = Notice {
                title,
                body,
                thread: Some(row.thread.0),
                event: None,
            };
            let sent = SentCode {
                message: row.id,
                code: code.into(),
                until_ms,
            };
            Some((from, notice, sent))
        })
        .collect();
    (notices, held)
}

/// Above the [`Notifier`]: which mail gets a notification, one per account, kept current.
/// The same on every OS; only the notifier is per OS (docs/adr/0010).
/// Notices that come together (a sync of several accounts, a mail and its code) sound once.
const SOUND_GAP: Duration = Duration::from_secs(3);

struct Delivery<N> {
    desktop: Option<N>,
    shown: HashMap<Key, (NoticeId, Notice)>,
    arrivals: HashMap<AccountId, Arrivals>,
    /// New mail that shows its code, or whose code can still come: an IMAP body comes after its
    /// mail. Each until this time (ms), whatever "Mail from people" says of it.
    code_mail: HashMap<AccountId, BTreeMap<MessageId, i64>>,
    /// What each [`Key::Code`] in `shown` shows.
    codes: HashMap<Key, SentCode>,
    sign_in: std::collections::HashSet<AccountId>,
    /// Answers sent from a notification, by request: the event, its title and day, for C9.
    answers: HashMap<String, (i64, String, String)>,
    /// A calendar sync came in since the start: changes before it were made while away (CR3).
    synced: bool,
    /// The booking each booking notification opens.
    booking_ids: HashMap<u64, String>,
    /// The label of the app update's button, if it has one.
    update_button: Option<String>,
    /// Settings › General › Sounds.
    sounds: bool,
    last_sound: Option<Instant>,
}

impl<N: Notifier> Delivery<N> {
    fn new(desktop: Option<N>) -> Self {
        Self {
            desktop,
            shown: HashMap::new(),
            arrivals: HashMap::new(),
            code_mail: HashMap::new(),
            codes: HashMap::new(),
            sign_in: Default::default(),
            answers: HashMap::new(),
            synced: false,
            booking_ids: HashMap::new(),
            update_button: None,
            sounds: false,
            last_sound: None,
        }
    }

    /// A booking change: one notification per booking, updated in place. Not while the window
    /// is active (the screens show it) and not when Settings › Booking turned them off.
    async fn booking(&mut self, notice: crate::service::booking::Notice, prefs: &Preferences) {
        if prefs.foreground {
            debug(|| "booking change: not sent: the window is active".into());
            return;
        }
        if !crate::service::booking::bookings()
            .notify
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            debug(|| "booking change: not sent: booking notifications are off".into());
            return;
        }
        let Some((title, body)) =
            super::booking_notice::text(&notice, &TimeZone::system(), prefs.twelve_hour)
        else {
            return;
        };
        let id = notice.booking.map(|b| b.id).unwrap_or_default();
        let key = if id.is_empty() { 0 } else { booking_key(&id) };
        self.booking_ids.insert(key, id);
        self.show(
            Key::Booking(key),
            Notice {
                title,
                body,
                thread: None,
                event: None,
            },
        )
        .await;
    }

    /// `sound`, unless Sounds is off or another one just played.
    fn audible(&self, sound: Option<Sound>) -> Option<Sound> {
        sound.filter(|_| self.sounds && self.last_sound.is_none_or(|at| at.elapsed() >= SOUND_GAP))
    }

    /// A sound for what the active window shows itself, so it gets no notification.
    async fn play(&mut self, sound: Sound) {
        let Some(sound) = self.audible(Some(sound)) else {
            return;
        };
        self.last_sound = Some(Instant::now());
        match &mut self.desktop {
            Some(bus) => bus.play(sound).await,
            None => hyperbox_desktop::sound::play(sound),
        }
    }

    /// New mail while the window is active: the list shows it, so it only sounds, for the same
    /// mail that would notify.
    async fn sound_arrivals(
        &mut self,
        account: AccountId,
        prefs: &Preferences,
        messages: &[(MessageId, Option<Timestamp>)],
    ) {
        let away = Preferences {
            foreground: false,
            ..prefs.clone()
        };
        if self.audible(Some(Sound::NewMail)).is_none() || mail_blocked(&away, account).is_some() {
            return;
        }
        let ids: Vec<_> = messages.iter().map(|(id, _)| *id).collect();
        let rows = match service()
            .read(move |s| s.notification_mail(account, &ids))
            .await
        {
            Ok(rows) => covered(rows, prefs.scope(account)),
            Err(e) => {
                log::warn!("notification mail could not be read: {e}");
                return;
            }
        };
        if rows.is_empty() {
            debug(|| format!("account {}: no sound: none of it notifies", account.0));
            return;
        }
        debug(|| format!("account {}: the sound only", account.0));
        self.play(Sound::NewMail).await;
    }

    async fn show(&mut self, key: Key, notice: Notice) -> bool {
        self.show_with(key, notice, key.sound()).await
    }

    async fn show_with(&mut self, key: Key, notice: Notice, sound: Option<Sound>) -> bool {
        let sound = self.audible(sound);
        let Some(bus) = &mut self.desktop else {
            debug(|| format!("{key:?}: not sent: no notification service"));
            return false;
        };
        let previous = self.shown.get(&key);
        if previous.is_some_and(|(_, n)| *n == notice) {
            debug(|| format!("{key:?}: unchanged"));
            return true;
        }
        let category = match key {
            Key::Mail(_) | Key::Code(..) => Category::MailArrived,
            _ if key.calendar() => Category::Calendar,
            _ => Category::Mail,
        };
        let update_button;
        let buttons: &[(&str, &str)] = match &notice.event {
            Some(EventTarget {
                kind: Notifies::Invitation { .. },
                ..
            }) => &ANSWERS,
            Some(EventTarget { join: Some(_), .. }) => &[(JOIN, "Join")],
            None if key == Key::AppUpdate => match &self.update_button {
                Some(label) => {
                    update_button = [(UPDATE, label.as_str())];
                    &update_button
                }
                None => &[],
            },
            None if matches!(key, Key::Code(..)) => &[(COPY, "Copy code")],
            _ => &[],
        };
        let text = desktop::Notice {
            summary: &notice.title,
            body: &notice.body,
            category,
            buttons,
            sound,
        };
        let replaces = previous.map(|(id, _)| id.clone());
        match bus.show(replaces.as_ref(), &text).await {
            Ok(id) => {
                debug(|| match &replaces {
                    Some(old) if *old == id => format!("{key:?}: updated id {}", id.number()),
                    _ => format!("{key:?}: sent id {} ({})", id.number(), bus.kind()),
                });
                self.shown.insert(key, (id, notice));
                if sound.is_some() {
                    self.last_sound = Some(Instant::now());
                }
                true
            }
            Err(e) => {
                log::warn!("a desktop notification failed: {e}");
                false
            }
        }
    }

    async fn withdraw(&mut self, key: Key) {
        if let Key::Mail(account) = key {
            self.arrivals.remove(&account);
        }
        self.forget_code(key);
        if let Some((id, _)) = self.shown.remove(&key)
            && let Some(bus) = &mut self.desktop
        {
            debug(|| format!("{key:?}: closed id {}", id.number()));
            if let Err(e) = bus.close(&id).await {
                log::warn!("closing a desktop notification failed: {e}");
            }
        }
    }

    /// The code that `key` showed: its mail does not notify again.
    fn forget_code(&mut self, key: Key) -> Option<String> {
        let sent = self.codes.remove(&key)?;
        if let Key::Code(account, _) = key
            && let Some(mail) = self.code_mail.get_mut(&account)
        {
            mail.remove(&sent.message);
        }
        Some(sent.code)
    }

    /// Withdraws the account's codes that `keep` does not name.
    async fn withdraw_codes(&mut self, account: AccountId, keep: &HashSet<Key>) {
        let gone: Vec<Key> = self
            .shown
            .keys()
            .filter(|k| matches!(k, Key::Code(a, _) if *a == account) && !keep.contains(k))
            .copied()
            .collect();
        for key in gone {
            self.withdraw(key).await;
        }
    }

    /// Withdraws the codes that are too old to type.
    async fn expire_codes(&mut self, now_ms: i64) {
        let old: Vec<Key> = self
            .codes
            .iter()
            .filter(|(_, sent)| sent.until_ms <= now_ms)
            .map(|(k, _)| *k)
            .collect();
        for key in old {
            self.withdraw(key).await;
        }
    }

    /// Shows the codes of the account's new mail, before `refresh` names the rest of it.
    async fn refresh_codes(&mut self, account: AccountId, prefs: &Preferences) {
        let now = now_ms();
        let owner = service().account(account);
        if !prefs.codes || owner.is_none() || mail_blocked(prefs, account).is_some() {
            self.code_mail.remove(&account);
            self.withdraw_codes(account, &HashSet::new()).await;
            return;
        }
        let Some(mail) = self.code_mail.get_mut(&account) else {
            return;
        };
        mail.retain(|_, until| *until > now);
        if mail.is_empty() {
            self.code_mail.remove(&account);
            self.withdraw_codes(account, &HashSet::new()).await;
            return;
        }
        let ids: Vec<_> = mail.keys().copied().collect();
        let read = service()
            .read(move |s| {
                let rows = s.notification_mail(account, &ids)?;
                let mut threads: Vec<_> = rows.iter().map(|r| r.thread).collect();
                threads.sort_unstable();
                threads.dedup();
                let threads = s.thread_rows(&threads)?;
                Ok((rows, threads))
            })
            .await;
        let (rows, threads) = match read {
            Ok(read) => read,
            Err(e) => {
                log::warn!("sign-in codes could not be read: {e}");
                return;
            }
        };
        let name = owner
            .filter(|_| service().accounts().len() > 1)
            .map(|a| a.name);
        self.show_codes(account, &rows, &threads, name.as_deref(), now)
            .await;
    }

    /// `rows` are the account's `code_mail` that is still unread in the Inbox.
    async fn show_codes(
        &mut self,
        account: AccountId,
        rows: &[NoticeMessage],
        threads: &[ThreadRow],
        name: Option<&str>,
        now_ms: i64,
    ) {
        let (notices, held) = code_notices(rows, threads, name, now_ms);
        let keep = notices
            .iter()
            .map(|(from, ..)| Key::Code(account, *from))
            .collect();
        self.withdraw_codes(account, &keep).await;
        if let Some(mail) = self.code_mail.get_mut(&account) {
            let current: HashSet<_> = notices.iter().map(|(.., sent)| sent.message).collect();
            mail.retain(|id, _| {
                rows.iter().any(|r| r.id == *id) && (current.contains(id) || !held.contains(id))
            });
        }
        // The account's own notice does not name this mail again.
        if let Some(arrivals) = self.arrivals.get_mut(&account) {
            arrivals.retain(|id, _| !held.contains(id));
        }
        for (from, notice, sent) in notices {
            let key = Key::Code(account, from);
            let mut sound = key.sound();
            // A notice that named only this mail, before its body came, becomes the code's: it
            // sounded already.
            if !self.shown.contains_key(&key)
                && self.arrivals.get(&account).is_some_and(|a| a.is_empty())
                && let Some(mail) = self.shown.remove(&Key::Mail(account))
            {
                self.shown.insert(key, mail);
                sound = None;
            }
            // The same code with new words (its account got a name) is not new mail.
            let message = sent.message;
            if self
                .codes
                .insert(key, sent)
                .is_some_and(|old| old.message == message)
            {
                sound = None;
            }
            if !self.show_with(key, notice, sound).await {
                self.withdraw(key).await;
            }
        }
    }

    async fn preferences_changed(&mut self, prefs: Preferences) {
        debug(|| {
            format!(
                "notify me about: {:?}, window active: {}, own choices: {:?}",
                prefs.scope, prefs.foreground, prefs.accounts
            )
        });
        self.sounds = prefs.sounds;
        if prefs.foreground {
            self.code_mail.clear();
        }
        let keys = self.shown.keys().copied().collect::<Vec<_>>();
        for key in keys {
            // Reminders show also while the window is active (CR4).
            // The app's own notices stay: the window shows no other sign of them.
            if prefs.foreground
                && !matches!(key, Key::Background | Key::AppUpdate)
                && !key.calendar()
            {
                self.withdraw(key).await;
            } else if let Key::Mail(account) | Key::Code(account, _) = key {
                // A narrower scope drops the mail it no longer covers; Nothing withdraws.
                self.refresh(account, &prefs, false).await;
            }
        }
    }

    /// `arrived`: new mail came in. Else mail was read, moved or got its body, which is silent.
    async fn refresh(&mut self, account: AccountId, prefs: &Preferences, arrived: bool) {
        self.refresh_codes(account, prefs).await;
        let Some(arrivals) = self.arrivals.get(&account) else {
            return;
        };
        let ids: Vec<_> = arrivals.keys().copied().collect();
        let count = ids.len();
        let rows = match service()
            .read(move |s| s.notification_mail(account, &ids))
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                log::warn!("notification mail could not be read: {e}");
                return;
            }
        };
        let owner = service().account(account);
        let blocked = mail_blocked(prefs, account);
        let scope = prefs.scope(account);
        let people = scope == Scope::People;
        let unread = !rows.is_empty();
        let mut rows = covered(rows, scope);
        if rows.is_empty() || owner.is_none() || blocked.is_some() {
            debug(|| {
                let why = blocked.unwrap_or(if owner.is_none() {
                    "account removed"
                } else if unread {
                    "automated, and Notify me about is Mail from people"
                } else {
                    "read, archived, from you, or not in the Inbox"
                });
                format!(
                    "account {}: none of {count} new messages notifies ({why})",
                    account.0
                )
            });
            self.withdraw(Key::Mail(account)).await;
            return;
        }
        let name = owner
            .as_ref()
            .filter(|_| service().accounts().len() > 1)
            .map(|a| a.name.as_str());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let notice = mail_notice(&mut rows, arrivals, name, people, now).expect("nonempty above");
        let remaining = rows.iter().map(|r| (r.id, arrivals[&r.id])).collect();
        let key = Key::Mail(account);
        let sound = key.sound().filter(|_| arrived);
        if self.show_with(key, notice, sound).await {
            self.arrivals.insert(account, remaining);
        } else {
            self.withdraw(Key::Mail(account)).await;
        }
    }

    async fn engine(&mut self, event: Event, prefs: &watch::Receiver<Preferences>) {
        match event {
            Event::NewMail { account, messages } => {
                let prefs = prefs.borrow().clone();
                let blocked = mail_blocked(&prefs, account);
                debug(|| {
                    format!(
                        "account {}: {} new messages{}",
                        account.0,
                        messages.len(),
                        blocked.map_or(String::new(), |why| format!(", not sent: {why}"))
                    )
                });
                if blocked.is_none() {
                    if prefs.codes {
                        let until = now_ms().saturating_add(CODE_LIFETIME_MS);
                        self.code_mail
                            .entry(account)
                            .or_default()
                            .extend(messages.iter().map(|(id, _)| (*id, until)));
                    }
                    self.arrivals.entry(account).or_default().extend(messages);
                    self.refresh(account, &prefs, true).await;
                } else if prefs.foreground {
                    self.sound_arrivals(account, &prefs, &messages).await;
                }
            }
            Event::ThreadsChanged { account } => {
                let prefs = prefs.borrow().clone();
                self.refresh(account, &prefs, false).await;
            }
            Event::NoReply {
                account,
                thread,
                subject,
            } => {
                if let Some(why) = prefs.borrow().blocked(account) {
                    debug(|| format!("account {}: no reply: not sent: {why}", account.0));
                    return;
                }
                self.show(
                    Key::NoReply(account, thread.0),
                    Notice {
                        title: format!("No reply to “{}”", text_or(&subject, "No subject")),
                        body: "The thread is at the top of the Inbox again.".into(),
                        thread: Some(thread.0),
                        event: None,
                    },
                )
                .await;
            }
            Event::Account {
                account,
                state: AccountState::SignInNeeded,
            } => {
                if !self.sign_in.insert(account) || prefs.borrow().foreground {
                    debug(|| format!("account {}: sign-in needed: not sent", account.0));
                    return;
                }
                let Some(a) = service().account(account) else {
                    return;
                };
                let (title, body) = if crate::service::signs_in_with_google(&a) {
                    (
                        "Gmail asks to sign in again".into(),
                        "Google asks every 7 days while Hyperbox is in testing.",
                    )
                } else {
                    (
                        format!("{} stopped syncing", line(&a.name)),
                        "Sign in again to get new mail.",
                    )
                };
                self.show(
                    Key::SignIn(account),
                    Notice {
                        title,
                        body: body.into(),
                        thread: None,
                        event: None,
                    },
                )
                .await;
            }
            Event::Account {
                account,
                state: AccountState::Idle,
            } if self.sign_in.remove(&account) => {
                self.withdraw(Key::SignIn(account)).await;
            }
            Event::Outbox {
                account,
                id,
                state: OutboxState::Failed(reason),
            } => {
                let Ok(items) = service().engine.outbox().await else {
                    return;
                };
                let Some(item) = items
                    .iter()
                    .find(|r| r.id == id && matches!(r.state, OutboxState::Failed(_)))
                else {
                    return;
                };
                if prefs.borrow().foreground {
                    self.play(Sound::Failed).await;
                    return;
                }
                let subject = text_or(&item.subject, "No subject");
                let title = if reason == hyperbox_core::contract::Error::SendUnconfirmed.to_string()
                {
                    format!("“{subject}” needs attention")
                } else {
                    format!("“{subject}” was not sent")
                };
                self.show(
                    Key::Failed(account, id),
                    Notice {
                        title,
                        body: line(&reason),
                        thread: None,
                        event: None,
                    },
                )
                .await;
            }
            Event::Outbox { account, id, .. } => self.withdraw(Key::Failed(account, id)).await,
            Event::CalendarAction { account, outcome } => match outcome {
                CalendarOutcome::Failed { requests, message }
                | CalendarOutcome::Conflict { requests, message } => {
                    for request in requests {
                        let Some((id, title, date)) = self.answers.remove(&request) else {
                            continue;
                        };
                        // C9: the server would not take the answer; the card shows why.
                        let notice = Notice {
                            title: format!("Your answer to “{title}” was not sent"),
                            body: line(&message),
                            thread: None,
                            event: Some(EventTarget {
                                account,
                                date,
                                join: None,
                                kind: Notifies::Change,
                            }),
                        };
                        self.show_with(Key::Event(id), notice, Some(Sound::Failed))
                            .await;
                    }
                }
                CalendarOutcome::Sent { request, .. } => {
                    self.answers.remove(&request);
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// Shows the calendar reminders that are due, withdraws the ones of events that ended or
    /// went away, and returns when the next reminder is due.
    async fn remind(&mut self, prefs: &Preferences) -> Option<i64> {
        const DAY: i64 = 86_400_000;
        let now = now_ms();
        let tz = TimeZone::system();
        let read = {
            let tz = tz.clone();
            service()
                .calendar_read(move |store| {
                    let day = |ms: i64| {
                        jiff::Timestamp::from_millisecond(ms)
                            .map(|t| t.to_zoned(tz.clone()).date().to_string())
                            .unwrap_or_default()
                    };
                    let (from, to) = (now - 2 * DAY, now + 2 * DAY);
                    let rows = store.calendar_events(from, to, &day(from), &day(to))?;
                    let events: Vec<_> = rows
                        .iter()
                        .filter_map(|(id, e)| Upcoming::of(*id, e, &tz))
                        .collect();
                    let fired = store.fired_reminders(&reminders::marks(&events, &tz))?;
                    let accounts: HashMap<i64, AccountId> = store
                        .calendars()?
                        .into_iter()
                        .map(|c| (c.id, c.account))
                        .collect();
                    Ok((events, fired, accounts))
                })
                .await
        };
        let (events, fired, accounts) = match read {
            Ok(read) => read,
            Err(e) => {
                log::warn!("calendar reminders could not be read: {e}");
                return None;
            }
        };
        let current: HashSet<i64> = events
            .iter()
            .filter(|e| e.end_ms > now)
            .map(|e| e.id)
            .collect();
        let gone: Vec<Key> = self
            .shown
            .iter()
            .filter(|(k, (_, n))| {
                matches!(k, Key::Event(id) if !current.contains(id))
                    && n.event
                        .as_ref()
                        .is_some_and(|e| e.kind == Notifies::Reminder)
            })
            .map(|(k, _)| *k)
            .collect();
        for key in gone {
            self.withdraw(key).await;
        }
        let (due, next) = reminders::due(&events, &fired, now, &tz);
        let several = service().accounts().len() > 1;
        let mut spent = Vec::new();
        let (missed, on_time): (Vec<_>, Vec<_>) = due
            .into_iter()
            .filter(|d| accounts.contains_key(&d.event.calendar))
            .partition(|d| d.late);
        let (summary, single): (Vec<_>, Vec<_>) = if missed.len() >= 2 {
            (missed, on_time)
        } else {
            (Vec::new(), missed.into_iter().chain(on_time).collect())
        };
        if !summary.is_empty() {
            let (title, body) = reminders::missed_summary(&summary, &tz, prefs.twelve_hour);
            let notice = Notice {
                title,
                body,
                thread: None,
                event: None,
            };
            if self.show(Key::Missed, notice).await {
                spent.extend(summary.iter().flat_map(|d| d.marks.clone()));
            }
        }
        for due in single {
            let event = &due.event;
            let account = accounts[&event.calendar];
            let name = several
                .then(|| service().account(account))
                .flatten()
                .map(|a| line(&a.name));
            let notice = Notice {
                title: line(reminders::title_or(&event.title)),
                body: reminders::words(event, name.as_deref(), now),
                thread: None,
                event: Some(EventTarget {
                    account,
                    date: event.date.clone(),
                    join: event.join.clone(),
                    kind: Notifies::Reminder,
                }),
            };
            if self.show(Key::Event(event.id), notice).await {
                spent.extend(due.marks);
            }
        }
        if !spent.is_empty() {
            debug(|| format!("calendar: {} reminder marks fired", spent.len()));
            // The earlier marks of events that still run stay too.
            spent.extend(fired);
            if let Err(e) = service()
                .calendar_write(move |store| store.mark_reminders_fired(&spent, now))
                .await
            {
                log::warn!("calendar reminders could not be saved: {e}");
            }
        }
        next
    }

    /// Compares the calendar with the copy the last pass saw and tells about invitations,
    /// changes and cancellations by someone else (C4–C8). `synced`: a calendar sync just came in.
    async fn watch_calendar(&mut self, prefs: &Preferences, synced: bool) {
        const DAY: i64 = 86_400_000;
        let now = now_ms();
        let tz = TimeZone::system();
        let read = {
            let tz = tz.clone();
            service()
                .calendar_read(move |store| {
                    let day = |ms: i64| {
                        jiff::Timestamp::from_millisecond(ms)
                            .map(|t| t.to_zoned(tz.clone()).date().to_string())
                            .unwrap_or_default()
                    };
                    let (from, to) = (now - DAY, now + watch_cal::HORIZON_MS);
                    let rows = store.calendar_events(from, to, &day(from), &day(to))?;
                    let calendars = store.calendars()?;
                    Ok((rows, store.seen_calendar()?, calendars))
                })
                .await
        };
        let (rows, (seen, horizons), calendars) = match read {
            Ok(read) => read,
            Err(e) => {
                log::warn!("calendar changes could not be read: {e}");
                return;
            }
        };
        let before: HashMap<i64, Seen> = seen
            .into_iter()
            .filter_map(|(id, state)| Some((id, serde_json::from_str(&state).ok()?)))
            .collect();
        let horizons: HashMap<i64, i64> = horizons.into_iter().collect();
        let mut current = HashMap::new();
        let mut waiting = HashSet::new();
        for (id, event) in &rows {
            match Seen::of(event, &tz) {
                Some(seen) => {
                    current.insert(*id, seen);
                }
                // A change made here waits to be sent: keep the copy seen before it.
                None => {
                    waiting.insert(*id);
                }
            }
        }
        let own = crate::calendar_week::mutations::own_changes();
        let mut found = watch_cal::compare(&before, &horizons, &current, &own, now);
        found.retain(|f| !waiting.contains(&f.id));
        let accounts: HashMap<i64, AccountId> =
            calendars.iter().map(|c| (c.id, c.account)).collect();
        // CR9: an invitation closes once it is answered or the event went away.
        let answered: Vec<Key> = self
            .shown
            .iter()
            .filter(|(k, (_, n))| {
                let Key::Event(id) = k else { return false };
                matches!(
                    n.event,
                    Some(EventTarget {
                        kind: Notifies::Invitation { .. },
                        ..
                    })
                ) && current
                    .get(id)
                    .is_none_or(|e| e.cancelled || !e.unanswered())
            })
            .map(|(k, _)| *k)
            .collect();
        for key in answered {
            self.withdraw(key).await;
        }
        let quiet = prefs.foreground && prefs.calendar_shown;
        debug(|| {
            format!(
                "calendar: {} changes by someone else{}",
                found.len(),
                if quiet {
                    ", not sent: the calendar is shown"
                } else {
                    ""
                }
            )
        });
        if !quiet {
            self.tell_changes(&found, &current, &accounts, prefs, &tz)
                .await;
        }
        self.synced |= synced;
        // Save what this pass saw: a change waiting to be sent keeps its copy from before.
        let mut saved: Vec<(i64, String)> = current
            .iter()
            .filter_map(|(id, e)| Some((*id, serde_json::to_string(e).ok()?)))
            .collect();
        saved.extend(
            waiting
                .iter()
                .filter_map(|id| Some((*id, serde_json::to_string(before.get(id)?).ok()?))),
        );
        let horizon = now + watch_cal::HORIZON_MS;
        let horizons: Vec<_> = calendars.iter().map(|c| (c.id, horizon)).collect();
        if let Err(e) = service()
            .calendar_write(move |store| store.save_seen_calendar(&saved, &horizons))
            .await
        {
            log::warn!("calendar changes could not be saved: {e}");
        }
    }

    async fn tell_changes(
        &mut self,
        found: &[watch_cal::Found],
        current: &HashMap<i64, Seen>,
        accounts: &HashMap<i64, AccountId>,
        prefs: &Preferences,
        tz: &TimeZone,
    ) {
        let clock = Clock {
            tz: tz.clone(),
            twelve_hour: prefs.twelve_hour,
        };
        let several = service().accounts().len() > 1;
        let name = |account: AccountId| {
            several
                .then(|| service().account(account))
                .flatten()
                .map(|a| line(&a.name))
        };
        let mut by_account: BTreeMap<i64, Vec<&watch_cal::Found>> = BTreeMap::new();
        for f in found {
            if let Some(account) = accounts.get(&f.event.calendar) {
                by_account.entry(account.0).or_default().push(f);
            }
        }
        let away = !self.synced;
        for (account, found) in by_account {
            let account = AccountId(account);
            // CN6 and CR3: many at once, or found after time away, give one summary.
            if found.len() >= 4 || (away && found.len() >= 2) {
                let (mut title, body) = watch_cal::summary(&found, away);
                if let Some(name) = name(account) {
                    title.push_str(&format!(" · {name}"));
                }
                let notice = Notice {
                    title,
                    body,
                    thread: None,
                    event: Some(EventTarget {
                        account,
                        date: found[0].event.date.clone(),
                        join: None,
                        kind: Notifies::Day,
                    }),
                };
                self.show(Key::Updates(account), notice).await;
                continue;
            }
            for f in found {
                let e = &f.event;
                let title = line(watch_cal::title_or(&e.title));
                let soon = e.start_ms - now_ms() <= 10 * 60_000;
                let (title, mut body, kind, join) = match &f.kind {
                    Kind::Invited => {
                        let conflict = watch_cal::conflict(e, f.id, current);
                        let body = watch_cal::invited(e, conflict, &clock);
                        let kind = Notifies::Invitation {
                            etag: e.etag.clone(),
                            series: e.series,
                        };
                        (title, body, kind, None)
                    }
                    Kind::Changed(what) => {
                        let before = f.before.as_ref().expect("a change has a copy before");
                        let link = what.contains(&watch_cal::What::Link);
                        let join = e.join.clone().filter(|_| link || soon);
                        (
                            title,
                            watch_cal::changed(e, before, what, &clock),
                            Notifies::Change,
                            join,
                        )
                    }
                    Kind::Cancelled => {
                        let (title, body) = watch_cal::cancelled(e, &clock);
                        (line(&title), body, Notifies::Day, None)
                    }
                };
                if let Some(name) = name(account) {
                    body.push_str(&format!(" · {name}"));
                }
                let notice = Notice {
                    title,
                    body,
                    thread: None,
                    event: Some(EventTarget {
                        account,
                        date: e.date.clone(),
                        join,
                        kind,
                    }),
                };
                self.show(Key::Event(f.id), notice).await;
            }
        }
    }

    fn signal(&mut self, event: NoticeEvent, qt: &CxxQtThread<DesktopNotifications>) {
        debug(|| match &event {
            NoticeEvent::Activated { id, token, action } => format!(
                "clicked id {}{} ({} activation token)",
                id.number(),
                action
                    .as_ref()
                    .map_or(String::new(), |a| format!(", button {a}")),
                if token.is_some() { "with an" } else { "no" }
            ),
            NoticeEvent::Closed(id) => format!("closed by the desktop: id {}", id.number()),
            NoticeEvent::ServiceLost(_) => "the notification service stopped".into(),
        });
        let (id, activation) = match event {
            NoticeEvent::Closed(id) => (id, None),
            NoticeEvent::Activated { id, token, action } => {
                (id, Some((token.unwrap_or_default(), action)))
            }
            NoticeEvent::ServiceLost(owner) => {
                self.shown.retain(|_, (id, _)| id.service() != owner);
                self.arrivals
                    .retain(|account, _| self.shown.contains_key(&Key::Mail(*account)));
                let lost: Vec<Key> = (self.codes.keys().copied())
                    .filter(|k| !self.shown.contains_key(k))
                    .collect();
                for key in lost {
                    self.forget_code(key);
                }
                return;
            }
        };
        let Some(key) = self
            .shown
            .iter()
            .find_map(|(k, (shown, _))| (*shown == id).then_some(*k))
        else {
            debug(|| format!("id {}: no longer shown, ignored", id.number()));
            return;
        };
        let (_, notice) = self.shown.remove(&key).expect("matched above");
        if let Key::Mail(account) = key {
            self.arrivals.remove(&account);
        }
        let code = self.forget_code(key);
        if let Some((token, action)) = activation {
            // Copy code: the window stays where it is.
            if let (Some(code), Some(COPY)) = (&code, action.as_deref()) {
                copy_code(qt, code.clone());
                return;
            }
            // Yes, Maybe, No: the answer goes to the queue like the event card's;
            // the window stays where it is.
            if let (
                Key::Event(id),
                Some(answer),
                Some(EventTarget {
                    kind: Notifies::Invitation { etag, series },
                    date,
                    ..
                }),
            ) = (key, action.as_deref(), &notice.event)
                && ANSWERS.iter().any(|(a, _)| *a == answer)
            {
                let request = format!("notification-{id}-{}", now_ms());
                self.answers
                    .insert(request.clone(), (id, notice.title.clone(), date.clone()));
                let scope = if *series { "all" } else { "this" };
                let (etag, answer) = (etag.clone(), answer.to_owned());
                service().spawn(async move {
                    let key = format!("e:{id}");
                    if let Err(e) = crate::calendar_week::mutations::act(
                        key,
                        etag,
                        answer,
                        scope.into(),
                        request,
                    )
                    .await
                    {
                        log::warn!("the answer could not be saved: {e}");
                    }
                });
                return;
            }
            let event = notice.event.unwrap_or_else(|| EventTarget {
                account: AccountId(-1),
                date: String::new(),
                join: None,
                kind: Notifies::Day,
            });
            let (kind, account, target, detail) = match key {
                Key::Mail(a) => match notice.thread {
                    Some(t) => ("thread", a.0, t, String::new()),
                    None => ("inbox", a.0, -1, String::new()),
                },
                Key::Code(a, _) => ("thread", a.0, notice.thread.unwrap_or(-1), String::new()),
                Key::NoReply(a, thread) => ("thread", a.0, thread, String::new()),
                Key::SignIn(a) => ("signin", a.0, -1, String::new()),
                Key::Failed(a, id) => ("outbox", a.0, id.0, String::new()),
                Key::Background => ("open", -1, -1, String::new()),
                Key::Event(id) => match (action.as_deref(), event.join, event.kind) {
                    (Some(JOIN), Some(url), _) => ("join", event.account.0, id, url),
                    (_, _, Notifies::Day) => ("day", event.account.0, -1, event.date),
                    _ => ("event", event.account.0, id, event.date),
                },
                Key::Missed => ("today", -1, -1, String::new()),
                Key::Updates(a) => ("day", a.0, -1, event.date),
                Key::Booking(0) => ("bookingSettings", -1, -1, String::new()),
                Key::Booking(hash) => (
                    "booking",
                    -1,
                    -1,
                    self.booking_ids.remove(&hash).unwrap_or_default(),
                ),
                // The button takes the update's next step; a click on the text opens the window.
                Key::AppUpdate if action.as_deref() == Some(UPDATE) => {
                    ("updateAction", -1, -1, String::new())
                }
                Key::AppUpdate => ("update", -1, -1, String::new()),
            };
            let _ = qt.queue(move |bridge| {
                let token = QString::from(token.as_str());
                // Join opens the browser; Hyperbox stays where it is.
                if kind != "join" {
                    crate::instance::activate_window(&token);
                }
                bridge.activated(
                    QString::from(kind),
                    account as f64,
                    target as f64,
                    QString::from(detail.as_str()),
                    token,
                );
            });
        }
    }
}

pub(super) async fn run<N, F>(
    qt: CxxQtThread<DesktopNotifications>,
    mut prefs: watch::Receiver<Preferences>,
    mut requests: mpsc::Receiver<Request>,
    mut engine: broadcast::Receiver<Event>,
    mut bookings: broadcast::Receiver<crate::service::booking::Notice>,
    mut connect: impl FnMut() -> F + Send,
) where
    N: Notifier,
    F: Future<Output = desktop::Result<N>> + Send,
{
    let mut state = Delivery::<N>::new(None);
    let mut reconnect = tokio::time::interval(Duration::from_secs(30));
    // The next reminder pass: at the next reminder, and at least each minute, so a wake from
    // sleep or a changed clock is seen soon (CR6, CR7).
    let reminder = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(reminder);
    // The next calendar change pass: at the start, and 2 s after a calendar sync (a sync sends
    // one event per account).
    let changes = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(changes);
    let mut compare = Some(false);
    // Report a missing service once, not every 30 s.
    let mut reported = false;
    loop {
        tokio::select! {
            biased;
            changed = prefs.changed() => {
                if changed.is_err() { break }
                let current = prefs.borrow_and_update().clone();
                state.preferences_changed(current).await;
            }
            _ = reconnect.tick(), if state.desktop.is_none() => {
                match connect().await {
                    Ok(mut bus) => {
                        let caps = bus.capabilities().await;
                        debug(|| format!("connected ({}): {caps:?}", bus.kind()));
                        state.desktop = Some(bus);
                        reported = false;
                    }
                    Err(e) => {
                        if !reported {
                            log::warn!("no desktop notification service: {e}");
                            reported = true;
                        }
                    }
                }
            }
            signal = async { state.desktop.as_mut().expect("guarded").next_event().await }, if state.desktop.is_some() => {
                match signal {
                    Some(event) => state.signal(event, &qt),
                    None => {
                        debug(|| "the notification connection ended".into());
                        state.desktop = None; state.shown.clear(); state.arrivals.clear();
                        state.codes.clear(); state.code_mail.clear();
                    }
                }
            }
            request = requests.recv() => match request {
                None => break,
                Some(Request::StillRunning) => {
                    state.show(Key::Background, Notice { title: "Hyperbox is still running".into(),
                        body: "It keeps getting mail and sending from the Outbox. Quit from the menu to stop it.".into(), thread: None, event: None }).await;
                }
                Some(Request::AppUpdate { title, body, button }) => {
                    state.update_button = button;
                    state.show(Key::AppUpdate, Notice { title, body, thread: None, event: None }).await;
                }
            },
            _ = &mut reminder, if state.desktop.is_some() => {
                let current = prefs.borrow().clone();
                state.expire_codes(now_ms()).await;
                let next = state.remind(&current).await;
                let wait = next.map_or(60_000, |at| (at - now_ms()).clamp(0, 60_000));
                reminder.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(wait as u64));
            }
            _ = &mut changes, if state.desktop.is_some() && compare.is_some() => {
                let current = prefs.borrow().clone();
                let synced = compare.take().unwrap_or_default();
                state.watch_calendar(&current, synced).await;
            }
            notice = bookings.recv(), if state.desktop.is_some() => match notice {
                Ok(notice) => {
                    let current = prefs.borrow().clone();
                    state.booking(notice, &current).await;
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            },
            event = engine.recv() => match event {
                Ok(e) => {
                    if matches!(e, Event::CalendarChanged { .. }) {
                        reminder.as_mut().reset(tokio::time::Instant::now());
                        compare = Some(true);
                        changes.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(2));
                    }
                    state.engine(e, &prefs).await
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Reconcile visible notifications with SQLite. Historical arrivals are never replayed.
                    let current = prefs.borrow().clone();
                    for account in state.arrivals.keys().chain(state.code_mail.keys()).copied().collect::<HashSet<_>>() {
                        state.refresh(account, &current, false).await;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }
    if let Some(bus) = &mut state.desktop {
        bus.close_all().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperbox_core::contract::model::{Address, ThreadId};

    fn example(id: i64) -> NoticeMessage {
        NoticeMessage {
            id: MessageId(id),
            thread: ThreadId(id + 10),
            date: id,
            from: Address {
                name: None,
                email: format!("person{id}@example.com"),
            },
            subject: String::new(),
            automated: false,
        }
    }

    #[test]
    fn single_group_and_catchup_target_the_thread_or_its_account_inbox() {
        let mut rows = vec![example(1)];
        // An old Date header on a just-delivered message is still a fresh arrival.
        let arrivals = (1..=5).map(|id| (MessageId(id), Some(8000 + id))).collect();
        let single = mail_notice(&mut rows, &arrivals, None, true, 8100).unwrap();
        assert_eq!(single.thread, Some(11));
        assert_eq!(single.title, "person1@example.com");
        assert_eq!(single.body, "No subject");
        rows.push(example(2));
        rows[1].subject = "Gate change".into();
        let pair = mail_notice(&mut rows[..2], &arrivals, None, true, 8100).unwrap();
        assert_eq!(pair.body, "Gate change\n(1 other new message)");
        rows.extend((3..=5).map(example));
        let group = mail_notice(&mut rows, &arrivals, Some("Work"), true, 8100).unwrap();
        assert_eq!(group.title, "person5@example.com · Work");
        assert_eq!(group.body, "No subject\n(4 other new messages)");
        assert_eq!(group.thread, Some(15), "a click opens the newest");
        let old = mail_notice(&mut rows, &arrivals, None, true, 14000).unwrap();
        assert_eq!(old.title, "5 new messages from people");
        assert_eq!(old.body, "While you were offline.");
        // A new message beside ones the alert already named an hour ago.
        let mut arrivals = arrivals;
        arrivals.insert(MessageId(6), Some(13990));
        rows.push(example(6));
        let joined = mail_notice(&mut rows, &arrivals, None, true, 14000).unwrap();
        assert_eq!(joined.title, "person6@example.com");
        assert_eq!(joined.body, "No subject\n(5 other new messages)");
        assert_eq!(joined.thread, Some(16));
        assert!(mail_notice(&mut [], &arrivals, None, true, 0).is_none());
    }

    #[test]
    fn all_new_mail_names_the_newest_person_and_counts_every_message() {
        let arrivals = (1..=4).map(|id| (MessageId(id), Some(8000 + id))).collect();
        // 4 and 3 are the newest, but they are automated.
        let mut rows: Vec<_> = (1..=4)
            .map(|id| NoticeMessage {
                automated: id > 2,
                ..example(id)
            })
            .collect();
        let group = mail_notice(&mut rows, &arrivals, None, false, 8100).unwrap();
        assert_eq!(group.title, "person2@example.com");
        assert_eq!(group.body, "No subject\n(3 other new messages)");
        assert_eq!(group.thread, Some(12));
        let machines = mail_notice(&mut rows[2..], &arrivals, None, false, 8100).unwrap();
        assert_eq!(machines.title, "person4@example.com");
        let old = mail_notice(&mut rows, &arrivals, None, false, 14000).unwrap();
        assert_eq!(old.title, "4 new messages");
        let one = mail_notice(&mut rows[..1], &arrivals, None, false, 14000).unwrap();
        assert_eq!(one.title, "1 new message");
    }

    fn code_mail(id: i64, secs: i64, email: &str, subject: &str) -> NoticeMessage {
        NoticeMessage {
            date: secs,
            from: Address {
                name: Some("Codeyard".into()),
                email: email.into(),
            },
            subject: subject.into(),
            automated: true,
            ..example(id)
        }
    }

    /// The Thread of `mail` with this code.
    fn code_thread(mail: &NoticeMessage, code: Option<&str>) -> ThreadRow {
        ThreadRow {
            id: mail.thread,
            account: AccountId(1),
            subject: mail.subject.clone(),
            senders: vec![mail.from.clone()],
            snippet: String::new(),
            date: mail.date,
            count: 1,
            unread: true,
            starred: false,
            automated: true,
            has_attachments: false,
            code: code.map(Into::into),
        }
    }

    #[test]
    fn a_code_is_the_title_of_its_notification() {
        let one = code_mail(1, 9_000, "a@example.com", "Your sign-in\ncode");
        let two = code_mail(2, 9_100, "b@example.com", "482913 is your code");
        let old = code_mail(3, 5_000, "c@example.com", "Too old");
        let plain = code_mail(4, 9_200, "d@example.com", "News");
        let threads = [
            code_thread(&one, Some("113377")),
            code_thread(&two, Some("482913")),
            code_thread(&old, Some("555555")),
            code_thread(&plain, None),
        ];
        let rows = [one, two, old, plain];
        let now = 5_000_000 + CODE_LIFETIME_MS;
        let (notices, held) = code_notices(&rows, &threads, None, now);
        let texts: Vec<_> = notices
            .iter()
            .map(|(_, n, _)| (n.title.as_str(), n.body.as_str(), n.thread))
            .collect();
        assert_eq!(
            texts,
            [
                ("482913 · Codeyard", "Your sign-in code", Some(12)),
                ("113377 · Codeyard", "Your sign-in code", Some(11)),
            ]
        );
        assert_eq!(held, [1, 2, 3].map(MessageId).into());
        let (named, _) = code_notices(&rows[..1], &threads, Some("Work"), now);
        assert_eq!(named[0].1.title, "113377 · Codeyard · Work");
        // A reply came after the code: the Thread's code is not of the older Message.
        let mut later = threads[0].clone();
        later.date += 60;
        assert!(code_notices(&rows[..1], &[later], None, now).0.is_empty());
    }

    #[tokio::test]
    async fn a_code_replaces_the_notice_of_its_mail_and_the_older_code_of_its_sender() {
        use hyperbox_desktop::notifications::fake;
        let (notifier, driver) = fake::fake();
        let mut delivery = Delivery::new(Some(notifier));
        let account = AccountId(1);
        let first = code_mail(1, 9_000, "a@example.com", "Sign in");
        let now = 9_010_000;
        let arrived = |delivery: &mut Delivery<_>, id| {
            let code_mail = delivery.code_mail.entry(account).or_default();
            code_mail.insert(MessageId(id), now + CODE_LIFETIME_MS);
            delivery
                .arrivals
                .entry(account)
                .or_default()
                .insert(MessageId(id), Some(9_000));
        };
        // The mail came before its body: it has the account's notice, then its code.
        arrived(&mut delivery, 1);
        assert!(delivery.show(Key::Mail(account), text("Codeyard")).await);
        let threads = [code_thread(&first, Some("113377"))];
        delivery
            .show_codes(account, std::slice::from_ref(&first), &threads, None, now)
            .await;
        assert!(delivery.arrivals[&account].is_empty());
        // A new code of the same sender takes the place of the old one.
        arrived(&mut delivery, 2);
        let second = code_mail(2, 9_005, "A@example.com", "Sign in");
        let threads = [
            code_thread(&first, Some("113377")),
            code_thread(&second, Some("482913")),
        ];
        delivery
            .show_codes(account, &[first, second], &threads, None, now)
            .await;
        {
            let log = driver.log();
            let shown: Vec<_> = (log.shown.iter())
                .map(|s| (s.number, s.summary.as_str(), s.buttons.clone()))
                .collect();
            assert_eq!(
                shown,
                [
                    (1, "Codeyard", vec![]),
                    (1, "113377 · Codeyard", vec![COPY.to_string()]),
                    (1, "482913 · Codeyard", vec![COPY.to_string()]),
                ]
            );
        }
        let ids: Vec<_> = delivery.code_mail[&account].keys().copied().collect();
        assert_eq!(ids, [MessageId(2)], "the old code does not come back");
        // Too old to type: it goes.
        delivery.expire_codes(now).await;
        assert!(driver.log().closed.is_empty());
        delivery.expire_codes(9_005_000 + CODE_LIFETIME_MS).await;
        assert_eq!(driver.log().closed, [1]);
        assert!(delivery.codes.is_empty() && delivery.code_mail[&account].is_empty());
    }

    #[tokio::test]
    async fn a_read_mail_takes_its_code_away() {
        use hyperbox_desktop::notifications::fake;
        let (notifier, driver) = fake::fake();
        let mut delivery = Delivery::new(Some(notifier));
        let account = AccountId(1);
        let mail = code_mail(1, 9_000, "a@example.com", "Sign in");
        let threads = [code_thread(&mail, Some("113377"))];
        delivery
            .code_mail
            .insert(account, [(MessageId(1), i64::MAX)].into());
        delivery
            .show_codes(account, &[mail], &threads, None, 9_010_000)
            .await;
        delivery
            .show_codes(account, &[], &[], None, 9_020_000)
            .await;
        assert_eq!(driver.log().closed, [1]);
        assert!(delivery.code_mail[&account].is_empty());
    }

    fn text(title: &str) -> Notice {
        Notice {
            title: title.into(),
            body: "No subject".into(),
            thread: None,
            event: None,
        }
    }

    #[tokio::test]
    async fn one_notification_per_account_updated_in_place_through_any_notifier() {
        use hyperbox_desktop::notifications::fake;
        let (notifier, driver) = fake::fake();
        let mut delivery = Delivery::new(Some(notifier));
        let work = Key::Mail(AccountId(1));
        let home = Key::Mail(AccountId(2));
        assert!(delivery.show(work, text("person1@example.com")).await);
        assert!(delivery.show(home, text("person2@example.com")).await);
        assert!(delivery.show(work, text("2 new messages")).await);
        // The same text again is not a second call.
        assert!(delivery.show(work, text("2 new messages")).await);
        {
            let log = driver.log();
            let calls: Vec<_> = log
                .shown
                .iter()
                .map(|s| (s.number, s.replaced, s.category))
                .collect();
            assert_eq!(
                calls,
                [
                    (1, None, Category::MailArrived),
                    (2, None, Category::MailArrived),
                    (1, Some(1), Category::MailArrived),
                ]
            );
        }
        delivery.withdraw(work).await;
        assert_eq!(driver.log().closed, [1]);
        assert_eq!(driver.log().open.iter().copied().collect::<Vec<_>>(), [2]);

        // A failed call reports false, so the caller forgets the arrivals.
        driver.log().failing = true;
        assert!(!delivery.show(work, text("person1@example.com")).await);
        assert!(!delivery.shown.contains_key(&work));
        driver.log().failing = false;
        let mut none = Delivery::<fake::Fake>::new(None);
        assert!(
            !none
                .show(Key::Background, text("Hyperbox is still running"))
                .await
        );
    }

    #[tokio::test]
    async fn notices_that_come_together_sound_once_and_changes_are_silent() {
        use hyperbox_desktop::notifications::fake;
        let (notifier, driver) = fake::fake();
        let mut delivery = Delivery::new(Some(notifier));
        let sounds = || {
            driver
                .log()
                .shown
                .iter()
                .map(|s| s.sound)
                .collect::<Vec<_>>()
        };
        let (work, home) = (Key::Mail(AccountId(1)), Key::Mail(AccountId(2)));
        delivery.show(work, text("Sounds is off")).await;
        delivery.sounds = true;
        delivery.show(Key::Background, text("Still running")).await;
        delivery.show_with(work, text("One was read"), None).await;
        // A notification that the service refuses does not use up the sound.
        driver.log().failing = true;
        delivery.show(home, text("1 new message")).await;
        driver.log().failing = false;
        delivery.show(work, text("2 new messages")).await;
        delivery.show(home, text("1 new message")).await;
        assert_eq!(sounds(), [None, None, None, Some(Sound::NewMail), None]);
        delivery.last_sound = None;
        delivery.show(Key::Event(1), text("Stand-up")).await;
        delivery.last_sound = None;
        delivery
            .show(Key::Failed(AccountId(1), OutboxId(1)), text("Not sent"))
            .await;
        assert_eq!(sounds()[5..], [Some(Sound::Calendar), Some(Sound::Failed)]);
        // The active window shows a failed send itself: only its sound plays.
        delivery.play(Sound::Failed).await;
        assert!(driver.log().played.is_empty());
        delivery.last_sound = None;
        delivery.play(Sound::Failed).await;
        assert_eq!(driver.log().played, [Sound::Failed]);
    }

    #[test]
    fn new_mail_in_the_active_window_only_sounds_and_only_when_it_would_notify() {
        use hyperbox_desktop::notifications::fake;
        // The service starts outside a runtime.
        let _ = service();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            // The demo's unread mail from a person, once it is in the store.
            let deadline = Instant::now() + Duration::from_secs(20);
            let (account, mail) = 'mail: loop {
                for account in service().accounts().into_iter().map(|a| a.id) {
                    let ids: Vec<_> = (1..2_000).map(MessageId).collect();
                    let rows = service()
                        .read(move |s| s.notification_mail(account, &ids))
                        .await
                        .unwrap();
                    if let Some(row) = rows.iter().find(|r| !r.automated) {
                        break 'mail (account, row.id);
                    }
                }
                assert!(Instant::now() < deadline, "the demo has unread mail");
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            let played = async |scope, foreground| {
                let (notifier, driver) = fake::fake();
                let mut delivery = Delivery::new(Some(notifier));
                delivery.sounds = true;
                let (_keep, prefs) = watch::channel(Preferences {
                    scope,
                    accounts: BTreeMap::new(),
                    foreground,
                    calendar_shown: false,
                    twelve_hour: false,
                    codes: false,
                    sounds: true,
                });
                let messages = vec![(mail, None)];
                delivery
                    .engine(Event::NewMail { account, messages }, &prefs)
                    .await;
                let log = driver.log();
                (log.shown.len(), log.played.clone())
            };
            let sound = vec![Sound::NewMail];
            assert_eq!(played(Scope::People, true).await, (0, sound));
            assert_eq!(played(Scope::Nothing, true).await, (0, vec![]));
            // Not active: the notification brings its own sound.
            assert_eq!(played(Scope::People, false).await, (1, vec![]));
        });
    }

    #[test]
    fn mail_from_people_leaves_out_automated_mail_and_nothing_leaves_out_all() {
        let person = NoticeMessage {
            automated: false,
            ..code_mail(1, 9_000, "a@example.com", "Lunch")
        };
        let machine = NoticeMessage {
            automated: true,
            ..code_mail(2, 9_100, "b@example.com", "Receipt")
        };
        let ids = |scope| {
            let rows = covered(vec![person.clone(), machine.clone()], scope);
            rows.iter().map(|r| r.id.0).collect::<Vec<_>>()
        };
        assert_eq!(ids(Scope::All), [1, 2]);
        assert_eq!(ids(Scope::People), [1]);
        assert!(ids(Scope::Nothing).is_empty());
    }

    #[tokio::test]
    async fn a_code_sounds_once_and_not_after_the_notice_of_its_mail() {
        use hyperbox_desktop::notifications::fake;
        let (notifier, driver) = fake::fake();
        let mut delivery = Delivery::new(Some(notifier));
        delivery.sounds = true;
        let account = AccountId(1);
        let mail = code_mail(1, 9_000, "a@example.com", "Sign in");
        let threads = [code_thread(&mail, Some("113377"))];
        let now = 9_010_000;
        for name in [None, Some("Work")] {
            delivery.last_sound = None;
            delivery
                .show_codes(account, std::slice::from_ref(&mail), &threads, name, now)
                .await;
        }
        // The body of the next mail comes after its notice.
        let late = code_mail(2, 9_005, "b@example.com", "Sign in");
        let threads = [code_thread(&late, Some("482913"))];
        delivery.withdraw_codes(account, &HashSet::new()).await;
        delivery.arrivals.insert(account, Arrivals::default());
        delivery.last_sound = None;
        delivery.show(Key::Mail(account), text("Sign in")).await;
        delivery.last_sound = None;
        delivery
            .show_codes(account, &[late], &threads, None, now)
            .await;
        let sounds: Vec<_> = driver.log().shown.iter().map(|s| s.sound).collect();
        let new = Some(Sound::NewMail);
        assert_eq!(sounds, [new, None, new, None]);
    }

    #[tokio::test]
    async fn the_app_update_carries_its_next_step_and_stays_while_the_window_is_active() {
        use hyperbox_desktop::notifications::fake;
        let (notifier, driver) = fake::fake();
        let mut delivery = Delivery::new(Some(notifier));
        let notice = |title: &str| Notice {
            title: title.into(),
            body: String::new(),
            thread: None,
            event: None,
        };
        delivery.update_button = Some("Update now".into());
        assert!(
            delivery
                .show(Key::AppUpdate, notice("Hyperbox 9.9.9 is available"))
                .await
        );
        // A package install has no button: the package manager takes the step.
        delivery.update_button = None;
        assert!(
            delivery
                .show(Key::AppUpdate, notice("Hyperbox 9.9.9 is installed"))
                .await
        );
        {
            let log = driver.log();
            let shown: Vec<_> = log
                .shown
                .iter()
                .map(|s| (s.number, s.replaced, s.buttons.clone()))
                .collect();
            assert_eq!(
                shown,
                [(1, None, vec![UPDATE.to_string()]), (1, Some(1), vec![]),]
            );
        }
        delivery
            .preferences_changed(Preferences {
                scope: Scope::All,
                accounts: BTreeMap::new(),
                foreground: true,
                calendar_shown: false,
                twelve_hour: false,
                codes: true,
                sounds: true,
            })
            .await;
        assert!(driver.log().closed.is_empty());
    }

    #[tokio::test]
    async fn no_reply_notifies_with_the_subject_unless_notifications_are_off() {
        use hyperbox_desktop::notifications::fake;
        let (notifier, driver) = fake::fake();
        let mut delivery = Delivery::new(Some(notifier));
        let prefs = |scope, foreground| Preferences {
            scope,
            accounts: BTreeMap::new(),
            foreground,
            calendar_shown: false,
            twelve_hour: false,
            codes: true,
            sounds: true,
        };
        let event = |thread| Event::NoReply {
            account: AccountId(1),
            thread: ThreadId(thread),
            subject: "Gate".into(),
        };
        let (_off, off) = watch::channel(prefs(Scope::Nothing, false));
        delivery.engine(event(7), &off).await;
        let (_active, active) = watch::channel(prefs(Scope::All, true));
        delivery.engine(event(7), &active).await;
        assert!(driver.log().shown.is_empty());
        let (_on, on) = watch::channel(prefs(Scope::People, false));
        delivery.engine(event(7), &on).await;
        let log = driver.log();
        let shown: Vec<_> = log
            .shown
            .iter()
            .map(|s| (s.summary.as_str(), s.body.as_str()))
            .collect();
        assert_eq!(
            shown,
            [(
                "No reply to “Gate”",
                "The thread is at the top of the Inbox again."
            )]
        );
        assert_eq!(
            delivery.shown[&Key::NoReply(AccountId(1), 7)].1.thread,
            Some(7),
            "a click opens the thread"
        );
    }

    #[test]
    fn an_account_choice_overrides_the_choice_for_all_accounts() {
        let mut prefs = Preferences {
            scope: Scope::Nothing,
            accounts: [(AccountId(2), Scope::All), (AccountId(3), Scope::People)].into(),
            foreground: false,
            calendar_shown: false,
            twelve_hour: false,
            codes: true,
            sounds: true,
        };
        assert_eq!(prefs.scope(AccountId(1)), Scope::Nothing);
        assert_eq!(prefs.scope(AccountId(2)), Scope::All);
        assert_eq!(
            prefs.blocked(AccountId(1)),
            Some("Notify me about is Nothing")
        );
        assert_eq!(prefs.blocked(AccountId(2)), None);
        assert_eq!(prefs.blocked(AccountId(3)), None);
        prefs.foreground = true;
        assert_eq!(prefs.blocked(AccountId(2)), Some("the window is active"));
    }
}
