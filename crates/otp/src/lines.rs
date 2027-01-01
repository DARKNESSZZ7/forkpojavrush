//! The first lines of a mail as the reader sees them.

use hyperbox_core::contract::model::MessageBody;
use mail_parser::decoders::html::add_html_token;

/// A code is near the top. These limits also bound the work for one mail, whatever its size.
const MAX_LINES: usize = 120;
const MAX_LINE: usize = 600;
const MAX_TEXT: usize = 16 * 1024;
const MAX_SOURCE: usize = 256 * 1024;

/// One line with its white space joined.
pub struct Line {
    pub text: String,
    /// The words of `text` in lowercase without accents, each between spaces: " your code is ".
    pub folded: String,
}

impl Line {
    pub fn new(raw: &str) -> Self {
        let raw = &raw[..floor(raw, MAX_LINE)];
        let mut text = String::with_capacity(raw.len());
        for word in raw.split_whitespace() {
            let start = text.len();
            text.extend(word.chars().filter(|c| !invisible(*c)).map(plain_digit));
            if text.len() > start {
                text.push(' ');
            }
        }
        text.pop();
        let folded = fold(&text);
        Self { text, folded }
    }

    pub fn words(&self) -> Vec<&str> {
        self.folded.split_ascii_whitespace().collect()
    }
}

/// The visible lines of the HTML part, else of the text part.
pub fn read(body: &MessageBody) -> Vec<Line> {
    let source = match (&body.html, &body.text) {
        (Some(html), _) if !html.trim_start().is_empty() => visible_text(cut(html)),
        (_, Some(text)) => cut(text).to_string(),
        _ => return Vec::new(),
    };
    let lines = source
        .lines()
        .filter(|line| !line.trim_start().starts_with('>'))
        .map(Line::new)
        .filter(|line| !line.text.is_empty())
        .take(MAX_LINES);
    join_cells(lines)
}

fn cut(source: &str) -> &str {
    &source[..floor(source, MAX_SOURCE)]
}

/// The last character boundary of `text` that is not after `at`.
pub fn floor(text: &str, at: usize) -> usize {
    (0..=at.min(text.len()))
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0)
}

/// A code with each character in its own table cell is one line again.
fn join_cells(lines: impl Iterator<Item = Line>) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    let mut cells = 0;
    for line in lines {
        let one =
            matches!(line.text.as_bytes(), [b] if b.is_ascii_digit() || b.is_ascii_uppercase());
        if one {
            cells += 1;
        } else {
            join_last(&mut out, cells);
            cells = 0;
        }
        out.push(line);
    }
    join_last(&mut out, cells);
    out
}

fn join_last(lines: &mut Vec<Line>, cells: usize) {
    if (4..=8).contains(&cells) {
        let code: String = lines
            .drain(lines.len() - cells..)
            .map(|line| line.text)
            .collect();
        lines.push(Line::new(&code));
    }
}

/// The text of an HTML document, with a line break for each block and cell. Without the elements
/// that a mail hides, such as its preview text and decoys.
fn visible_text(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while !rest.is_empty() && out.len() < MAX_TEXT {
        let Some(tag) = rest.find('<') else {
            push_text(&mut out, rest);
            break;
        };
        push_text(&mut out, &rest[..tag]);
        rest = &rest[tag..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment.find("-->").map_or("", |i| &comment[i + 3..]);
            continue;
        }
        if !rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!') {
            out.push('<');
            rest = &rest[1..];
            continue;
        }
        let (inner, after) = rest[1..].split_once('>').unwrap_or((&rest[1..], ""));
        rest = after;
        let name = name(inner.trim_start_matches('/'));
        let opens = !inner.starts_with('/') && !inner.ends_with('/');
        let is = |names: &[&str]| names.iter().any(|n| name.eq_ignore_ascii_case(n));
        if opens && (is(&["head", "style", "script", "title", "blockquote"]) || hides(inner, name))
        {
            rest = after_element(rest, name);
            out.push('\n');
        } else if is(&[
            "br", "p", "div", "tr", "td", "th", "li", "table", "hr", "h1", "h2", "h3", "h4", "h5",
            "h6", "center", "section", "pre", "ul", "ol",
        ]) {
            out.push('\n');
        }
    }
    out
}

fn name(tag: &str) -> &str {
    let end = tag
        .bytes()
        .position(|b| !b.is_ascii_alphanumeric())
        .unwrap_or(tag.len());
    &tag[..end]
}

/// `style="display:none"`. Not `font-size:0`, which layout tables use around visible text.
fn hides(tag: &str, name: &str) -> bool {
    let void = ["br", "hr", "img", "input", "link", "meta", "col"];
    if void.iter().any(|n| name.eq_ignore_ascii_case(n)) {
        return false;
    }
    tag.match_indices(':').any(|(colon, _)| {
        let property = tag[..colon].trim_end().as_bytes();
        let value = tag[colon + 1..].trim_start().as_bytes();
        [("display", "none"), ("visibility", "hidden")]
            .iter()
            .any(|(wanted, hidden)| {
                let property = property
                    .len()
                    .checked_sub(wanted.len())
                    .map(|i| &property[i..]);
                property.is_some_and(|p| p.eq_ignore_ascii_case(wanted.as_bytes()))
                    && value
                        .get(..hidden.len())
                        .is_some_and(|v| v.eq_ignore_ascii_case(hidden.as_bytes()))
            })
    })
}

/// What follows the end tag of the element `name` that just opened.
fn after_element<'a>(html: &'a str, name: &str) -> &'a str {
    let mut depth = 1;
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        rest = &rest[i + 1..];
        let closing = rest.starts_with('/');
        let tag = rest.trim_start_matches('/');
        if !self::name(tag).eq_ignore_ascii_case(name) {
            continue;
        }
        if !closing {
            depth += 1;
            continue;
        }
        depth -= 1;
        if depth == 0 {
            return rest.split_once('>').map_or("", |(_, after)| after);
        }
    }
    ""
}

/// Appends the text between two tags. A line break in the source is only a space.
fn push_text(out: &mut String, text: &str) {
    let mut rest = text;
    while let Some(i) = rest.find(['&', '\n', '\r']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let reference = rest
            .bytes()
            .skip(1)
            .position(|b| !b.is_ascii_alphanumeric() && b != b'#')
            .map(|len| len + 1)
            .filter(|end| rest.starts_with('&') && *end > 1 && rest.as_bytes()[*end] == b';');
        let len = match reference {
            Some(end) => {
                add_html_token(out, &rest.as_bytes()[..=end], false);
                end + 1
            }
            None => {
                out.push(if rest.starts_with('&') { '&' } else { ' ' });
                1
            }
        };
        rest = &rest[len..];
    }
    out.push_str(rest);
}

/// Characters that take no space: padding, soft hyphens and direction marks.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}' | '\u{FEFF}'
    )
}

/// Arabic, Persian and full-width digits as ASCII ones, and every dash as a hyphen in a code.
fn plain_digit(c: char) -> char {
    let zero = match c {
        '٠'..='٩' => '٠',
        '۰'..='۹' => '۰',
        '０'..='９' => '０',
        '\u{2010}' | '\u{2011}' => return '-',
        _ => return c,
    };
    char::from_digit(c as u32 - zero as u32, 10).unwrap_or(c)
}

fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push(' ');
    for c in text.chars() {
        match c {
            c if c.is_ascii_alphanumeric() => out.push(c.to_ascii_lowercase()),
            '\'' | '’' | '‘' => {}
            '%' => out.push_str(if out.ends_with(' ') { "% " } else { " % " }),
            c if c.is_alphanumeric() || is_mark(c) => {
                out.extend(
                    c.to_lowercase()
                        .filter(|c| !is_mark(*c))
                        .map(without_accent),
                );
            }
            _ if out.ends_with(' ') => {}
            _ => out.push(' '),
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

/// A combining Latin or Arabic mark.
fn is_mark(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036F}' | '\u{0640}' | '\u{064B}'..='\u{065F}')
}

/// The base letter, so that the word lists need one spelling of each word.
fn without_accent(c: char) -> char {
    match c {
        c if c.is_ascii() => c,
        'à'..='å' | 'ā' | 'ă' | 'ą' | 'ạ'..='ặ' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'đ' | 'ď' => 'd',
        'è'..='ë' | 'ē' | 'ę' | 'ě' | 'ẹ'..='ệ' => 'e',
        'ğ' => 'g',
        'ì'..='ï' | 'ī' | 'ı' | 'ỉ' | 'ị' => 'i',
        'ł' => 'l',
        'ñ' | 'ń' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ő' | 'ơ' | 'ọ'..='ợ' => 'o',
        'ř' => 'r',
        'ś' | 'š' | 'ş' | 'ș' => 's',
        'ť' | 'ț' => 't',
        'ù'..='ü' | 'ū' | 'ů' | 'ű' | 'ư' | 'ụ'..='ự' => 'u',
        'ý' | 'ỳ'..='ỹ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        'أ' | 'إ' | 'آ' => 'ا',
        'ё' => 'е',
        _ => c,
    }
}
