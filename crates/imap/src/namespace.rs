//! The namespaces of a server (RFC 2342): which mailboxes are the person's own, and which ones
//! belong to a team or to another person.
//!
//! `imap-proto` has no NAMESPACE, so the answer line is read here. It is read as a mailbox name of
//! LIST is, because the prefixes are compared with those names.

use hyperbox_core::contract::source::RemoteFolder;
use imap_proto::core::{nil, string_utf8};

use crate::session::unquote;

/// The default has no namespace: the server does not tell whose its mailboxes are.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Namespaces {
    personal: Vec<Namespace>,
    /// The namespaces of other users and the shared ones.
    others: Vec<Namespace>,
}

#[derive(Debug, PartialEq, Eq)]
struct Namespace {
    prefix: String,
    delimiter: Option<String>,
}

impl Namespaces {
    /// Reads `* NAMESPACE <personal> <other users> <shared>`. `None` for another line, and for
    /// one that does not follow the grammar.
    pub(crate) fn parse(line: &[u8]) -> Option<Self> {
        let (start, classes) = line.split_at_checked(b"* NAMESPACE ".len())?;
        if !start.eq_ignore_ascii_case(b"* NAMESPACE ") {
            return None;
        }
        let mut reader = Reader(classes);
        let personal = reader.class()?;
        let mut others = reader.class()?;
        others.extend(reader.class()?);
        Some(Self { personal, others })
    }

    /// The prefix of the person's own mailboxes, and the delimiter there or at `parent`.
    pub(crate) fn home(&self, parent: Option<&str>) -> (String, Option<String>) {
        let own = self.personal.first();
        let holding = self.personal.iter().chain(&self.others);
        let holding = holding.filter(|n| parent.is_some_and(|path| n.holds(path)));
        let here = holding.max_by_key(|n| n.prefix.len()).or(own);
        (
            own.map(|n| n.prefix.clone()).unwrap_or_default(),
            here.and_then(|n| n.delimiter.clone())
                .filter(|d| !d.is_empty()),
        )
    }

    /// Whether `folder` is the person's own. One namespace can be inside another (`Shared/` in
    /// the personal ``, or the personal `INBOX.` in the shared ``), so the longest prefix
    /// decides. A mailbox in no namespace is the person's own when it has a role. INBOX always
    /// is, and so is each mailbox of a server without namespaces.
    pub(crate) fn own(&self, folder: &RemoteFolder) -> bool {
        let depth = |namespaces: &[Namespace]| {
            let holding = namespaces.iter().filter(|n| n.holds(&folder.remote_id));
            holding.map(|n| n.prefix.len()).max()
        };
        match (depth(&self.personal), depth(&self.others)) {
            _ if folder.remote_id.eq_ignore_ascii_case("INBOX") => true,
            (None, None) => folder.role.is_some() || *self == Self::default(),
            (own, other) => own >= other,
        }
    }
}

impl Namespace {
    /// `Shared/` holds `Shared/Team`, and also `Shared`.
    fn holds(&self, path: &str) -> bool {
        let delimiter = self.delimiter.as_deref().unwrap_or_default();
        path.starts_with(&self.prefix) || self.prefix.strip_suffix(delimiter) == Some(path)
    }
}

/// The part of the line that is not read yet.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    /// `NIL`, or the namespaces of one kind in parentheses.
    fn class(&mut self) -> Option<Vec<Namespace>> {
        let mut namespaces = Vec::new();
        if self.nil() {
            return Some(namespaces);
        }
        self.take(b'(').then_some(())?;
        while !self.take(b')') {
            namespaces.push(self.namespace()?);
        }
        Some(namespaces)
    }

    /// `("<prefix>" "<delimiter>" <extensions>)`. The delimiter can be `NIL`.
    fn namespace(&mut self) -> Option<Namespace> {
        self.take(b'(').then_some(())?;
        let prefix = self.string()?;
        let delimiter = if self.nil() {
            None
        } else {
            Some(self.string()?)
        };
        // The extensions are strings and lists of strings.
        let mut open = 1;
        while open > 0 {
            if self.take(b'(') {
                open += 1;
            } else if self.take(b')') {
                open -= 1;
            } else {
                self.string()?;
            }
        }
        Some(Namespace { prefix, delimiter })
    }

    fn take(&mut self, byte: u8) -> bool {
        let rest = self.0.trim_ascii_start().strip_prefix(&[byte]);
        self.0 = rest.unwrap_or(self.0);
        rest.is_some()
    }

    fn nil(&mut self) -> bool {
        let read = nil(self.0.trim_ascii_start());
        self.0 = read.as_ref().map_or(self.0, |(rest, _)| rest);
        read.is_ok()
    }

    fn string(&mut self) -> Option<String> {
        let (rest, text) = string_utf8(self.0.trim_ascii_start()).ok()?;
        self.0 = rest;
        Some(unquote(&text))
    }
}

#[cfg(test)]
mod tests {
    use hyperbox_core::contract::model::FolderRole;

    use super::*;

    fn parse(classes: &str) -> Option<Namespaces> {
        Namespaces::parse(format!("* NAMESPACE {classes}\r\n").as_bytes())
    }

    /// Which of `paths` are not the person's own, by the answer `classes`.
    fn of_others<'a>(classes: &str, paths: &[&'a str]) -> Vec<&'a str> {
        let namespaces = parse(classes).unwrap();
        let folder = |path: &str| RemoteFolder::new(path, path, None);
        let others = paths.iter().filter(|p| !namespaces.own(&folder(p)));
        others.copied().collect()
    }

    #[test]
    fn the_longest_prefix_decides() {
        for (server, classes, paths, others) in [
            (
                "Dovecot",
                r#"(("" "/")) (("Other/" "/")) (("Shared/" "/"))"#,
                &[
                    "INBOX",
                    "Work",
                    "Work/Shared/x",
                    "SharedStuff",
                    "Other/ann/Work",
                    "Shared/Team",
                ][..],
                &["Other/ann/Work", "Shared/Team"][..],
            ),
            (
                "Cyrus",
                r#"(("INBOX." ".")) (("user." ".")) (("" "."))"#,
                &["INBOX", "INBOX.Work", "user.ann", "team", "team.INBOX.x"],
                &["user.ann", "team", "team.INBOX.x"],
            ),
            (
                "Courier",
                r##"(("INBOX." ".")) NIL (("#shared." ".")("shared." "."))"##,
                &["INBOX", "INBOX.Work", "shared.team", "#shared.ann.x"],
                &["shared.team", "#shared.ann.x"],
            ),
            (
                "UW",
                r##"(("" "/")("#mh/" "/")) (("~" "/")) (("#shared/" "/")("#ftp/" "/")("#news." "."))"##,
                &["INBOX", "work", "#mh/work", "~ann/work", "#news.comp"],
                &["~ann/work", "#news.comp"],
            ),
            (
                "one namespace",
                r#"(("" "/")) NIL NIL"#,
                &["INBOX", "Shared/Team"],
                &[],
            ),
            (
                "INBOX outside the personal namespace",
                r#"(("mail/" "/")) NIL (("" "/"))"#,
                &["INBOX", "inbox", "mail/Work", "Team"],
                &["Team"],
            ),
            (
                "the same prefix",
                r#"(("" "/")) NIL (("" "/"))"#,
                &["INBOX", "Work"],
                &[],
            ),
        ] {
            assert_eq!(of_others(classes, paths), others, "{server}");
        }
    }

    #[test]
    fn a_prefix_names_its_own_folder_too() {
        let classes = r#"(("" "/")) NIL (("Shared/" "/"))"#;
        assert_eq!(of_others(classes, &["Shared", "Share"]), ["Shared"]);
        let without_delimiter = r#"(("" NIL)) NIL (("Shared" NIL))"#;
        assert_eq!(
            of_others(without_delimiter, &["Shared", "Share"]),
            ["Shared"]
        );
    }

    #[test]
    fn a_mailbox_in_no_namespace_is_own_by_its_role() {
        let namespaces = parse(r#"(("INBOX." ".")) NIL (("shared." "."))"#).unwrap();
        let folder = |role| RemoteFolder::new("Sent", "Sent", role);
        assert!(namespaces.own(&folder(Some(FolderRole::Sent))));
        assert!(!namespaces.own(&folder(None)));
        assert!(Namespaces::default().own(&folder(None)));
    }

    #[test]
    fn a_role_does_not_make_a_shared_mailbox_an_own_one() {
        let namespaces = parse(r#"(("" "/")) (("Other/" "/")) NIL"#).unwrap();
        let sent_of_ann = RemoteFolder::new("Other/ann/Sent", "Sent", Some(FolderRole::Sent));
        assert!(!namespaces.own(&sent_of_ann));
    }

    #[test]
    fn reads_each_form_of_the_answer() {
        let expected = parse(r#"(("" "/")) NIL (("Team \"A\"/" "/")("B/" NIL))"#).unwrap();
        assert_eq!(expected.others[0].prefix, r#"Team "A"/"#);
        for same in [
            // No space between the groups, more spaces, another case of NIL.
            r#"(("" "/"))NIL(("Team \"A\"/" "/")("B/" NIL))"#,
            r#"( ( ""  "/" ) )  nil  ( ("Team \"A\"/" "/") ("B/" nil) ) "#,
            // Literals.
            "((\"\" \"/\")) NIL (({9}\r\nTeam \"A\"/ \"/\")({2}\r\nB/ NIL))",
            // Extensions (RFC 2342 5).
            r#"(("" "/" "X-PARAM" ("FLAG1" "FLAG2"))) NIL (("Team \"A\"/" "/" "X" (")" "(") "Y" ()) ("B/" NIL))"#,
        ] {
            assert_eq!(parse(same).as_ref(), Some(&expected), "{same}");
        }
        assert!(Namespaces::parse(b"* namespace nil NIL Nil\r\n") == Some(Namespaces::default()));
    }

    #[test]
    fn a_line_with_another_form_gives_none() {
        for line in [
            "",
            "* ",
            "* NAMESPACE",
            "* NAMESPACE \r\n",
            "* NAMESPACES NIL NIL NIL\r\n",
            "* LIST () \"/\" INBOX\r\n",
            "* NAMESPACE NIL NIL\r\n",
            "* NAMESPACE NIL NIL NI\r\n",
            "* NAMESPACE ((\"\" \"/\")) NIL ((\"Shared/\"\r\n",
            "* NAMESPACE ((\"\" \"/\")) NIL ((\"Shared/\" \"/\"\r\n",
            "* NAMESPACE ((\"\" \"/\")) NIL ((\"Shared/\" \"/\")\r\n",
            "* NAMESPACE ((\"\" /)) NIL NIL\r\n",
            "* NAMESPACE (NIL) NIL NIL\r\n",
            "* NAMESPACE ((NIL \"/\")) NIL NIL\r\n",
            "* NAMESPACE (({99}\r\nShared/ \"/\")) NIL NIL\r\n",
            "* NAMESPACE (({99999999999999999999}\r\nx \"/\")) NIL NIL\r\n",
        ] {
            assert_eq!(Namespaces::parse(line.as_bytes()), None, "{line:?}");
        }
    }

    #[test]
    fn survives_garbage_from_the_server() {
        for input in crate::fuzz::inputs(b"(())\"\"\\/ NILnil{12}\r\n\xc3\xa9", 5000) {
            let _ = Namespaces::parse(&[b"* NAMESPACE ", &input[..]].concat());
            // A good start, so that more of the inputs reach the end of the grammar.
            let line = [b"* NAMESPACE ((\"\" \"/\" ", &input[..], b")) NIL NIL"].concat();
            let _ = Namespaces::parse(&line);
        }
    }
}
