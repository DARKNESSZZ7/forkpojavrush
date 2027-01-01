//! Many changes in one transaction ([`Store::apply_edits`]).

use super::*;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::store::Edit;

const READ: Flags = Flags {
    seen: true,
    starred: false,
    answered: false,
    draft: false,
};

fn flags(remote_id: &str, flags: Flags) -> Edit {
    Edit {
        remote_id: remote_id.into(),
        flags: Some(flags),
        folders: None,
    }
}

fn state(f: &Fixture, remote_id: &str) -> (Flags, Vec<FolderId>) {
    let state = f.store.message_state(f.account, remote_id).unwrap();
    state.unwrap()
}

/// A fixture with these Messages in the Inbox, each in its own Thread.
fn inbox(remote_ids: &[&str]) -> Fixture {
    let mut f = fixture();
    for id in remote_ids {
        let mut m = message(f.account, id);
        m.folders = vec![f.inbox];
        f.add(&m);
    }
    f
}

#[test]
fn all_edits_are_saved_or_none() {
    let mut f = inbox(&["a", "b"]);
    let both = [flags("a", READ), flags("b", READ)];
    let unknown = [both[0].clone(), flags("nope", READ), both[1].clone()];
    let refused = f.store.apply_edits(f.account, &unknown);
    assert!(matches!(refused, Err(Error::NotFound(_))), "{refused:?}");
    assert_eq!(state(&f, "a").0, Flags::default());
    assert!(f.rows(&Query::default()).iter().all(|r| r.unread));

    f.store.apply_edits(f.account, &both).unwrap();
    assert!(f.rows(&Query::default()).iter().all(|r| !r.unread));
}

#[test]
fn an_edit_with_nothing_in_it_still_needs_its_message() {
    let mut f = inbox(&["a"]);
    let nothing = |id: &str| Edit {
        remote_id: id.into(),
        flags: None,
        folders: None,
    };
    let before = state(&f, "a");
    f.store.apply_edits(f.account, &[]).unwrap();
    f.store.apply_edits(f.account, &[nothing("a")]).unwrap();
    assert_eq!(state(&f, "a"), before);
    let gone = f.store.apply_edits(f.account, &[nothing("nope")]);
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
}

#[test]
fn one_edit_changes_the_flags_and_the_folders() {
    let mut f = inbox(&["a"]);
    let edit = Edit {
        folders: Some(vec![f.travel]),
        ..flags("a", READ)
    };
    f.store.apply_edits(f.account, &[edit]).unwrap();
    assert_eq!(state(&f, "a"), (READ, vec![f.travel]));

    // A folder that is not there takes the flags of the same edit back too.
    let edit = Edit {
        folders: Some(vec![FolderId(99)]),
        ..flags("a", Flags::default())
    };
    let refused = f.store.apply_edits(f.account, &[edit]);
    assert!(matches!(refused, Err(Error::NotFound(_))), "{refused:?}");
    assert_eq!(state(&f, "a"), (READ, vec![f.travel]));
}

#[test]
fn the_later_of_two_edits_of_a_message_counts() {
    let mut f = inbox(&["a"]);
    let folders = Edit {
        flags: None,
        folders: Some(vec![f.travel]),
        ..flags("a", READ)
    };
    let edits = [flags("a", READ), folders, flags("a", Flags::default())];
    f.store.apply_edits(f.account, &edits).unwrap();
    assert_eq!(state(&f, "a"), (Flags::default(), vec![f.travel]));
    assert!(f.rows(&Query::default())[0].unread);
}

/// The Thread's row follows its last Message, and is written once for all of them.
#[test]
fn a_thread_of_many_messages_is_refreshed_once() {
    let mut f = inbox(&["a"]);
    for n in 0..9 {
        f.add(&reply(f.account, &format!("r{n}"), "a"));
    }
    assert_eq!(f.thread_count(), 1);
    let mut edits: Vec<Edit> = (0..9).map(|n| flags(&format!("r{n}"), READ)).collect();
    f.store.apply_edits(f.account, &edits).unwrap();
    assert!(f.rows(&Query::default())[0].unread, "the first is unread");

    edits.push(flags("a", READ));
    let before = f.store.conn.total_changes();
    f.store.apply_edits(f.account, &edits).unwrap();
    assert!(!f.rows(&Query::default())[0].unread);
    assert_eq!(f.store.conn.total_changes() - before, 10 + 1);
}

/// The Gmail API and Graph report no answered state: the store keeps the local one.
#[test]
fn an_edit_keeps_the_answered_flag_that_the_provider_does_not_know() {
    let mut f = fixture();
    let gmail = f.store.add_account(&gmail_account(2)).unwrap();
    let answered = Flags {
        answered: true,
        ..Flags::default()
    };
    for (account, kept) in [(gmail, true), (f.account, false)] {
        f.add(&message(account, "a"));
        f.store
            .apply_edits(account, &[flags("a", answered)])
            .unwrap();
        f.store.apply_edits(account, &[flags("a", READ)]).unwrap();
        let (flags, _) = f.store.message_state(account, "a").unwrap().unwrap();
        assert!(flags.seen);
        assert_eq!(flags.answered, kept);
    }
}
