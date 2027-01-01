//! `ImapSource` against fake IMAP and SMTP servers that the tests start in-process, over TLS
//! with a test certificate. No network, no real accounts.

mod connect;
mod create;
mod delete_folder;
mod delete_forever;
mod deletes_many;
mod hardening;
mod imap;
mod kept;
mod labels;
mod limits;
mod listing;
mod long_sets;
mod mail_gone;
mod marks;
mod message_id_index;
mod move_folder;
mod moves;
mod moves_many;
mod no_uidnext;
mod notify;
mod pin;
mod refused_mail;
mod rename;
mod setup;
mod shared;
mod smtp;
mod subscriptions;
mod tree;
mod unopened;
mod watch;
