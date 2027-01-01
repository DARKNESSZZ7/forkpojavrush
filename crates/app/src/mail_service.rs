//! `MailService` (QML singleton): the Accounts, the sync status, the demo's clock, and the user's
//! flag actions on Threads (local-first through the sync engine; archive and trash are on
//! `ThreadListModel`, which takes the row out at once).

pub(crate) mod account_state;
mod fixing;
mod sign_in;

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qml_singleton]
        // `[{ id, tone, name, address, provider, server, syncWindow }]`, for the account dots and
        // Settings. `provider`: `gmail` for Google sign-in, `imap` for a password account;
        // `server`: "imap host · smtp host" for a password account,
        // else empty; `syncWindow`: days as text, or `all`. It changes when an Account is added,
        // changed or removed.
        #[qproperty(QString, accounts_json, READ, NOTIFY, cxx_name = "accountsJson")]
        // The demo's fixed "now" in ms for `Format.now`; 0 for real mail.
        #[qproperty(f64, now_ms, READ, CONSTANT, cxx_name = "nowMs")]
        // The list footer's status: "Synced just now", "Syncing…", "Offline", "Sync failed",
        // "Waiting for the server" (it failed or asked to wait; not a failure, triage.md H8),
        // "Sign-in needed".
        #[qproperty(QString, status, READ, NOTIFY)]
        // `["address", …]`: the Accounts that are offline now (their files cannot download).
        #[qproperty(QString, offline_json, READ, NOTIFY, cxx_name = "offlineJson")]
        // Each Account's sync state, for the list's loading, offline and empty states (see
        // `account_state`).
        #[qproperty(
            QString,
            account_states_json,
            READ,
            NOTIFY,
            cxx_name = "accountStatesJson"
        )]
        // The changes of whole folders that a server has not finished, the oldest first
        // (`large_changes`).
        #[qproperty(
            QString,
            large_changes_json,
            READ,
            NOTIFY,
            cxx_name = "largeChangesJson"
        )]
        type MailService = super::MailServiceRust;

        /// A short message for a toast, such as an action the server refused.
        #[qsignal]
        fn notice(self: Pin<&mut MailService>, text: QString);
        /// The server refused a `fileThreads` of `ThreadListModel`, and the Threads are where
        /// they were: JSON `{ threads, account, folder, name, added, provider }`.
        #[qsignal]
        #[cxx_name = "filingRefused"]
        fn filing_refused(self: Pin<&mut MailService>, filing: QString);

        /// The Folder is as it was before `hideFolders`: JSON `{ account, folder, name, hidden,
        /// provider }`, where `hidden` is what the provider did not do.
        #[qsignal]
        #[cxx_name = "folderRefused"]
        fn folder_refused(self: Pin<&mut MailService>, folder: QString);
        /// Hides Folders of an Account from the folder list, or shows them again. `folders`: their
        /// ids as JSON. The list has the change before the server knows it.
        #[qinvokable]
        #[cxx_name = "hideFolders"]
        fn hide_folders(self: &MailService, account: f64, folders: &QString, hidden: bool);

        /// Makes a Folder on the server, inside `parent` or at the top (-1). The answer is
        /// `folderCreated` with the same `ask`.
        #[qinvokable]
        #[cxx_name = "createFolder"]
        fn create_folder(self: &MailService, ask: i32, account: f64, parent: f64, name: &QString);
        /// The new Folder, or -1 with why not. `kind`: `offline`, `exists`, `gone` (the Folder
        /// around it), `signIn`, `later` (the same can work again) or `refused` with the `reason`.
        #[qsignal]
        #[cxx_name = "folderCreated"]
        fn folder_created(
            self: Pin<&mut MailService>,
            ask: i32,
            folder: f64,
            kind: QString,
            reason: QString,
        );
        /// Puts a Folder into `parent` or at the top (-1). The list has the change before the server
        /// knows it. The answer is `folderMoved` with the same `ask`.
        #[qinvokable]
        #[cxx_name = "moveFolder"]
        fn move_folder(self: &MailService, ask: i32, account: f64, folder: f64, parent: f64);
        /// The move is in the list, with the old `parent` for the undo (-1: the top), or `kind`
        /// and `reason` say why nothing changed, as in `folderCreated`.
        #[qsignal]
        #[cxx_name = "folderMoved"]
        fn folder_moved(
            self: Pin<&mut MailService>,
            ask: i32,
            parent: f64,
            kind: QString,
            reason: QString,
        );
        /// The Folder is in its old place again: JSON `{ account, folder, name, parent, provider }`,
        /// where `parent` is the place that the provider did not take, or -1.
        #[qsignal]
        #[cxx_name = "folderMoveRefused"]
        fn folder_move_refused(self: Pin<&mut MailService>, folder: QString);
        /// Moves a Folder with all that is in it into Trash, or deletes the label (Gmail). The list
        /// has the change before the server knows it. The answer is `folderDeleted` with the same
        /// `ask`.
        #[qinvokable]
        #[cxx_name = "deleteFolder"]
        fn delete_folder(self: &MailService, ask: i32, account: f64, folder: f64);
        /// The Folder is out of its place. `deleted`, for `restoreFolder`: JSON
        /// `{ folder, name, parent, labels, groups }`: `labels` is not null only for a label, and
        /// `groups` only when the emails go to Trash in groups. Or it is empty, and `kind` and `reason` say why nothing changed, as in
        /// `folderCreated`.
        #[qsignal]
        #[cxx_name = "folderDeleted"]
        fn folder_deleted(
            self: Pin<&mut MailService>,
            ask: i32,
            deleted: QString,
            kind: QString,
            reason: QString,
        );
        /// The undo of `deleteFolder`, with what `folderDeleted` gave. The answer is
        /// `folderRestored` with the same `ask`.
        #[qinvokable]
        #[cxx_name = "restoreFolder"]
        fn restore_folder(self: &MailService, ask: i32, account: f64, deleted: &QString);
        /// The Folder is in its place again. `ids`: the Folders that have another id now, as JSON
        /// `[[old, new]]`.
        #[qsignal]
        #[cxx_name = "folderRestored"]
        fn folder_restored(
            self: Pin<&mut MailService>,
            ask: i32,
            ids: QString,
            kind: QString,
            reason: QString,
        );
        /// The undo of a delete is gone from the screen: the server can hear of it. `deleted` as in
        /// `restoreFolder`.
        #[qinvokable]
        #[cxx_name = "endFolderUndo"]
        fn end_folder_undo(self: &MailService, account: f64, deleted: &QString);
        /// The server did not delete the Folder, which is in its place again: JSON
        /// `{ account, folder, name, provider }`.
        #[qsignal]
        #[cxx_name = "folderDeleteRefused"]
        fn folder_delete_refused(self: Pin<&mut MailService>, folder: QString);
        /// The server did not take the Folder out of Trash at the undo: JSON
        /// `{ account, folder, name, parent, taken, provider }`. `taken`: `parent` (-1: the top)
        /// has a Folder with this name.
        #[qsignal]
        #[cxx_name = "folderStaysInTrash"]
        fn folder_stays_in_trash(self: Pin<&mut MailService>, folder: QString);
        /// Gives a Folder another name on the server. The answer is `folderRenamed` with the same
        /// `ask`.
        #[qinvokable]
        #[cxx_name = "renameFolder"]
        fn rename_folder(self: &MailService, ask: i32, account: f64, folder: f64, name: &QString);
        /// The renamed Folder, or -1 with why not, as in `folderCreated`. `gone` is the Folder
        /// itself.
        #[qsignal]
        #[cxx_name = "folderRenamed"]
        fn folder_renamed(
            self: Pin<&mut MailService>,
            ask: i32,
            folder: f64,
            kind: QString,
            reason: QString,
        );

        /// How many emails the server would delete with `emptyFolder`. The answer is
        /// `emailsCounted` with the same `ask`.
        #[qinvokable]
        #[cxx_name = "countEmails"]
        fn count_emails(self: &MailService, ask: i32, account: f64, folder: f64);
        /// The number, or -1 with why not (`large_changes::why_not`).
        #[qsignal]
        #[cxx_name = "emailsCounted"]
        fn emails_counted(
            self: Pin<&mut MailService>,
            ask: i32,
            emails: f64,
            kind: QString,
            reason: QString,
        );
        /// Deletes all the mail that Trash or Spam has now, forever. `largeChangesJson` shows how
        /// far the server is.
        #[qinvokable]
        #[cxx_name = "emptyFolder"]
        fn empty_folder(self: &MailService, account: f64, folder: f64);
        /// The mail is out of the folder on this computer, or `kind` says why it is not. `undos`:
        /// the actions that have no undo any more, for their mail is gone, as JSON.
        #[qsignal]
        #[cxx_name = "folderEmptied"]
        fn folder_emptied(
            self: Pin<&mut MailService>,
            folder: f64,
            emails: f64,
            kind: QString,
            reason: QString,
            undos: QString,
        );
        /// What the server has in a Folder inside Trash, with the Folders in it. The answer is
        /// `folderContents` with the same `ask`. Hyperbox keeps what the last answer counted.
        #[qinvokable]
        #[cxx_name = "askFolderContents"]
        fn ask_folder_contents(self: &MailService, ask: i32, account: f64, folder: f64);
        /// The numbers, `folders` with the Folder itself, or -1 with why not
        /// (`large_changes::why_not`).
        #[qsignal]
        #[cxx_name = "folderContents"]
        fn folder_contents(
            self: Pin<&mut MailService>,
            ask: i32,
            folders: f64,
            emails: f64,
            kind: QString,
            reason: QString,
        );
        /// Deletes for good what `folderContents` counted for this `ask`, and nothing else.
        /// `largeChangesJson` shows how far the server is with the emails.
        #[qinvokable]
        #[cxx_name = "deleteFolderForever"]
        fn delete_folder_forever(self: &MailService, ask: i32);
        /// The Folder is out of the list, or `kind` and `reason` say why nothing changed. `undos` as
        /// in `folderEmptied`.
        #[qsignal]
        #[cxx_name = "folderDeletedForever"]
        fn folder_deleted_forever(
            self: Pin<&mut MailService>,
            ask: i32,
            kind: QString,
            reason: QString,
            undos: QString,
        );
        /// A Folder is in the list again after `deleteFolderForever`, with what is left in it: JSON
        /// `{ account, folder, name, provider, refused }`. `refused`: the server did not delete it.
        /// Else something came into it, or it left Trash.
        #[qsignal]
        #[cxx_name = "folderStays"]
        fn folder_stays(self: Pin<&mut MailService>, folder: QString);
        /// Marks every email of the folders as read, also the ones that are not on this computer.
        /// `folders`: `[[account, folder], …]` as JSON. They do not wait for each other, and there
        /// is one answer. `largeChangesJson` shows how far the servers are.
        #[qinvokable]
        #[cxx_name = "readFolders"]
        fn read_folders(self: &MailService, ask: i32, folders: &QString);
        /// `folders` has each one in the same order: `{ account, folder, emails, kind, reason }`, with
        /// `emails` -1 when nothing changed and why not. `undo` is the number for `undoAction`, 0
        /// when all of it was read before.
        #[qsignal]
        #[cxx_name = "foldersRead"]
        fn folders_read(self: Pin<&mut MailService>, ask: i32, folders: QString, undo: i32);
        /// The server answered for each email of a change: JSON, as in `largeChangesJson`. Not for
        /// one that the person undid.
        #[qsignal]
        #[cxx_name = "largeChangeEnded"]
        fn large_change_ended(self: Pin<&mut MailService>, change: QString);

        /// Syncs every Account that is synced, offline or failed now, without the wait ("Check for
        /// new mail"): a person's refresh, with the IMAP full check (contract v14c).
        #[qinvokable]
        fn retry(self: &MailService);
        /// `retry` for one Account: the list's refresh button in that Account's view.
        #[qinvokable]
        #[cxx_name = "retryAccount"]
        fn retry_account(self: &MailService, account: f64);

        /// Stars the newest Message, or unstars every starred Message of the Thread.
        #[qinvokable]
        #[cxx_name = "setStarred"]
        fn set_starred(self: &MailService, thread: f64, starred: bool);
        /// Unread: the newest Message; read: every Message of the Thread.
        #[qinvokable]
        #[cxx_name = "setUnread"]
        fn set_unread(self: &MailService, thread: f64, unread: bool);
        /// The same for many Threads in one change. `threads`: their ids as JSON; `mark`: `read`,
        /// `unread`, `star` or `unstar`. Answers with `threadsMarked` when more than one changed.
        #[qinvokable]
        #[cxx_name = "markThreads"]
        fn mark_threads(self: &MailService, threads: &QString, mark: &QString);
        /// `changed` Threads got the mark; `undo` is the number for `undoAction`.
        #[qsignal]
        #[cxx_name = "threadsMarked"]
        fn threads_marked(self: Pin<&mut MailService>, mark: QString, changed: i32, undo: i32);

        /// Reads the target without opening it or changing its read state.
        #[qinvokable]
        #[cxx_name = "requestThreadMenu"]
        fn request_thread_menu(self: Pin<&mut MailService>, thread: f64);
        #[qsignal]
        #[cxx_name = "threadMenuReady"]
        fn thread_menu_ready(self: Pin<&mut MailService>, thread: f64, json: QString);
        /// `requestThreadMenu` for a selection: one question for all `threads` (their ids as
        /// JSON). Returns its number. A later question makes it void.
        #[qinvokable]
        #[cxx_name = "requestSelectionMenu"]
        fn request_selection_menu(self: Pin<&mut MailService>, threads: &QString) -> i32;
        /// The answer to the last `requestSelectionMenu`. `facts` holds what is true of all the
        /// threads, or null when they are gone; `rows` the facts of each thread
        /// (`menu_actions::Selection`).
        #[qsignal]
        #[cxx_name = "selectionMenuReady"]
        fn selection_menu_ready(
            self: Pin<&mut MailService>,
            request: i32,
            facts: QString,
            rows: QString,
        );
        /// Asks which of the `threads` (ids as JSON) have mail only in Trash and Spam. Answers
        /// with `onlyInBinsReady`: a JSON object of each id with true or false.
        #[qinvokable]
        #[cxx_name = "requestOnlyInBins"]
        fn request_only_in_bins(self: &MailService, threads: &QString);
        #[qsignal]
        #[cxx_name = "onlyInBinsReady"]
        fn only_in_bins_ready(self: Pin<&mut MailService>, json: QString);
        /// Back to the Inbox after an archive (Undo of "Send and archive"). A refusal is a notice.
        #[qinvokable]
        #[cxx_name = "unarchiveThread"]
        fn unarchive_thread(self: &MailService, thread: f64);
        /// Undo of the action with this number (`threadsLeft`, `threadsMoved`, `threadsMarked`,
        /// `foldersRead`), once: every Thread it changed. A refusal is one notice, and the other Threads still come back.
        #[qinvokable]
        #[cxx_name = "undoAction"]
        fn undo_action(self: &MailService, number: i32);
        #[qinvokable]
        #[cxx_name = "markUnreadFrom"]
        fn mark_unread_from(self: &MailService, thread: f64, message: f64);
        #[qsignal]
        #[cxx_name = "actionCompleted"]
        fn action_completed(self: Pin<&mut MailService>, text: QString);

        /// Google sign-in progress, for `addGmailAccount` (`account` -1) and
        /// `reconnectAccount` (the Account's id). `state`: `browser` (open `url` with
        /// `Qt.openUrlExternally`), `waiting`, `done`, `cancelled`, `denied`, `refusedAdmin`
        /// (a Google Workspace admin blocks unverified apps), `partial` (the consent did not
        /// allow mail), `wrongAccount`, `duplicate`, `timedOut`, `noClient`, `badClient`,
        /// `offline`, `keyring` or `failed`. `text` is the copy; `details` the error behind
        /// `failed` and `keyring`, for "Details"; for `refusedAdmin` the Google client ID, for
        /// the admin; for `done` `{ id, ends }`: the Account's id and when Google ends its
        /// sign-in (ms since the epoch, from `refresh_token_expires_in`), or `ends` null.
        #[qsignal]
        #[cxx_name = "googleSignIn"]
        fn google_sign_in(
            self: Pin<&mut MailService>,
            account: f64,
            state: QString,
            text: QString,
            url: QString,
            details: QString,
        );

        /// Microsoft sign-in progress, for `addMicrosoftAccount` and `confirmMicrosoftAccount`
        /// (`account` -1) and `reconnectAccount` (the Account's id). `state`: the states of
        /// `googleSignIn`, `signedIn` ("Add this account?"), and after `reconnectAccount`
        /// `refused`: the sign-in worked, but Microsoft still refused the mail (IMAP off).
        /// `done` after `reconnectAccount` waits for the first sync. `json`:
        /// `{text, url, details}`, and for `signedIn` `{address, mail, sending}` (the servers'
        /// hosts).
        #[qsignal]
        #[cxx_name = "microsoftSignIn"]
        fn microsoft_sign_in(
            self: Pin<&mut MailService>,
            account: f64,
            state: QString,
            json: QString,
        );

        /// Fastmail sign-in progress, for `addFastmailAccount` and `confirmFastmailAccount`
        /// (`account` -1) and `reconnectAccount` (the Account's id). `state`: the states of
        /// `microsoftSignIn`, and `checking` before `signedIn`: Fastmail signed the person in,
        /// and Hyperbox reads the account. `json`: `{text, url, details}`; for `checking`
        /// `{address}`; for `signedIn` `{address, mail, sending, calendars}` (the hosts, and
        /// the number of calendars, or null when Hyperbox could not read them).
        #[qsignal]
        #[cxx_name = "fastmailSignIn"]
        fn fastmail_sign_in(
            self: Pin<&mut MailService>,
            account: f64,
            state: QString,
            json: QString,
        );

        /// Adds a Gmail Account through the browser; progress comes as `googleSignIn`. `hint`:
        /// the address the person typed (Google's page offers it first), or empty.
        #[qinvokable]
        #[cxx_name = "addGmailAccount"]
        fn add_gmail_account(self: &MailService, hint: &QString);
        /// Signs in with Microsoft through the browser; progress comes as `microsoftSignIn`,
        /// up to `signedIn`. Nothing is saved until `confirmMicrosoftAccount`. `hint`: the
        /// address Microsoft's page offers first, or empty.
        #[qinvokable]
        #[cxx_name = "addMicrosoftAccount"]
        fn add_microsoft_account(self: &MailService, hint: &QString);
        /// "Add account" after `signedIn`: saves the Account (`microsoftSignIn` `done`).
        #[qinvokable]
        #[cxx_name = "confirmMicrosoftAccount"]
        fn confirm_microsoft_account(self: &MailService);
        /// "Use another account" or Cancel after `signedIn`: drops the sign-in, saves nothing.
        #[qinvokable]
        #[cxx_name = "discardMicrosoftSignIn"]
        fn discard_microsoft_sign_in(self: &MailService);
        /// Signs in with Fastmail through the browser; progress comes as `fastmailSignIn`, up to
        /// `signedIn`. Nothing is saved until `confirmFastmailAccount`. `hint`: the address
        /// Fastmail's page offers first, or empty.
        #[qinvokable]
        #[cxx_name = "addFastmailAccount"]
        fn add_fastmail_account(self: &MailService, hint: &QString);
        /// "Add account" after `signedIn`: saves the Account (`fastmailSignIn` `done`).
        #[qinvokable]
        #[cxx_name = "confirmFastmailAccount"]
        fn confirm_fastmail_account(self: &MailService);
        /// "Use another account" or Cancel after `signedIn`: drops the sign-in, saves nothing.
        #[qinvokable]
        #[cxx_name = "discardFastmailSignIn"]
        fn discard_fastmail_sign_in(self: &MailService);
        /// Ends the browser sign-in that waits, whichever provider's (state `cancelled`).
        #[qinvokable]
        #[cxx_name = "cancelSignIn"]
        fn cancel_sign_in(self: &MailService);
        /// Signs an Account in again with the same Google, Microsoft or Fastmail account;
        /// progress comes as `googleSignIn`, `microsoftSignIn` or `fastmailSignIn`.
        #[qinvokable]
        #[cxx_name = "reconnectAccount"]
        fn reconnect_account(self: &MailService, account: f64);

        /// Saves a new app password for a password Account that the server refused, and syncs
        /// with it at once (the account page's card). Answers with `fixFinished`.
        #[qinvokable]
        #[cxx_name = "changePassword"]
        fn change_password(self: &MailService, account: f64, password: &QString);
        /// "Try again" on the Account's blocked services (`Engine::retry_service`).
        /// Answers with `fixFinished`.
        #[qinvokable]
        #[cxx_name = "retryBlocked"]
        fn retry_blocked(self: &MailService, account: f64);
        /// "Trust the new certificate" of an Account on Proton Mail Bridge
        /// (`Service::trust_new_certificate`). `fingerprint`: the certificate the card
        /// shows (`now` of `bridgeCertificatesFound`). Answers with `fixFinished`; `changed`:
        /// Bridge refused another certificate since, nothing is trusted, and the card reads
        /// the certificates again.
        #[qinvokable]
        #[cxx_name = "trustCertificate"]
        fn trust_certificate(self: &MailService, account: f64, fingerprint: &QString);
        /// "Do not trust": the block stays, and the mail view's banner goes until the next
        /// start (`declined` in `accountStatesJson`).
        #[qinvokable]
        #[cxx_name = "declineCertificate"]
        fn decline_certificate(self: Pin<&mut MailService>, account: f64);
        /// The facts of the Bridge card (`Service::bridge_certificates`). Answers with
        /// `bridgeCertificatesFound`.
        #[qinvokable]
        #[cxx_name = "bridgeCertificates"]
        fn bridge_certificates(self: &MailService, account: f64);
        /// `json`: `{ was, now, launcher }`; `was` and `now` are `{ fingerprint, validFrom }`
        /// or null.
        #[qsignal]
        #[cxx_name = "bridgeCertificatesFound"]
        fn bridge_certificates_found(self: Pin<&mut MailService>, account: f64, json: QString);
        /// Starts Proton Mail Bridge from its desktop entry ("Open Bridge").
        #[qinvokable]
        #[cxx_name = "openBridge"]
        fn open_bridge(self: &MailService);
        /// The end of `changePassword` or `retryBlocked`: `state` is `done` (it syncs again),
        /// `refused` (the provider refused again), `offline` (not checked: no network or the
        /// server failed) or `failed`; `text` says why, for `failed`.
        #[qsignal]
        #[cxx_name = "fixFinished"]
        fn fix_finished(self: Pin<&mut MailService>, account: f64, state: QString, text: QString);

        /// What the account page's Services row needs beyond `accountsJson`. Answers with
        /// `servicesReady`.
        #[qinvokable]
        #[cxx_name = "requestServices"]
        fn request_services(self: &MailService, account: f64);
        /// `json`: `{ calendars }`, the Account's calendars (0 with none or before the first
        /// calendar sync).
        #[qsignal]
        #[cxx_name = "servicesReady"]
        fn services_ready(self: Pin<&mut MailService>, account: f64, json: QString);

        /// Counts what removing the Account deletes for good, for the remove dialog. Answers with
        /// `unsentCounted`: its Messages in the Outbox and its drafts with no copy on the server.
        #[qinvokable]
        #[cxx_name = "countUnsent"]
        fn count_unsent(self: &MailService, account: f64);
        #[qsignal]
        #[cxx_name = "unsentCounted"]
        fn unsent_counted(self: Pin<&mut MailService>, account: f64, outbox: i32, drafts: i32);

        /// Removes the Account with its mail on this computer, its Outbox Messages and its
        /// keyring secrets. Answers with `accountRemoved`.
        #[qinvokable]
        #[cxx_name = "removeAccount"]
        fn remove_account(self: &MailService, account: f64);
        /// `error` is empty when the Account is removed, else why it is not.
        #[qsignal]
        #[cxx_name = "accountRemoved"]
        fn account_removed(self: Pin<&mut MailService>, account: f64, error: QString);

        /// Saves the Account's name and color (1 … 12); a color in use swaps with that Account.
        /// Answers with `accountUpdated`.
        #[qinvokable]
        #[cxx_name = "updateAccount"]
        fn update_account(self: &MailService, account: f64, name: &QString, tone: i32);
        /// Saves the Account's icon (a name from the icon library; empty: the first letter).
        /// Answers with `accountUpdated`.
        #[qinvokable]
        #[cxx_name = "setAccountIcon"]
        fn set_account_icon(self: &MailService, account: f64, name: &QString);
        /// Saves a custom photo for the Account from a local image file URL or path.
        /// Answers with `accountAvatarResult`.
        #[qinvokable]
        #[cxx_name = "setAccountAvatarFile"]
        fn set_account_avatar_file(self: &MailService, account: f64, file: &QString);
        /// Makes the Account's saved photo its active mark again. Answers with `accountUpdated`.
        #[qinvokable]
        #[cxx_name = "useAccountAvatar"]
        fn use_account_avatar(self: &MailService, account: f64);
        /// Removes the Account's photo so its icon or letter shows again.
        #[qinvokable]
        #[cxx_name = "clearAccountAvatar"]
        fn clear_account_avatar(self: &MailService, account: f64);
        /// Fetches the Account's photo from Gravatar when `gravatar_enabled` is true. Answers
        /// with `accountAvatarResult`.
        #[qinvokable]
        #[cxx_name = "fetchAccountAvatar"]
        fn fetch_account_avatar(self: &MailService, account: f64, gravatar_enabled: bool);
        /// Result of an account avatar change or fetch.
        #[qsignal]
        #[cxx_name = "accountAvatarResult"]
        fn account_avatar_result(
            self: Pin<&mut MailService>,
            account: f64,
            ok: bool,
            message: QString,
        );
        /// Saves whether the Account's mail is in the Unified Inbox and the other unified
        /// mailboxes. Answers with `accountUpdated`.
        #[qinvokable]
        #[cxx_name = "setAccountUnified"]
        fn set_account_unified(self: &MailService, account: f64, on: bool);
        /// Saves the Folder Archive moves to: the remote id `folder`, or Automatic for an empty
        /// one. Answers with `accountUpdated`.
        #[qinvokable]
        #[cxx_name = "setArchiveFolder"]
        fn set_archive_folder(self: &MailService, account: f64, folder: &QString);
        /// The facts of the account's "Archive folder" choice (`Service::archive_folders`).
        /// Answers with `archiveFoldersFound`.
        #[qinvokable]
        #[cxx_name = "archiveFolders"]
        fn archive_folders(self: &MailService, account: f64);
        /// `json` is null when the account's folders could not be read.
        #[qsignal]
        #[cxx_name = "archiveFoldersFound"]
        fn archive_folders_found(self: Pin<&mut MailService>, account: f64, json: QString);
        /// The icons of the library that match `query`, as JSON `[{name, label, path}]`: the
        /// suggested icons for an empty query (`account_icons::search`).
        #[qinvokable]
        #[cxx_name = "searchIcons"]
        fn search_icons(self: &MailService, query: &QString) -> QString;
        /// `error` is empty when the change is saved, else why it is not.
        #[qsignal]
        #[cxx_name = "accountUpdated"]
        fn account_updated(self: Pin<&mut MailService>, account: f64, error: QString);

        /// Saves the name people see with the Account's own address (empty: none). Answers
        /// with `accountUpdated`, as the sending changes below.
        #[qinvokable]
        #[cxx_name = "setSenderName"]
        fn set_sender_name(self: &MailService, account: f64, name: &QString);
        /// Adds the alias `address` with `name`, or renames it.
        #[qinvokable]
        #[cxx_name = "saveIdentity"]
        fn save_identity(self: &MailService, account: f64, address: &QString, name: &QString);
        /// Removes the alias `address` and its signature.
        #[qinvokable]
        #[cxx_name = "removeIdentity"]
        fn remove_identity(self: &MailService, account: f64, address: &QString);
        /// Saves the stored signature of the Account's `address` as it is: `json` is a stored
        /// signature of either form (docs/adr/0025: Undo puts one back); `null` removes it.
        #[qinvokable]
        #[cxx_name = "saveSignature"]
        fn save_signature(self: &MailService, account: f64, address: &QString, json: &QString);
        /// Sets where the signature of the Account's `address` goes: replies and forwards, and
        /// above the quoted mail.
        #[qinvokable]
        #[cxx_name = "setSignatureSwitches"]
        fn set_signature_switches(
            self: &MailService,
            account: f64,
            address: &QString,
            for_replies: bool,
            above_quote: bool,
        );
        /// Reads a Google Account's send-as addresses from Gmail and fills in the name, the
        /// aliases and the signatures that are not set.
        #[qinvokable]
        #[cxx_name = "importGmailIdentities"]
        fn import_gmail_identities(self: &MailService, account: f64);

        /// Saves the sync window of every Account: days as text, or `all`. A running sync keeps
        /// its window until Hyperbox starts again. Answers with `syncWindowSaved`.
        #[qinvokable]
        #[cxx_name = "setSyncWindow"]
        fn set_sync_window(self: &MailService, window: &QString);
        /// `error` is empty when the window is saved, else why it is not.
        #[qsignal]
        #[cxx_name = "syncWindowSaved"]
        fn sync_window_saved(self: Pin<&mut MailService>, error: QString);

        /// Saves the display order of all Accounts (`json`: `[id, …]`, each Account once).
        /// Answers with `accountOrderSaved`.
        #[qinvokable]
        #[cxx_name = "reorderAccounts"]
        fn reorder_accounts(self: &MailService, json: &QString);
        /// `error` is empty when the order is saved, else why it is not.
        #[qsignal]
        #[cxx_name = "accountOrderSaved"]
        fn account_order_saved(self: Pin<&mut MailService>, error: QString);
    }

    impl cxx_qt::Initialize for MailService {}
    impl cxx_qt::Threading for MailService {}
}

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cxx_qt::{CxxQtType, Threading};
use cxx_qt_lib::QString;
use hyperbox_core::contract::model::{
    Account, AccountId, FlagChanges, Folder, FolderId, MessageId, ThreadId,
};
use hyperbox_core::contract::store::Store;
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder;
use hyperbox_sync::{AccountState, Event, FolderChange, FolderContents, OutboxState};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;

use crate::commands::{self, ThreadMark, Undo};
use crate::large_changes::{self, LargeChanges};
use crate::menu_actions;
use crate::service::{Refused, Service, SyncWindow, service};
use crate::thread_list_model::whole;
use account_state::{Since, accounts_text, state_texts};

pub struct MailServiceRust {
    menu_sequence: u64,
    menu_requests: HashMap<ThreadId, u64>,
    /// The number of the last question for a selection. The work for an older one stops.
    selection_menu: Arc<AtomicI32>,
    /// The last question of `askFolderContents`.
    contents: Arc<Mutex<Question>>,
    accounts_json: QString,
    now_ms: f64,
    status: QString,
    offline_json: QString,
    account_states_json: QString,
    large_changes_json: QString,
}

#[derive(Default)]
struct Question {
    ask: i32,
    /// What the server answered.
    found: Option<(AccountId, FolderContents)>,
}

impl Default for MailServiceRust {
    fn default() -> Self {
        let s = service();
        let mut since = Since::default();
        let (status, states) = state_texts(s, &mut since, now_ms());
        Self {
            menu_sequence: 0,
            menu_requests: HashMap::new(),
            selection_menu: Arc::default(),
            contents: Arc::default(),
            accounts_json: QString::from(accounts_text(s).as_str()),
            now_ms: s.now.map_or(0.0, |t| t as f64 * 1000.0),
            status: QString::from(status),
            offline_json: QString::from("[]"),
            account_states_json: QString::from(states.as_str()),
            large_changes_json: QString::from("[]"),
        }
    }
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

type Qt = cxx_qt::CxxQtThread<qobject::MailService>;

fn notice_failure(qt: &Qt, error: &Error) -> std::result::Result<(), cxx_qt::ThreadingQueueError> {
    let text = format!("Could not apply a change: {error}");
    qt.queue(move |service| service.notice(QString::from(text.as_str())))
}

fn notice_delete_refused(
    qt: &Qt,
    error: &Error,
) -> std::result::Result<(), cxx_qt::ThreadingQueueError> {
    let text = delete_refused(error);
    qt.queue(move |service| service.notice(QString::from(text.as_str())))
}

/// How long a refused change has to give the Threads back their Folders.
const GIVEN_BACK: Duration = Duration::from_secs(2);

/// Says which filings in the Account the server refused. The engine says first that a change
/// failed, and gives the Threads their Folders back after that. `false`: no filing went back, so
/// another change failed.
async fn tell_refused(qt: &Qt, account: AccountId) -> bool {
    let s = service();
    let mut events = s.engine.events();
    let end = tokio::time::Instant::now() + GIVEN_BACK;
    let mut told = false;
    loop {
        let refused = s.undo_log.refused(&s.engine, account).await;
        for Refused { filing, threads } in refused.unwrap_or_default() {
            told = true;
            let provider = s.account(account);
            let provider = provider.as_ref().map_or("", menu_actions::provider);
            let text = json!({
                "threads": threads, "account": account, "folder": filing.folder,
                "name": filing.name, "added": filing.added, "provider": provider,
            })
            .to_string();
            let _ = qt.queue(move |service| service.filing_refused(QString::from(text.as_str())));
        }
        let changed = async {
            loop {
                match events.recv().await {
                    Ok(Event::ThreadsChanged { account: a, .. }) if a == account => return,
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => std::future::pending().await,
                }
            }
        };
        if tokio::time::timeout_at(end, changed).await.is_err() {
            break;
        }
    }
    told
}

impl cxx_qt::Initialize for qobject::MailService {
    fn initialize(self: Pin<&mut Self>) {
        let qt = self.qt_thread();
        let s = service();
        let mut events = s.engine.events();
        let mut accounts = s.watch_accounts();
        // An add may complete between this QObject's default snapshot and subscription.
        accounts.mark_changed();
        s.spawn(async move {
            let mut since = Since::default();
            let mut syncing = false;
            let mut large = LargeChanges::default();
            // The Accounts with a `tell_refused` on its way.
            let telling: Arc<Mutex<HashSet<AccountId>>> = Arc::default();
            let (told, mut heard) = mpsc::unbounded_channel();
            loop {
                let event = tokio::select! {
                    changed = accounts.changed() => {
                        if changed.is_err() { return; }
                        None
                    }
                    Some(account) = heard.recv() => {
                        large.told(account);
                        continue;
                    }
                    event = events.recv() => match event {
                        Ok(event) => Some(event),
                        Err(RecvError::Lagged(_)) => None,
                        Err(RecvError::Closed) => return,
                    },
                };
                let membership_changed = event.is_none();
                // The start, a missed event, or an Account that went with its changes.
                if membership_changed {
                    match s.engine.large_changes().await {
                        Ok(changes) => large.read(changes),
                        Err(e) => log::warn!("the changes of whole folders: {e}"),
                    }
                    let json = large.json();
                    if qt
                        .queue(move |service| service.set_large_changes(json))
                        .is_err()
                    {
                        return;
                    }
                }
                let sent = match event {
                    Some(Event::ActionFailed { account, error }) => {
                        let error = large.failed(account, error);
                        if !s.undo_log.files(account) {
                            error.map_or(Ok(()), |e| notice_failure(&qt, &e))
                        } else {
                            if telling.lock().is_ok_and(|mut on| on.insert(account)) {
                                let (qt, telling) = (qt.clone(), telling.clone());
                                let told = told.clone();
                                s.spawn(async move {
                                    if tell_refused(&qt, account).await {
                                        let _ = told.send(account);
                                    } else if let Some(error) = error {
                                        let _ = notice_failure(&qt, &error);
                                    }
                                    let _ = telling.lock().map(|mut on| on.remove(&account));
                                });
                            }
                            Ok(())
                        }
                    }
                    Some(Event::DeleteRefused { account, error }) => {
                        match large.refused(account, error) {
                            Some(error) => notice_delete_refused(&qt, &error),
                            None => Ok(()),
                        }
                    }
                    Some(Event::LargeChange(change)) => {
                        large.set(change);
                        let untold = change.ended.then(|| large.untold(&change)).flatten();
                        let json = large.json();
                        let ended = (change.ended && !s.undo_log.undid(change.id))
                            .then(|| large_changes::facts(&change).to_string());
                        let sent = qt.queue(move |mut service| {
                            service.as_mut().set_large_changes(json);
                            if let Some(ended) = ended {
                                service.large_change_ended(QString::from(ended.as_str()));
                            }
                        });
                        match untold {
                            Some(error) if change.change == FolderChange::DeleteForever => {
                                notice_delete_refused(&qt, &error)
                            }
                            Some(error) => notice_failure(&qt, &error),
                            None => sent,
                        }
                    }
                    Some(Event::FolderRefused {
                        account,
                        folder,
                        name,
                        hidden,
                    }) => {
                        let provider = s.account(account);
                        let provider = provider.as_ref().map_or("", menu_actions::provider);
                        let text = json!({
                            "account": account, "folder": folder, "name": name, "hidden": hidden,
                            "provider": provider,
                        })
                        .to_string();
                        qt.queue(move |service| {
                            service.folder_refused(QString::from(text.as_str()))
                        })
                    }
                    Some(Event::FolderMoveRefused {
                        account,
                        folder,
                        name,
                        parent,
                    }) => {
                        let provider = s.account(account);
                        let provider = provider.as_ref().map_or("", menu_actions::provider);
                        let text = json!({
                            "account": account, "folder": folder, "name": name,
                            "parent": parent.map_or(-1, |p| p.0), "provider": provider,
                        })
                        .to_string();
                        qt.queue(move |service| {
                            service.folder_move_refused(QString::from(text.as_str()))
                        })
                    }
                    Some(Event::FolderDeleteRefused {
                        account,
                        folder,
                        name,
                    }) => {
                        let provider = s.account(account);
                        let provider = provider.as_ref().map_or("", menu_actions::provider);
                        let text = json!({
                            "account": account, "folder": folder, "name": name,
                            "provider": provider,
                        })
                        .to_string();
                        qt.queue(move |service| {
                            service.folder_delete_refused(QString::from(text.as_str()))
                        })
                    }
                    Some(Event::FolderStays {
                        account,
                        folder,
                        name,
                        refused,
                    }) => {
                        let provider = s.account(account);
                        let provider = provider.as_ref().map_or("", menu_actions::provider);
                        let text = json!({
                            "account": account, "folder": folder, "name": name,
                            "provider": provider, "refused": refused,
                        })
                        .to_string();
                        qt.queue(move |service| service.folder_stays(QString::from(text.as_str())))
                    }
                    Some(Event::FolderStaysInTrash {
                        account,
                        folder,
                        name,
                        parent,
                        taken,
                    }) => {
                        let provider = s.account(account);
                        let provider = provider.as_ref().map_or("", menu_actions::provider);
                        let text = json!({
                            "account": account, "folder": folder, "name": name,
                            "parent": parent.map_or(-1, |p| p.0), "taken": taken,
                            "provider": provider,
                        })
                        .to_string();
                        qt.queue(move |service| {
                            service.folder_stays_in_trash(QString::from(text.as_str()))
                        })
                    }
                    // Refresh on changes to either the configured accounts or their sync states.
                    // A sent Message can have switched its Account to Graph (no event says so).
                    Some(
                        Event::Account { .. }
                        | Event::SyncActivityChanged { .. }
                        | Event::ServiceBlocked { .. }
                        | Event::Outbox {
                            state: OutboxState::Sent,
                            ..
                        },
                    )
                    | None => {
                        let offline: Vec<String> = s
                            .engine
                            .states()
                            .iter()
                            .filter(|(_, state)| matches!(state, AccountState::Offline(_)))
                            .filter_map(|(id, _)| s.account(*id).map(|a| a.address))
                            .collect();
                        let offline = serde_json::to_string(&offline).unwrap_or_default();
                        // A sync that ended (the first one of an Account fetches thousands of
                        // messages) left holes in the heap.
                        let was_syncing = std::mem::replace(
                            &mut syncing,
                            s.engine
                                .states()
                                .values()
                                .any(|state| matches!(state, AccountState::Syncing)),
                        );
                        if was_syncing && !syncing {
                            crate::memory::after_burst();
                        }
                        let (text, states) = state_texts(s, &mut since, now_ms());
                        let accounts = membership_changed.then(|| accounts_text(s));
                        qt.queue(move |mut service| {
                            service.as_mut().set_status(text);
                            service.as_mut().set_offline(offline);
                            service.as_mut().set_account_states(states);
                            if let Some(accounts) = accounts {
                                service.set_accounts(accounts);
                            }
                        })
                    }
                    Some(_) => Ok(()),
                };
                if sent.is_err() {
                    return;
                }
            }
        });
    }
}

/// The ids of Threads, from the JSON of QML.
fn thread_ids(json: &str) -> Result<Vec<ThreadId>> {
    serde_json::from_str(json).map_err(|e| Error::Invalid(format!("threads: {e}")))
}

/// What the menus need to know about the Folders of each Account.
async fn known_folders(s: &Service) -> Result<menu_actions::Known> {
    let accounts = s.accounts().iter().map(|a| a.id).collect();
    Ok(menu_actions::Known {
        unopened: s.engine.unopened(),
        deleted: s.engine.folders_being_deleted(accounts).await?,
    })
}

/// Takes the facts of many Threads (`threads`: their ids as JSON) into what `new` makes, in
/// slices, so that the reader gets the store between them. `None` when it is not `wanted` any
/// more.
async fn read_threads<T: Send + 'static>(
    threads: &str,
    new: impl FnOnce(Vec<Account>) -> T,
    add: fn(&mut T, &dyn Store, ThreadId) -> Result<()>,
    wanted: impl Fn() -> bool,
) -> Result<Option<T>> {
    let s = service();
    let mut facts = new(s.accounts());
    for slice in thread_ids(threads)?.chunks(commands::READ_SLICE) {
        if !wanted() {
            return Ok(None);
        }
        let slice = slice.to_vec();
        facts = s
            .read(move |store| {
                for id in slice {
                    add(&mut facts, store, id)?;
                }
                Ok(facts)
            })
            .await?;
    }
    Ok(Some(facts))
}

/// What the person reads when the server kept mail that they deleted forever. A refusal of
/// Hyperbox is a sentence with the next step; one of the server is in its own words.
fn delete_refused(error: &Error) -> String {
    let reason = match error {
        Error::Rejected(reason) => reason.clone(),
        other => other.to_string(),
    };
    let mut letters = reason.chars();
    let reason: String = letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default();
    format!("Hyperbox did not delete the mail forever. {reason}")
        .trim_end()
        .to_owned()
}

/// A number of emails for QML, or -1 with why not.
fn emails_answer(emails: Result<usize>) -> (f64, QString, QString) {
    match emails {
        Ok(emails) => (emails as f64, QString::default(), QString::default()),
        Err(e) => {
            log::info!("a folder was not emptied: {e}");
            let (kind, reason) = large_changes::why_not(e);
            (-1.0, QString::from(kind), QString::from(&reason))
        }
    }
}

/// Why a Folder was not created, changed or deleted, as `folderCreated` says it.
fn not_done(error: Error) -> (&'static str, String) {
    match error {
        Error::Offline(_) => ("offline", String::new()),
        Error::Auth(_) => ("signIn", String::new()),
        Error::NotFound(_) => ("gone", String::new()),
        Error::Rejected(reason) if reason == new_folder::EXISTS => ("exists", String::new()),
        Error::Rejected(reason) | Error::Invalid(reason) => ("refused", reason),
        _ => ("later", String::new()),
    }
}

/// The words of `folderDeleted` and `folderRestored`: what was done, the kind and the reason.
fn json_answer(answer: Result<impl serde::Serialize>) -> (QString, QString, QString) {
    match answer {
        Ok(done) => {
            let done = json!(done).to_string();
            (QString::from(&done), QString::default(), QString::default())
        }
        Err(e) => {
            log::info!("a folder was not deleted or restored: {e}");
            let (kind, reason) = not_done(e);
            (
                QString::default(),
                QString::from(kind),
                QString::from(&reason),
            )
        }
    }
}

/// The words of `folderCreated` and `folderRenamed`: the Folder, the kind and the reason.
fn folder_answer(answer: Result<Folder>) -> (f64, QString, QString) {
    match answer {
        Ok(folder) => (folder.id.0 as f64, QString::default(), QString::default()),
        Err(e) => {
            log::info!("a folder was not created or renamed: {e}");
            let (kind, reason) = not_done(e);
            (-1.0, QString::from(kind), QString::from(&reason))
        }
    }
}

impl qobject::MailService {
    fn set_offline(mut self: Pin<&mut Self>, json: String) {
        let json = QString::from(json.as_str());
        if self.offline_json != json {
            self.as_mut().rust_mut().offline_json = json;
            self.offline_json_changed();
        }
    }

    fn set_accounts(mut self: Pin<&mut Self>, json: String) {
        let json = QString::from(json.as_str());
        if self.accounts_json != json {
            self.as_mut().rust_mut().accounts_json = json;
            self.accounts_json_changed();
        }
    }

    fn set_account_states(mut self: Pin<&mut Self>, json: String) {
        let json = QString::from(json.as_str());
        if self.account_states_json != json {
            self.as_mut().rust_mut().account_states_json = json;
            self.account_states_json_changed();
        }
    }

    fn set_large_changes(mut self: Pin<&mut Self>, json: String) {
        let json = QString::from(json.as_str());
        if self.large_changes_json != json {
            self.as_mut().rust_mut().large_changes_json = json;
            self.large_changes_json_changed();
        }
    }

    fn retry(&self) {
        Self::wake_accounts(|_| true);
    }

    fn retry_account(&self, account: f64) {
        let id = AccountId(account as i64);
        Self::wake_accounts(|a| a == id);
    }

    fn wake_accounts(wanted: impl Fn(AccountId) -> bool) {
        let s = service();
        for (account, state) in s.engine.states() {
            // "Check for new mail" is a person's refresh: a synced account also syncs now, with
            // the IMAP full check (contract v14c). A running round keeps the wake for one more
            // round, which does the full check if this one is past it. Sign-in and Blocked wait
            // for their own action.
            if wanted(account)
                && matches!(
                    state,
                    AccountState::Idle
                        | AccountState::Syncing
                        | AccountState::Offline(_)
                        | AccountState::Failed(_)
                )
            {
                s.engine.wake(account);
            }
        }
    }

    fn set_status(mut self: Pin<&mut Self>, text: &str) {
        let text = QString::from(text);
        if self.status != text {
            self.as_mut().rust_mut().status = text;
            self.status_changed();
        }
    }

    fn set_starred(&self, thread: f64, starred: bool) {
        self.mark(
            thread,
            if starred {
                ThreadMark::Star
            } else {
                ThreadMark::Unstar
            },
        );
    }

    fn set_unread(&self, thread: f64, unread: bool) {
        self.mark(
            thread,
            if unread {
                ThreadMark::Unread
            } else {
                ThreadMark::Read
            },
        );
    }

    fn mark(&self, thread: f64, mark: ThreadMark) {
        self.run(thread, move |s, id| async move {
            commands::mark_thread(&s.engine, id, mark).await.map(drop)
        });
    }

    fn hide_folders(&self, account: f64, folders: &QString, hidden: bool) {
        let (account, folders) = (AccountId(account as i64), folders.to_string());
        self.change(async move {
            let folders: Vec<FolderId> = serde_json::from_str(&folders)
                .map_err(|e| Error::Invalid(format!("folders: {e}")))?;
            let engine = &service().engine;
            engine.set_hidden(account, folders, hidden).await.map(drop)
        });
    }

    fn create_folder(&self, ask: i32, account: f64, parent: f64, name: &QString) {
        let (account, name) = (AccountId(account as i64), name.to_string());
        let parent = (parent >= 0.0).then_some(FolderId(parent as i64));
        let qt = self.qt_thread();
        service().spawn(async move {
            let made = service().engine.create_folder(account, parent, &name).await;
            let (folder, kind, reason) = folder_answer(made);
            let _ = qt.queue(move |service| service.folder_created(ask, folder, kind, reason));
        });
    }

    fn move_folder(&self, ask: i32, account: f64, folder: f64, parent: f64) {
        let (account, folder) = (AccountId(account as i64), FolderId(folder as i64));
        let parent = (parent >= 0.0).then_some(FolderId(parent as i64));
        let qt = self.qt_thread();
        service().spawn(async move {
            let moved = service().engine.move_folder(account, folder, parent).await;
            let (old, kind, reason) = match moved {
                Ok(old) => (old.map_or(-1.0, |p| p.0 as f64), "", String::new()),
                Err(e) => {
                    log::info!("a folder was not moved: {e}");
                    let (kind, reason) = not_done(e);
                    (-1.0, kind, reason)
                }
            };
            let (kind, reason) = (QString::from(kind), QString::from(&reason));
            let _ = qt.queue(move |service| service.folder_moved(ask, old, kind, reason));
        });
    }

    fn delete_folder(&self, ask: i32, account: f64, folder: f64) {
        let (account, folder) = (AccountId(account as i64), FolderId(folder as i64));
        let qt = self.qt_thread();
        service().spawn(async move {
            let deleted = service().engine.delete_folder(account, folder).await;
            let (deleted, kind, reason) = json_answer(deleted);
            let _ = qt.queue(move |service| service.folder_deleted(ask, deleted, kind, reason));
        });
    }

    fn restore_folder(&self, ask: i32, account: f64, deleted: &QString) {
        let account = AccountId(account as i64);
        let deleted = serde_json::from_str(&deleted.to_string());
        let qt = self.qt_thread();
        service().spawn(async move {
            let restored = match deleted {
                Ok(deleted) => service().engine.restore_folder(account, &deleted).await,
                Err(e) => Err(Error::Invalid(e.to_string())),
            };
            let (ids, kind, reason) = json_answer(restored);
            let _ = qt.queue(move |service| service.folder_restored(ask, ids, kind, reason));
        });
    }

    fn end_folder_undo(&self, account: f64, deleted: &QString) {
        let account = AccountId(account as i64);
        let Ok(deleted) = serde_json::from_str(&deleted.to_string()) else {
            return log::warn!("the undo of no deleted folder ended");
        };
        service().spawn(async move {
            // The engine also ends it by itself, later.
            if let Err(e) = service().engine.end_folder_undo(account, &deleted).await {
                log::warn!("the undo of a deleted folder did not end: {e}");
            }
        });
    }

    fn rename_folder(&self, ask: i32, account: f64, folder: f64, name: &QString) {
        let (account, name) = (AccountId(account as i64), name.to_string());
        let folder = FolderId(folder as i64);
        let qt = self.qt_thread();
        service().spawn(async move {
            let engine = &service().engine;
            let renamed = engine.rename_folder(account, folder, &name).await;
            let (folder, kind, reason) = folder_answer(renamed);
            let _ = qt.queue(move |service| service.folder_renamed(ask, folder, kind, reason));
        });
    }

    fn count_emails(&self, ask: i32, account: f64, folder: f64) {
        let (account, folder) = (AccountId(account as i64), FolderId(folder as i64));
        let qt = self.qt_thread();
        service().spawn(async move {
            let counted = service().engine.count_deletable(account, folder).await;
            let (emails, kind, reason) = emails_answer(counted);
            let _ = qt.queue(move |service| service.emails_counted(ask, emails, kind, reason));
        });
    }

    fn empty_folder(&self, account: f64, folder: f64) {
        let (account, folder) = (AccountId(account as i64), FolderId(folder as i64));
        let qt = self.qt_thread();
        service().spawn(async move {
            let s = service();
            let all = FolderChange::DeleteForever;
            let emptied = s.engine.change_folder(account, folder, false, all).await;
            let undos = match &emptied {
                Ok(_) => s.undo_log.forget_gone(&s.engine).await,
                Err(_) => Ok(Vec::new()),
            };
            let undos = undos.unwrap_or_else(|e| {
                log::warn!("the undo of mail that is gone: {e}");
                Vec::new()
            });
            let undos = QString::from(&json!(undos).to_string());
            let (emails, kind, reason) = emails_answer(emptied.map(|done| done.emails));
            let _ = qt.queue(move |service| {
                service.folder_emptied(folder.0 as f64, emails, kind, reason, undos);
            });
        });
    }

    fn ask_folder_contents(&self, ask: i32, account: f64, folder: f64) {
        let (account, folder) = (AccountId(account as i64), FolderId(folder as i64));
        let (qt, question) = (self.qt_thread(), Arc::clone(&self.contents));
        *question.lock().unwrap() = Question { ask, found: None };
        service().spawn(async move {
            let found = service().engine.folder_contents(account, folder).await;
            let (folders, emails, kind, reason) = match found {
                Ok(contents) => {
                    let numbers = (contents.folders as f64, contents.emails as f64);
                    let mut last = question.lock().unwrap();
                    if last.ask == ask {
                        last.found = Some((account, contents));
                    }
                    (numbers.0, numbers.1, "", String::new())
                }
                Err(e) => {
                    log::info!("the emails of a folder were not counted: {e}");
                    let (kind, reason) = large_changes::why_not(e);
                    (-1.0, -1.0, kind, reason)
                }
            };
            let (kind, reason) = (QString::from(kind), QString::from(&reason));
            let _ = qt.queue(move |service| {
                service.folder_contents(ask, folders, emails, kind, reason);
            });
        });
    }

    fn delete_folder_forever(&self, ask: i32) {
        let counted = {
            let mut last = self.contents.lock().unwrap();
            last.found.take().filter(|_| last.ask == ask)
        };
        let qt = self.qt_thread();
        service().spawn_change(async move {
            let s = service();
            let deleted = match counted {
                Some((account, contents)) => {
                    s.engine.delete_folder_forever(account, &contents).await
                }
                None => Err(Error::Invalid("The folder was not counted.".into())),
            };
            let undos = match &deleted {
                Ok(()) => s.undo_log.forget_gone(&s.engine).await,
                Err(_) => Ok(Vec::new()),
            };
            let undos = undos.unwrap_or_else(|e| {
                log::warn!("the undo of mail that is gone: {e}");
                Vec::new()
            });
            let (kind, reason) = match deleted {
                Ok(()) => ("", String::new()),
                Err(e) => {
                    log::info!("a folder was not deleted forever: {e}");
                    large_changes::why_not(e)
                }
            };
            let (kind, reason) = (QString::from(kind), QString::from(&reason));
            let undos = QString::from(&json!(undos).to_string());
            let _ = qt.queue(move |service| {
                service.folder_deleted_forever(ask, kind, reason, undos);
            });
        });
    }

    fn read_folders(&self, ask: i32, folders: &QString) {
        let folders: Vec<(AccountId, FolderId)> =
            serde_json::from_str(&folders.to_string()).unwrap_or_default();
        let qt = self.qt_thread();
        service().spawn_change(async move {
            let s = service();
            let done = commands::read_folders(&s.engine, folders.clone()).await;
            let steps = done.iter().flatten().filter_map(|changed| changed.undo);
            let steps = steps.map(Undo::from).collect();
            let undo = s.undo_log.keep(&s.engine, steps, None).await;
            let answers = (folders.into_iter().zip(done)).map(|((account, folder), done)| {
                whole::answer(account, folder, done.map(|done| done.emails))
            });
            let answers = QString::from(&Value::Array(answers.collect()).to_string());
            let _ = qt.queue(move |service| service.folders_read(ask, answers, undo));
        });
    }

    fn mark_threads(&self, threads: &QString, mark: &QString) {
        let (threads, name) = (threads.to_string(), mark.to_string());
        let qt = self.qt_thread();
        self.change(async move {
            let threads = thread_ids(&threads)?;
            let mark = serde_json::from_value(Value::from(name.as_str()))
                .map_err(|e| Error::Invalid(format!("mark: {e}")))?;
            let s = service();
            let marked = commands::mark_threads(&s.engine, threads, mark).await?;
            // One Thread changes without a word, as with its own button.
            if marked.changed > 1 {
                let undo = s.undo_log.keep(&s.engine, marked.undo, None).await;
                let changed = i32::try_from(marked.changed).unwrap_or(i32::MAX);
                let _ = qt.queue(move |service| {
                    service.threads_marked(QString::from(name.as_str()), changed, undo);
                });
            }
            marked.error.map_or(Ok(()), Err)
        });
    }

    fn request_selection_menu(self: Pin<&mut Self>, threads: &QString) -> i32 {
        let latest = Arc::clone(&self.selection_menu);
        let number = latest.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let threads = threads.to_string();
        let qt = self.qt_thread();
        service().spawn(async move {
            let wanted = || latest.load(Ordering::Relaxed) == number;
            let read = async {
                let known = known_folders(service()).await?;
                let new = |accounts| menu_actions::Selection::new(accounts, known);
                read_threads(&threads, new, |all, store, id| all.add(store, id), wanted).await
            };
            let (facts, rows, error) = match read.await {
                Ok(None) => return,
                Ok(Some(all)) => {
                    let (facts, rows) = all.finish();
                    (facts.to_string(), rows.to_string(), None)
                }
                Err(e) => ("null".into(), "null".into(), Some(e.to_string())),
            };
            let _ = qt.queue(move |mut service| {
                if service.selection_menu.load(Ordering::Relaxed) != number {
                    return;
                }
                if let Some(error) = error {
                    service.as_mut().notice(QString::from(error.as_str()));
                }
                let (facts, rows) = (facts.as_str().into(), rows.as_str().into());
                service.selection_menu_ready(number, facts, rows);
            });
        });
        number
    }

    fn request_only_in_bins(&self, threads: &QString) {
        let threads = threads.to_string();
        let qt = self.qt_thread();
        service().spawn(async move {
            let read = read_threads(
                &threads,
                menu_actions::OnlyInBins::new,
                |found, store, id| found.add(store, id),
                || true,
            );
            match read.await {
                Ok(found) => {
                    let json = found.map_or(Value::Null, |f| f.finish()).to_string();
                    let _ =
                        qt.queue(move |service| service.only_in_bins_ready(json.as_str().into()));
                }
                Err(e) => log::warn!("the search did not read its selection: {e}"),
            }
        });
    }

    fn request_thread_menu(mut self: Pin<&mut Self>, thread: f64) {
        let id = ThreadId(thread as i64);
        let sequence = self.menu_sequence.wrapping_add(1);
        {
            let mut rust = self.as_mut().rust_mut();
            rust.menu_sequence = sequence;
            rust.menu_requests.insert(id, sequence);
        }
        let s = service();
        let qt = self.qt_thread();
        s.spawn(async move {
            let result = async {
                let (accounts, known) = (s.accounts(), known_folders(s).await?);
                s.read(move |store| menu_actions::context(store, id, &accounts, &known))
                    .await
            }
            .await;
            let _ = qt.queue(move |mut service| {
                if service.menu_requests.get(&id) != Some(&sequence) {
                    return;
                }
                service.as_mut().rust_mut().menu_requests.remove(&id);
                let context = match result {
                    Ok(context) => context,
                    Err(e) => {
                        service
                            .as_mut()
                            .notice(QString::from(e.to_string().as_str()));
                        Value::Null
                    }
                };
                service.thread_menu_ready(thread, QString::from(context.to_string().as_str()));
            });
        });
    }

    fn unarchive_thread(&self, thread: f64) {
        self.run(thread, |s, id| async move {
            commands::unarchive(&s.engine, id).await.map(drop)
        });
    }

    fn undo_action(&self, number: i32) {
        self.change(async move {
            let s = service();
            s.undo_log.undo(&s.engine, number).await
        });
    }

    fn mark_unread_from(&self, thread: f64, message: f64) {
        let qt = self.qt_thread();
        self.run(thread, move |s, id| async move {
            let targets = s
                .read(move |store| {
                    menu_actions::unread_targets(&store.thread(id)?, MessageId(message as i64))
                })
                .await?;
            for target in targets {
                s.engine
                    .set_flags(
                        target,
                        FlagChanges {
                            seen: Some(false),
                            ..Default::default()
                        },
                    )
                    .await?;
            }
            let _ = qt.queue(|service| {
                service.action_completed(QString::from("Marked as unread from here"))
            });
            Ok(())
        });
    }

    fn count_unsent(&self, account: f64) {
        let qt = self.qt_thread();
        let s = service();
        let id = AccountId(account as i64);
        s.spawn(async move {
            let count = match s.engine.outbox().await {
                Ok(items) => items.iter().filter(|i| i.account == id).count() as i32,
                Err(e) => {
                    log::warn!("the outbox did not load: {e}");
                    0
                }
            };
            let drafts = match s.engine.local_only_drafts(id).await {
                Ok(drafts) => drafts as i32,
                Err(e) => {
                    log::warn!("the drafts of an account were not counted: {e}");
                    0
                }
            };
            let _ = qt.queue(move |service| service.unsent_counted(account, count, drafts));
        });
    }

    fn remove_account(&self, account: f64) {
        let qt = self.qt_thread();
        let s = service();
        let id = AccountId(account as i64);
        s.spawn(async move {
            let _ = match s.remove_account(id).await {
                Ok(_) => {
                    let mut since = Since::default();
                    let (text, states) = state_texts(s, &mut since, now_ms());
                    qt.queue(move |mut service| {
                        service.as_mut().set_status(text);
                        service.as_mut().set_account_states(states);
                        service.account_removed(account, QString::default());
                    })
                }
                Err(e) => {
                    let text = e.to_string();
                    qt.queue(move |service| {
                        service.account_removed(account, QString::from(text.as_str()))
                    })
                }
            };
        });
    }

    fn update_account(&self, account: f64, name: &QString, tone: i32) {
        let qt = self.qt_thread();
        let s = service();
        let id = AccountId(account as i64);
        let name = name.to_string();
        let tone = u8::try_from(tone).unwrap_or(0);
        s.spawn(async move {
            let error = match s.update_account(id, &name, tone).await {
                Ok(()) => String::new(),
                Err(e) => e.to_string(),
            };
            let _ = qt.queue(move |service| {
                service.account_updated(account, QString::from(error.as_str()));
            });
        });
    }

    fn set_account_icon(&self, account: f64, name: &QString) {
        let name = name.to_string();
        self.change_sending(account, move |s| async move {
            s.set_account_icon(AccountId(account as i64), &name).await
        });
    }

    fn set_account_avatar_file(&self, account: f64, file: &QString) {
        let qt = self.qt_thread();
        let s = service();
        let path = crate::file_url::local_path(&file.to_string());
        s.spawn(async move {
            let (ok, message) = match s
                .set_account_avatar_file(AccountId(account as i64), &path)
                .await
            {
                Ok(()) => (true, String::new()),
                Err(e) => (false, e.to_string()),
            };
            let _ = qt.queue(move |service| {
                service.account_avatar_result(account, ok, QString::from(message.as_str()));
            });
        });
    }

    fn use_account_avatar(&self, account: f64) {
        self.change_sending(account, move |s| async move {
            s.use_account_avatar(AccountId(account as i64)).await
        });
    }

    fn clear_account_avatar(&self, account: f64) {
        self.change_sending(account, move |s| async move {
            s.clear_account_avatar(AccountId(account as i64)).await
        });
    }

    fn fetch_account_avatar(&self, account: f64, gravatar_enabled: bool) {
        let qt = self.qt_thread();
        let s = service();
        s.spawn(async move {
            let (ok, message) = match s
                .fetch_account_avatar(AccountId(account as i64), gravatar_enabled)
                .await
            {
                Ok(true) => (true, String::new()),
                Ok(false) => (
                    false,
                    "Hyperbox found no photo for this address. Choose an image from your computer."
                        .into(),
                ),
                Err(e) => (false, e.to_string()),
            };
            let _ = qt.queue(move |service| {
                service.account_avatar_result(account, ok, QString::from(message.as_str()));
            });
        });
    }

    fn set_account_unified(&self, account: f64, on: bool) {
        self.change_sending(account, move |s| async move {
            s.set_account_unified(AccountId(account as i64), on).await
        });
    }

    fn set_archive_folder(&self, account: f64, folder: &QString) {
        let folder = Some(folder.to_string()).filter(|f| !f.is_empty());
        self.change_sending(account, move |s| async move {
            s.set_archive_folder(AccountId(account as i64), folder)
                .await
        });
    }

    fn archive_folders(&self, account: f64) {
        let qt = self.qt_thread();
        let s = service();
        s.spawn(async move {
            let json = s
                .archive_folders(AccountId(account as i64))
                .await
                .unwrap_or(serde_json::Value::Null)
                .to_string();
            let _ = qt.queue(move |service| {
                service.archive_folders_found(account, QString::from(json.as_str()));
            });
        });
    }

    fn search_icons(&self, query: &QString) -> QString {
        QString::from(
            crate::account_icons::search(&query.to_string())
                .to_string()
                .as_str(),
        )
    }

    /// Runs a change of the Account's sending on the mail runtime and answers with
    /// `accountUpdated`.
    fn change_sending<F>(&self, account: f64, change: impl FnOnce(&'static Service) -> F)
    where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        let qt = self.qt_thread();
        let work = change(service());
        service().spawn(async move {
            let error = work.await.err().map(|e| e.to_string()).unwrap_or_default();
            let _ = qt.queue(move |service| {
                service.account_updated(account, QString::from(error.as_str()));
            });
        });
    }

    fn set_sender_name(&self, account: f64, name: &QString) {
        let name = name.to_string();
        self.change_sending(account, move |s| async move {
            s.set_sender_name(AccountId(account as i64), &name).await
        });
    }

    fn save_identity(&self, account: f64, address: &QString, name: &QString) {
        let (address, name) = (address.to_string(), name.to_string());
        self.change_sending(account, move |s| async move {
            s.save_identity(AccountId(account as i64), &address, &name)
                .await
        });
    }

    fn remove_identity(&self, account: f64, address: &QString) {
        let address = address.to_string();
        self.change_sending(account, move |s| async move {
            s.remove_identity(AccountId(account as i64), &address).await
        });
    }

    fn save_signature(&self, account: f64, address: &QString, json: &QString) {
        let address = address.to_string();
        let stored = serde_json::from_str::<serde_json::Value>(&json.to_string());
        self.change_sending(account, move |s| async move {
            let id = AccountId(account as i64);
            match stored {
                Ok(serde_json::Value::Null) => s.remove_signature(id, &address).await,
                Ok(stored) => s.save_stored_signature(id, &address, stored).await,
                Err(_) => Err(Error::Invalid("Could not read the signature.".into())),
            }
        });
    }

    fn set_signature_switches(
        &self,
        account: f64,
        address: &QString,
        for_replies: bool,
        above_quote: bool,
    ) {
        let address = address.to_string();
        self.change_sending(account, move |s| async move {
            s.set_signature_switches(
                AccountId(account as i64),
                &address,
                for_replies,
                above_quote,
            )
            .await
        });
    }

    fn import_gmail_identities(&self, account: f64) {
        self.change_sending(account, move |s| async move {
            s.import_gmail_identities(AccountId(account as i64)).await
        });
    }

    fn set_sync_window(&self, window: &QString) {
        let qt = self.qt_thread();
        let s = service();
        let window = SyncWindow::parse(&window.to_string());
        s.spawn(async move {
            let error = match window {
                Some(window) => s.set_sync_window(window).await.err(),
                None => Some(Error::Invalid("This sync window is not valid.".into())),
            }
            .map_or_else(String::new, |e| e.to_string());
            let _ = qt.queue(move |service| {
                service.sync_window_saved(QString::from(error.as_str()));
            });
        });
    }

    fn reorder_accounts(&self, json: &QString) {
        let qt = self.qt_thread();
        let s = service();
        let parsed = crate::account_order::parse_ids(&json.to_string());
        s.spawn(async move {
            let error = match parsed {
                Ok(order) => s.reorder_accounts(&order).await.err(),
                Err(e) => Some(e),
            }
            .map_or_else(String::new, |e| e.to_string());
            let _ = qt.queue(move |service| {
                service.account_order_saved(QString::from(error.as_str()));
            });
        });
    }

    /// Runs an action on the mail runtime; a failure becomes a `notice`.
    fn run<F, Fut>(&self, thread: f64, action: F)
    where
        F: FnOnce(&'static Service, ThreadId) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<()>> + Send + 'static,
    {
        if thread < 0.0 {
            return;
        }
        self.change(action(service(), ThreadId(thread as i64)));
    }

    /// Runs a change of the person's; a refusal is a notice.
    fn change<Fut>(&self, work: Fut)
    where
        Fut: std::future::Future<Output = Result<()>> + Send + 'static,
    {
        let qt = self.qt_thread();
        service().spawn_change(async move {
            if let Err(e) = work.await {
                let text = e.to_string();
                let _ = qt.queue(move |service| service.notice(QString::from(text.as_str())));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_was_not_created_says_what_to_do() {
        let of = |error| not_done(error).0;
        assert_eq!(of(Error::Offline("x".into())), "offline");
        assert_eq!(of(Error::Auth("x".into())), "signIn");
        assert_eq!(of(Error::NotFound("x".into())), "gone");
        assert_eq!(of(Error::Rejected(new_folder::EXISTS.into())), "exists");
        assert_eq!(
            not_done(Error::Rejected("Too many folders.".into())),
            ("refused", "Too many folders.".to_owned())
        );
        // Only a try again helps, and the words of the server do not.
        assert_eq!(
            not_done(Error::Server {
                message: "500".into(),
                retry_after: None
            }),
            ("later", String::new())
        );
    }

    #[test]
    fn a_refused_permanent_delete_says_why_in_a_sentence() {
        let own = "This Gmail sign-in does not let Hyperbox delete forever. To allow it, sign in to Gmail again in Settings.";
        for (error, text) in [
            (Error::Rejected(own.into()), own),
            (
                Error::Rejected("permission denied".into()),
                "Permission denied",
            ),
            (Error::Offline("no route".into()), "Offline: no route"),
        ] {
            let expected = format!("Hyperbox did not delete the mail forever. {text}");
            assert_eq!(delete_refused(&error), expected);
        }
        let silent = delete_refused(&Error::Rejected(String::new()));
        assert_eq!(silent, "Hyperbox did not delete the mail forever.");
    }
}
