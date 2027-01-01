//! The LIST answer as Folders: SPECIAL-USE roles (RFC 6154), common and localized names when
//! the server gives none, the Folders inside others, and names people can read (modified UTF-7,
//! RFC 3501 5.1.3).

use std::collections::{HashMap, HashSet};

use hyperbox_core::contract::model::FolderRole;
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::{folder_names, folder_path};
use imap_proto::NameAttribute;

use crate::session::Listed;

/// More levels than this stay together in one name, so a hostile path of thousands of levels
/// does not make thousands of rows.
const MAX_LEVELS: usize = 100;

/// The first character in the id of a row without mail. The rest is the path of the server. No
/// command can name such a row (`Command::mailbox`), and a mailbox with it in its name is not
/// listed.
const NO_MAILBOX: char = '\u{1}';

/// Whether this id is a row without mail, and not a mailbox of the server.
pub(crate) fn is_no_mailbox(id: &str) -> bool {
    id.starts_with(NO_MAILBOX)
}

/// The path on the server of a row, also of one without mail.
pub(crate) fn path_of(id: &str) -> &str {
    id.strip_prefix(NO_MAILBOX).unwrap_or(id)
}

/// The Folders of an account. Only `mailboxes` hold mail.
#[derive(Debug, Default)]
pub(crate) struct Tree {
    /// INBOX first, then in the server's order.
    pub(crate) mailboxes: Vec<RemoteFolder>,
    /// The rows above them that hold no mail: a parent with `\Noselect` or `\NonExistent`, or one
    /// that the server does not list. Each has a Folder inside.
    pub(crate) no_mail: Vec<RemoteFolder>,
    /// Archive has a Folder: a role from the server, the Folder with all mail, or an "Archive" at
    /// the top of the account. "Work/Archive" is a Folder of the person.
    pub(crate) has_archive: bool,
}

impl Tree {
    /// The path of each Folder, as `folder_path` makes it from the stored ones.
    pub(crate) fn paths(&self) -> HashMap<&str, String> {
        let by_id: HashMap<&str, &RemoteFolder> = self
            .mailboxes
            .iter()
            .chain(&self.no_mail)
            .map(|f| (f.remote_id.as_str(), f))
            .collect();
        let path = |folder: &RemoteFolder| {
            let mut names = vec![folder.name.as_str()];
            let mut parent = folder.parent.as_deref();
            while let Some(above) = parent.and_then(|id| by_id.get(id)) {
                names.push(&above.name);
                parent = above.parent.as_deref();
            }
            names.reverse();
            names.join("/")
        };
        by_id.values().map(|f| (&*f.remote_id, path(f))).collect()
    }
}

/// The Folders of a server. Names give a role only when no mailbox has that role from the server
/// (`folder_names`).
pub(crate) fn folders(listed: Vec<Listed>) -> Tree {
    // The delimiter of each path that holds no mail.
    let mut closed: HashMap<String, Option<String>> = HashMap::new();
    let mut ids: HashMap<String, String> = HashMap::new();
    let mut real = Vec::new();
    let mut seen = HashSet::new();
    for l in listed {
        let key = key(&l.path, l.delimiter.as_deref());
        if l.attributes.iter().any(no_mail) {
            closed.entry(key).or_insert(l.delimiter);
        } else if !is_no_mailbox(&l.path)
            && (key != INBOX || !ids.contains_key(INBOX))
            && seen.insert(l.path.clone())
        {
            ids.entry(key).or_insert_with(|| l.path.clone());
            real.push(l);
        }
    }

    // The path above each mailbox, when it is not a mailbox.
    let mut above_real: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut tree = Tree::default();
    let mut special = HashSet::new();
    for l in real {
        let mut folder = mailbox(&l);
        if folder.role.is_some() {
            special.insert(folder.remote_id.clone());
        }
        if let Some(above) = above(&l.path, l.delimiter.as_deref()) {
            match ids.get(&above) {
                Some(id) => folder.parent = Some(id.clone()),
                None if above == INBOX => {}
                None => {
                    folder.parent = Some(row_id(&above));
                    above_real.insert(l.path, (above, l.delimiter));
                }
            }
        }
        tree.mailboxes.push(folder);
    }
    tree.mailboxes
        .sort_by_key(|f| f.role != Some(FolderRole::Inbox));
    folder_names::assign_roles(&mut tree.mailboxes, top_level);
    tree.has_archive = has_archive(&tree.mailboxes, |f| special.contains(&f.remote_id));

    let mut made = HashSet::new();
    for folder in &mut tree.mailboxes {
        let Some((mut path, mut delimiter)) = above_real.remove(&folder.remote_id) else {
            continue;
        };
        if folder.role.is_some() {
            // Its row is at the top, and a row with only such Folders inside has nothing to open.
            folder.parent = None;
            continue;
        }
        while made.insert(path.clone()) {
            // The server knows the delimiter of a parent that it lists.
            delimiter = closed.get(&path).cloned().unwrap_or(delimiter);
            let name = display_name(&path, delimiter.as_deref());
            let mut row = RemoteFolder::new(row_id(&path), name, None);
            row.holds_mail = false;
            row.rights.add_mail = false;
            row.rights.remove_mail = false;
            let next = above(&path, delimiter.as_deref());
            let mailbox = next.as_ref().and_then(|next| ids.get(next));
            let next = next.filter(|next| next != INBOX);
            row.parent = mailbox.cloned().or_else(|| next.as_deref().map(row_id));
            tree.no_mail.push(row);
            match next {
                Some(next) if mailbox.is_none() => path = next,
                _ => break,
            }
        }
    }
    tree
}

/// The labels of Gmail. The server names every role, and only Gmail puts mail in Sent and Drafts.
/// A label is inside another one only when that label exists, as with the Gmail API.
pub(crate) fn gmail_folders(listed: Vec<Listed>) -> Tree {
    let mut mailboxes: Vec<RemoteFolder> = listed
        .iter()
        .filter(|l| !l.attributes.iter().any(no_mail) && !is_no_mailbox(&l.path))
        .map(|l| {
            let mut folder = mailbox(l);
            folder.rights.add_mail =
                !matches!(folder.role, Some(FolderRole::Sent | FolderRole::Drafts));
            if folder.role.is_none()
                && !["[Gmail]/", "[Google Mail]/"]
                    .iter()
                    .any(|own| l.path.starts_with(own))
            {
                folder.name = l.path.split('/').map(decoded).collect::<Vec<_>>().join("/");
            }
            folder
        })
        .collect();
    mailboxes.sort_by_key(|f| f.role != Some(FolderRole::Inbox));
    folder_path::nest(mailboxes.iter_mut().filter(|f| f.role.is_none()));
    Tree {
        has_archive: has_archive(&mailboxes, |_| true),
        mailboxes,
        ..Tree::default()
    }
}

fn mailbox(l: &Listed) -> RemoteFolder {
    let inbox = l.path.eq_ignore_ascii_case(INBOX);
    let role = l.attributes.iter().find_map(special_use);
    let role = role.or_else(|| inbox.then_some(FolderRole::Inbox));
    let name = display_name(&l.path, l.delimiter.as_deref());
    let mut folder = RemoteFolder::new(l.path.clone(), name, role);
    folder.rights.add_folder = !l.attributes.contains(&NameAttribute::NoInferiors);
    folder
}

fn has_archive(mailboxes: &[RemoteFolder], from_server: impl Fn(&RemoteFolder) -> bool) -> bool {
    mailboxes.iter().any(|f| match f.role {
        Some(FolderRole::All) => true,
        Some(FolderRole::Archive) => from_server(f) || top_level(f),
        _ => f.name.eq_ignore_ascii_case("archive") && top_level(f),
    })
}

/// A mailbox at the top of the account: no parent, or right under INBOX (servers such as
/// Courier and Cyrus keep every folder there: `INBOX.Archiv`).
fn top_level(folder: &RemoteFolder) -> bool {
    folder
        .parent
        .as_ref()
        .is_none_or(|id| id.eq_ignore_ascii_case(INBOX))
}

const INBOX: &str = "INBOX";

fn row_id(path: &str) -> String {
    format!("{NO_MAILBOX}{path}")
}

/// The path without a delimiter at its end, and with INBOX in capitals: the server does not tell
/// its letter cases apart.
fn key(path: &str, delimiter: Option<&str>) -> String {
    let path = match delimiter.filter(|d| !d.is_empty()) {
        Some(d) => path.trim_end_matches(d),
        None => path,
    };
    match path.split_at_checked(INBOX.len()) {
        Some((first, rest))
            if first.eq_ignore_ascii_case(INBOX)
                && (rest.is_empty() || delimiter.is_some_and(|d| rest.starts_with(d))) =>
        {
            format!("{INBOX}{rest}")
        }
        _ => path.to_owned(),
    }
}

/// The path above the last level, and the last level. A delimiter at the start or at the end, or
/// a second one in a row, starts no level without a name.
fn split<'a>(path: &'a str, delimiter: Option<&str>) -> (Option<&'a str>, &'a str) {
    let Some(d) = delimiter.filter(|d| !d.is_empty()) else {
        return (None, path);
    };
    let whole = path.trim_end_matches(d);
    let Some((at, _)) = whole.match_indices(d).take(MAX_LEVELS).last() else {
        return (None, if whole.is_empty() { path } else { whole });
    };
    let above = whole[..at].trim_end_matches(d);
    let name = whole[at..].trim_start_matches(d);
    ((!above.is_empty()).then_some(above), name)
}

fn above(path: &str, delimiter: Option<&str>) -> Option<String> {
    split(path, delimiter).0.map(|path| key(path, delimiter))
}

fn no_mail(attribute: &NameAttribute<'_>) -> bool {
    match attribute {
        NameAttribute::NoSelect => true,
        NameAttribute::Extension(e) => e.eq_ignore_ascii_case("\\NonExistent"),
        _ => false,
    }
}

fn special_use(attribute: &NameAttribute<'_>) -> Option<FolderRole> {
    Some(match attribute {
        NameAttribute::All => FolderRole::All,
        NameAttribute::Archive => FolderRole::Archive,
        NameAttribute::Drafts => FolderRole::Drafts,
        NameAttribute::Flagged => FolderRole::Starred,
        NameAttribute::Junk => FolderRole::Spam,
        NameAttribute::Sent => FolderRole::Sent,
        NameAttribute::Trash => FolderRole::Trash,
        NameAttribute::Extension(e) if e.eq_ignore_ascii_case("\\Important") => {
            FolderRole::Important
        }
        _ => return None,
    })
}

/// The last level of the path, decoded; INBOX shows as "Inbox".
fn display_name(path: &str, delimiter: Option<&str>) -> String {
    if path.eq_ignore_ascii_case(INBOX) {
        return "Inbox".into();
    }
    decoded(split(path, delimiter).1)
}

/// The text as it is when it is not valid modified UTF-7.
fn decoded(name: &str) -> String {
    decode_utf7(name).unwrap_or_else(|| name.to_owned())
}

/// The inverse of [`decode_utf7`]: each run of characters that are not printable ASCII is one
/// base64 part.
pub(crate) fn encode_utf7(text: &str) -> String {
    let mut out = String::new();
    let mut units: Vec<u8> = Vec::new();
    for ch in text.chars() {
        if !matches!(ch, ' '..='~') {
            let mut pair = [0; 2];
            let pair = ch.encode_utf16(&mut pair).iter();
            units.extend(pair.flat_map(|unit| unit.to_be_bytes()));
            continue;
        }
        flush_units(&mut out, &mut units);
        out.push(ch);
        if ch == '&' {
            out.push('-');
        }
    }
    flush_units(&mut out, &mut units);
    out
}

/// Writes the base64 part for the UTF-16BE bytes collected so far, and clears them.
fn flush_units(out: &mut String, units: &mut Vec<u8>) {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD_NO_PAD;
    if units.is_empty() {
        return;
    }
    let encoded = STANDARD_NO_PAD.encode(std::mem::take(units));
    out.push('&');
    out.push_str(&encoded.replace('/', ","));
    out.push('-');
}

/// Modified UTF-7: `&` starts base64 of UTF-16BE (with `,` for `/`), `-` ends it, `&-` is `&`.
/// `None` when the text is not valid modified UTF-7.
pub(crate) fn decode_utf7(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after.find('-')?;
        let encoded = &after[..end];
        if encoded.is_empty() {
            out.push('&');
        } else {
            let bytes = decode_base64_unpadded(&encoded.replace(',', "/"))?;
            let (pairs, remainder) = bytes.as_chunks::<2>();
            if !remainder.is_empty() {
                return None;
            }
            let units: Vec<u16> = pairs.iter().copied().map(u16::from_be_bytes).collect();
            out.push_str(&String::from_utf16(&units).ok()?);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

fn decode_base64_unpadded(text: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD_NO_PAD;
    STANDARD_NO_PAD.decode(text).ok()
}

#[cfg(test)]
mod tests {
    use hyperbox_core::contract::source::FolderRights;

    use super::*;

    fn listed(path: &str, attributes: Vec<NameAttribute<'static>>) -> Listed {
        Listed {
            path: path.into(),
            delimiter: Some("/".into()),
            attributes,
        }
    }

    #[test]
    fn maps_special_use_then_common_names() {
        let list = vec![
            listed("Archive", vec![]),
            listed("INBOX", vec![]),
            listed("Sent Items", vec![]),
            listed("Mail Sent", vec![NameAttribute::Sent]),
            listed("Trash", vec![]),
            listed("[Gmail]", vec![NameAttribute::NoSelect]),
            listed("Work/Travel", vec![]),
            listed(
                "Junk",
                vec![NameAttribute::Extension("\\HasNoChildren".into())],
            ),
        ];
        let folders = folders(list).mailboxes;
        let roles: Vec<_> = folders
            .iter()
            .map(|f| (f.remote_id.as_str(), f.name.as_str(), f.role))
            .collect();
        assert_eq!(
            roles,
            [
                ("INBOX", "Inbox", Some(FolderRole::Inbox)),
                ("Archive", "Archive", Some(FolderRole::Archive)),
                // The server named "Mail Sent" as \Sent, so "Sent Items" is a plain Folder.
                ("Sent Items", "Sent Items", None),
                ("Mail Sent", "Mail Sent", Some(FolderRole::Sent)),
                ("Trash", "Trash", Some(FolderRole::Trash)),
                ("Work/Travel", "Travel", None),
                ("Junk", "Junk", Some(FolderRole::Spam)),
            ]
        );
    }

    #[test]
    fn only_gmail_puts_mail_in_its_sent_and_drafts() {
        let list = || {
            vec![
                listed("INBOX", vec![]),
                listed("[Gmail]/Sent Mail", vec![NameAttribute::Sent]),
                listed("[Gmail]/Drafts", vec![NameAttribute::Drafts]),
                listed("[Gmail]/Trash", vec![NameAttribute::Trash]),
                listed("Travel", vec![]),
            ]
        };
        let closed = |folders: Vec<RemoteFolder>| -> Vec<String> {
            let mut closed = Vec::new();
            for folder in folders {
                let add_mail = folder.rights.add_mail;
                assert_eq!(
                    folder.rights,
                    FolderRights {
                        add_mail,
                        ..FolderRights::all()
                    }
                );
                if !add_mail {
                    closed.push(folder.name);
                }
            }
            closed
        };
        assert_eq!(
            closed(gmail_folders(list()).mailboxes),
            ["Sent Mail", "Drafts"]
        );
        assert_eq!(
            closed(folders(list()).mailboxes),
            [""; 0],
            "any other server"
        );
    }

    /// Yandex: SPECIAL-USE on Sent and Spam, none on its archive, the names in modified
    /// UTF-7. The archive gets its role from the decoded name.
    #[test]
    fn a_localized_name_gives_a_role_only_the_server_did_not() {
        let list = vec![
            listed("INBOX", vec![]),
            listed(
                "&BB4EQgQ,BEAEMAQyBDsENQQ9BD0ESwQ1-",
                vec![NameAttribute::Sent],
            ),
            listed("&BCEEPwQwBDw-", vec![NameAttribute::Junk]),
            listed("&BBAEQARFBDgEMg-", vec![]),
        ];
        let roles: Vec<_> = folders(list)
            .mailboxes
            .into_iter()
            .map(|f| (f.name, f.role))
            .collect();
        assert_eq!(
            roles,
            [
                ("Inbox".into(), Some(FolderRole::Inbox)),
                ("Отправленные".into(), Some(FolderRole::Sent)),
                ("Спам".into(), Some(FolderRole::Spam)),
                ("Архив".into(), Some(FolderRole::Archive)),
            ]
        );

        // The same server with an Archive mark elsewhere: "Архив" stays a plain folder.
        let list = vec![
            listed("INBOX", vec![]),
            listed("Archive", vec![NameAttribute::Archive]),
            listed("&BBAEQARFBDgEMg-", vec![]),
        ];
        let roles: Vec<_> = folders(list)
            .mailboxes
            .into_iter()
            .map(|f| f.role)
            .collect();
        assert_eq!(
            roles,
            [Some(FolderRole::Inbox), Some(FolderRole::Archive), None]
        );

        // Under INBOX (Courier, Cyrus) a name counts; inside a person's own folder it does not.
        let dotted = |path: &str| Listed {
            path: path.into(),
            delimiter: Some(".".into()),
            attributes: vec![],
        };
        let list = vec![
            dotted("INBOX"),
            dotted("INBOX.Work.Archiv"),
            dotted("INBOX.Gesendet"),
            dotted("INBOX.Archiv"),
        ];
        let roles: Vec<_> = folders(list)
            .mailboxes
            .into_iter()
            .map(|f| (f.remote_id, f.role))
            .collect();
        assert_eq!(
            roles,
            [
                ("INBOX".to_owned(), Some(FolderRole::Inbox)),
                ("INBOX.Work.Archiv".to_owned(), None),
                ("INBOX.Gesendet".to_owned(), Some(FolderRole::Sent)),
                ("INBOX.Archiv".to_owned(), Some(FolderRole::Archive)),
            ]
        );
    }

    #[test]
    fn survives_garbage_names() {
        for input in crate::fuzz::inputs(b"&-,+/AZaz09 \xc3\xa9", 5000) {
            let _ = decode_utf7(&String::from_utf8_lossy(&input));
        }
    }

    #[test]
    fn encodes_what_it_decodes() {
        for (name, path) in [
            ("Clients & Co", "Clients &- Co"),
            ("Entwürfe", "Entw&APw-rfe"),
            ("日本語 2026", "&ZeVnLIqe- 2026"),
            ("🚀", "&2D3egA-"),
            ("a\tb", "a&AAk-b"),
            ("ÿÿÿ", "&AP8A,wD,-"),
        ] {
            assert_eq!(encode_utf7(name), path);
            assert_eq!(decode_utf7(path).as_deref(), Some(name));
        }
    }

    #[test]
    fn decodes_modified_utf7() {
        assert_eq!(decode_utf7("Entw&APw-rfe").as_deref(), Some("Entwürfe"));
        assert_eq!(decode_utf7("&ZeVnLIqe-").as_deref(), Some("日本語"));
        assert_eq!(decode_utf7("Tom &- Jerry").as_deref(), Some("Tom & Jerry"));
        assert_eq!(decode_utf7("bad &AP"), None);
    }
    fn of(paths: &[(&str, &str, &str)]) -> Tree {
        let list = paths.iter().map(|(path, delimiter, attribute)| Listed {
            path: (*path).into(),
            delimiter: (!delimiter.is_empty()).then(|| (*delimiter).into()),
            attributes: match *attribute {
                "" => vec![],
                "\\Noselect" => vec![NameAttribute::NoSelect],
                "\\Trash" => vec![NameAttribute::Trash],
                "\\Sent" => vec![NameAttribute::Sent],
                other => vec![NameAttribute::Extension(other.to_owned().into())],
            },
        });
        folders(list.collect())
    }

    /// `path of the names < id`, and `*` for a row without mail.
    fn drawn(tree: &Tree) -> Vec<String> {
        let paths = tree.paths();
        let rows = tree.mailboxes.iter().chain(&tree.no_mail);
        rows.map(|f| {
            let mark = if f.holds_mail { "" } else { "*" };
            format!("{mark}{}", paths[f.remote_id.as_str()])
        })
        .collect()
    }

    #[test]
    fn a_folder_is_inside_its_parent() {
        let tree = of(&[
            ("INBOX", ".", ""),
            ("INBOX.Projects", ".", ""),
            ("INBOX.Projects.Alpha", ".", ""),
            ("INBOX.Projects.a/b", ".", ""),
            ("Flat.Name", "", ""),
            ("Home/2026", "/", ""),
            ("Home", "/", ""),
            ("Work/2026", "/", ""),
            ("Work", "/", "\\Noselect"),
            ("Empty", "/", "\\Noselect"),
            ("Empty/Too", "/", "\\Noselect"),
            ("One/Two/Three", "/", ""),
            ("One/Two/Four", "/", ""),
            ("Gone", "/", "\\NonExistent"),
            ("Gone/Kept", "/", ""),
        ]);
        assert_eq!(
            drawn(&tree),
            [
                "Inbox",
                "Inbox/Projects",
                "Inbox/Projects/Alpha",
                "Inbox/Projects/a/b",
                "Flat.Name",
                "Home/2026",
                "Home",
                "Work/2026",
                "One/Two/Three",
                "One/Two/Four",
                "Gone/Kept",
                "*Work",
                "*One/Two",
                "*One",
                "*Gone",
            ]
        );
        // The ids of the mailboxes are their paths, as before.
        assert_eq!(tree.mailboxes[2].remote_id, "INBOX.Projects.Alpha");
        assert_eq!(tree.mailboxes[5].parent.as_deref(), Some("Home"));
    }

    #[test]
    fn special_folders_keep_their_row_and_what_is_inside_them() {
        let tree = of(&[
            ("INBOX", ".", ""),
            ("INBOX.Trash", ".", "\\Trash"),
            ("INBOX.Trash.Old", ".", ""),
            ("Mail", ".", "\\Noselect"),
            ("Mail.Sent", ".", "\\Sent"),
            ("Mail.Sent.2025", ".", ""),
        ]);
        let of = |id: &str| tree.mailboxes.iter().find(|f| f.remote_id == id).unwrap();
        assert_eq!(of("INBOX.Trash").role, Some(FolderRole::Trash));
        assert_eq!(of("INBOX.Trash.Old").parent.as_deref(), Some("INBOX.Trash"));
        assert_eq!(of("Mail.Sent").parent, None);
        assert_eq!(of("Mail.Sent.2025").parent.as_deref(), Some("Mail.Sent"));
        assert_eq!(tree.no_mail, [], "Mail has nothing to open");
    }

    #[test]
    fn inbox_is_one_mailbox_in_any_letter_case() {
        let tree = of(&[
            ("Inbox", ".", ""),
            ("INBOX", ".", ""),
            ("inbox.Travel", ".", ""),
            ("INBOXES", ".", ""),
            ("INBOXES.One", ".", ""),
        ]);
        let ids: Vec<_> = tree
            .mailboxes
            .iter()
            .map(|f| (&*f.remote_id, f.parent.as_deref()))
            .collect();
        assert_eq!(
            ids,
            [
                ("Inbox", None),
                ("inbox.Travel", Some("Inbox")),
                ("INBOXES", None),
                ("INBOXES.One", Some("INBOXES")),
            ]
        );
        // Without an Inbox in the list, what is inside it is at the top.
        let tree = of(&[("INBOX.Travel", ".", ""), ("INBOX", ".", "\\Noselect")]);
        assert_eq!(drawn(&tree), ["Travel"]);
    }

    #[test]
    fn each_level_is_decoded_alone() {
        // "&AOk-" is é, "&" alone and a base64 text that ends in the next level are broken.
        let tree = of(&[
            ("&AOk-t&AOk-/&AMk-cole", "/", ""),
            ("R&D/&AO/k-", "/", ""),
            // "/" is in no base64 text of modified UTF-7, but "," is, and a server can use it.
            ("&U,BTFw-", ",", ""),
        ]);
        assert_eq!(
            drawn(&tree),
            [
                "\u{e9}t\u{e9}/\u{c9}cole",
                "R&D/&AO/k-",
                "&U/BTFw-",
                "*\u{e9}t\u{e9}",
                "*R&D/&AO",
                "*R&D",
                "*&U",
            ]
        );
    }

    #[test]
    fn a_hostile_list_ends() {
        let deep = vec!["x"; 5000].join("/");
        let tree = of(&[(&deep, "/", "")]);
        assert_eq!(tree.no_mail.len(), MAX_LEVELS);
        assert_eq!(tree.mailboxes[0].name.len(), 2 * (5000 - MAX_LEVELS) - 1);
        assert_eq!(tree.paths().len(), MAX_LEVELS + 1);

        for path in [
            "", "/", "//", "/a", "a/", "a//b", "//a//b//", "INBOX/", "/INBOX",
        ] {
            for attribute in ["", "\\Noselect"] {
                let tree = of(&[(path, "/", attribute), (path, "/", ""), ("a", "/", "")]);
                assert!(tree.paths().len() < 6, "{path}");
                let rows = tree.mailboxes.iter().chain(&tree.no_mail);
                let names: Vec<_> = rows.map(|f| &f.name).collect();
                assert!(
                    path.is_empty() || names.iter().all(|n| !n.is_empty()),
                    "{path}"
                );
            }
        }
        // A name that looks like the id of a row without mail is not listed.
        assert_eq!(of(&[("\u{1}Work", "/", "")]).mailboxes, []);
    }

    #[test]
    fn an_archive_counts_only_at_the_top() {
        assert!(of(&[("INBOX", ".", ""), ("INBOX.Archive", ".", "")]).has_archive);
        assert!(of(&[("archive", "/", "")]).has_archive);
        assert!(!of(&[("Work/Archive", "/", ""), ("Work", "/", "")]).has_archive);
        assert!(!of(&[("Work/Archive", "/", "")]).has_archive);
        assert!(!of(&[("Archive", "/", "\\Noselect"), ("Archive/1", "/", "")]).has_archive);
        assert!(of(&[("Old/Mail", "/", "")]).no_mail[0].name == "Old");
    }

    #[test]
    fn a_label_of_gmail_is_inside_a_label_that_exists() {
        let tree = gmail_folders(vec![
            listed("INBOX", vec![]),
            listed("[Gmail]", vec![NameAttribute::NoSelect]),
            listed("[Gmail]/Trash", vec![NameAttribute::Trash]),
            listed("Work", vec![]),
            listed("Work/Travel", vec![]),
            listed("Lost/Child", vec![]),
        ]);
        let rows: Vec<_> = tree
            .mailboxes
            .iter()
            .map(|f| (&*f.remote_id, &*f.name, f.parent.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("INBOX", "Inbox", None),
                ("[Gmail]/Trash", "Trash", None),
                ("Work", "Work", None),
                ("Work/Travel", "Travel", Some("Work")),
                ("Lost/Child", "Lost/Child", None),
            ]
        );
        assert_eq!(tree.no_mail, []);
    }
}
