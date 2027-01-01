//! Finds the sign-in code of a mail ("Your verification code is 123456").
//!
//! Fixed rules and no network. A wrong code is worse than no code, so a mail must first say that
//! it carries a code that proves who the reader is; only then the numbers in it are scored by
//! where they are, and the best one counts only when it clearly beats the others.

mod lines;
mod words;

use std::cmp::Reverse;

use hyperbox_core::contract::model::MessageBody;

use lines::Line;
use words::{after_code, before_code, has, has_code_word, names_other_code, names_sign_in_code};

/// A candidate needs this score: a code in the best position in a mail that also says something
/// that only sign-in mail says.
const THRESHOLD: i32 = 7;

/// The best candidate needs this much more than the next one.
const LEAD: i32 = 2;

/// The one code in this mail that the reader types to sign in or to confirm who they are, ready
/// to paste: digits without their spaces, letters with their hyphen. `None` when the mail has no
/// such code, or when two numbers are equally likely.
pub fn verification_code(subject: &str, body: &MessageBody) -> Option<String> {
    let subject = Line::new(subject);
    if is_reply(&subject) {
        return None;
    }
    let mut lines = vec![subject];
    lines.extend(lines::read(body));
    let near = Near::new(&lines);
    let base = mail_score(&lines, &near)?;
    let mut found = Candidates::default();
    for (n, line) in lines.iter().enumerate() {
        if n > 0 && alone(line, &near, n, &mut found) {
            continue;
        }
        if near.code[n] {
            in_sentence(line, near.sign_in[n], &mut found);
        }
    }
    let (code, score) = found.best()?;
    (score + base >= THRESHOLD).then_some(code)
}

fn is_reply(subject: &Line) -> bool {
    let start = subject.text.split(':').next().unwrap_or_default();
    subject.text.contains(':')
        && ["re", "aw", "sv", "ref"]
            .iter()
            .any(|word| start.trim().eq_ignore_ascii_case(word))
}

/// Which lines speak of a code.
struct Near {
    /// The line names a sign-in code.
    sign_in: Vec<bool>,
    /// The line speaks of a code of any kind that is not a known other one (a discount code).
    code: Vec<bool>,
}

impl Near {
    fn new(lines: &[Line]) -> Self {
        let (code, sign_in) = lines
            .iter()
            .map(|line| {
                let words = line.words();
                let code = has_code_word(&words) && !names_other_code(&words);
                (code, code && names_sign_in_code(&words))
            })
            .unzip();
        Self { sign_in, code }
    }
}

/// How much the whole mail reads as sign-in mail. `None` for a mail that has no sign-in code,
/// which is most mail: it leaves at the first check, before the lists of phrases.
fn mail_score(lines: &[Line], near: &Near) -> Option<i32> {
    if !near.code.contains(&true) {
        return None;
    }
    let any = |list: &[&str]| lines.iter().any(|line| has(&line.folded, list));
    let named = near.sign_in.contains(&true);
    let auth = any(words::SIGN_IN);
    if !named && !auth {
        return None;
    }
    let safe = lines.iter().any(words::warns);
    if !named && !safe {
        return None;
    }
    let mut score = 0;
    if safe {
        score += 2;
    }
    if near.sign_in[0] {
        score += 2;
    }
    if auth {
        score += 1;
    }
    let offers: usize = lines
        .iter()
        .flat_map(|line| words::OFFER.iter().map(|w| line.folded.matches(w).count()))
        .sum();
    if offers >= 2 || (offers > 0 && !named) {
        score -= 4;
    }
    if any(words::OTHER_LOCK) {
        score -= 6;
    }
    Some(score)
}

/// The candidates and their scores. A code found twice is more likely.
#[derive(Default)]
struct Candidates(Vec<(String, i32)>);

impl Candidates {
    fn add(&mut self, code: String, score: i32) {
        match self.0.iter_mut().find(|(known, _)| *known == code) {
            Some((_, best)) => *best = score.max(*best) + 1,
            None => self.0.push((code, score)),
        }
    }

    /// The best candidate, when no other one comes close.
    fn best(mut self) -> Option<(String, i32)> {
        self.0.sort_by_key(|(_, score)| Reverse(*score));
        let mut best = self.0.into_iter();
        let first = best.next()?;
        let clear = best
            .next()
            .is_none_or(|(_, second)| first.1 - second >= LEAD);
        clear.then_some(first)
    }
}

/// A line that is only a code, close to a line that speaks of one.
fn alone(line: &Line, near: &Near, n: usize, found: &mut Candidates) -> bool {
    let text = line
        .text
        .trim_matches(|c: char| c.is_whitespace() || "\"'“”‘’*[]().:「」【】".contains(c));
    let Some(token) = token_at(text, 0).filter(|token| token.end == text.len()) else {
        return false;
    };
    let above = (1..=6).find(|k| n >= *k && near.code[n - k]);
    let below = (1..=3).find(|k| near.code.get(n + k) == Some(&true));
    let distance = match (above, below) {
        (Some(up), Some(down)) => up.min(down + 1),
        (Some(up), None) => up,
        (None, Some(down)) => down + 1,
        (None, None) => return false,
    };
    let until = near.sign_in.len().min(n + 3);
    let named = near.sign_in[n.saturating_sub(3)..until].contains(&true);
    let distance = i32::try_from(distance).unwrap_or(i32::MAX);
    let score = 6 - distance / 2 + i32::from(named) - unlikely(&token.code);
    found.add(token.code, score);
    true
}

/// The candidates inside a line that speaks of a code.
fn in_sentence(line: &Line, sign_in: bool, found: &mut Candidates) {
    let text = &line.text;
    let bonus = i32::from(sign_in);
    let mut at = 0;
    while let Some(start) = next_run(text, at) {
        let Some(token) = token_at(text, start).filter(|_| may_start(text, start)) else {
            at = run_end(text, start);
            continue;
        };
        at = token.end;
        let (before, after) = (&text[..start], &text[token.end..]);
        if words::measures(after) || words::other_number(before) {
            continue;
        }
        let score = if before_code(before) {
            5 + bonus
        } else if after_code(after) {
            6
        } else {
            2 + bonus - unlikely(&token.code)
        };
        found.add(token.code, score);
    }
}

/// What a code loses for looking like a name ("Auth0") or a ticket ("ABC-1234"), where the
/// sentence does not say that it is the code.
fn unlikely(code: &str) -> i32 {
    let name = code.bytes().any(|b| b.is_ascii_lowercase());
    let ticket = code.split_once('-').is_some_and(|(key, number)| {
        key.bytes().all(|b| b.is_ascii_alphabetic()) && number.bytes().all(|b| b.is_ascii_digit())
    });
    if name || ticket { 3 } else { 0 }
}

/// A code-shaped piece of text.
struct Token {
    code: String,
    /// The byte after it in the text.
    end: usize,
}

/// The start of the next ASCII letter or digit from `at`. Other letters do not count: Chinese and
/// Japanese write no space before a code.
fn next_run(text: &str, at: usize) -> Option<usize> {
    text[at..]
        .bytes()
        .position(|b| b.is_ascii_alphanumeric())
        .map(|i| at + i)
}

fn run_end(text: &str, start: usize) -> usize {
    text[start..]
        .bytes()
        .position(|b| !b.is_ascii_alphanumeric())
        .map_or(text.len(), |i| start + i)
}

/// Not in the middle of an address, an amount, a time or a longer id.
fn may_start(text: &str, start: usize) -> bool {
    let mut before = text[..start].chars().rev();
    match before.next() {
        Some('.' | '/' | '@' | '#' | '$' | '€' | '£' | '₹' | '+' | '=' | '&' | '%' | '-' | '_') => {
            false
        }
        Some(':') => !before.next().is_some_and(|c| c.is_ascii_digit()),
        // The second part of a phone or card number.
        Some(' ') => {
            !(text.as_bytes()[start].is_ascii_digit() && ends_in_digits(&text[..start - 1]))
        }
        _ => true,
    }
}

fn ends_in_digits(text: &str) -> bool {
    let digits = text.bytes().rev().take_while(u8::is_ascii_digit).count();
    digits >= 3
}

/// The code that starts at `start`, which is the start of a run of letters and digits.
fn token_at(text: &str, start: usize) -> Option<Token> {
    let first = start..run_end(text, start);
    if first.is_empty() {
        return None;
    }
    // `G-123456`: the letter is the sender's mark, and the reader types the digits.
    if first.len() == 1 && text.as_bytes()[start].is_ascii_uppercase() {
        let digits = start + 2;
        if text[first.end..].starts_with('-') && next_run(text, digits) == Some(digits) {
            return token_at(text, digits)
                .filter(|token| token.code.bytes().all(|b| b.is_ascii_digit()));
        }
    }
    let token = grouped(text, first.clone()).or_else(|| {
        let run = &text[first.clone()];
        single(run).then(|| Token {
            code: run.to_string(),
            end: first.end,
        })
    })?;
    may_end(text, &token).then_some(token)
}

/// `123 456`, `12-34-56`, `1 2 3 4`, `AB12-CD34`.
fn grouped(text: &str, first: std::ops::Range<usize>) -> Option<Token> {
    let separator = *text.as_bytes().get(first.end)?;
    if separator != b' ' && separator != b'-' {
        return None;
    }
    let mut groups = vec![&text[first.clone()]];
    let mut end = first.end;
    while text.as_bytes().get(end) == Some(&separator) {
        let next = run_end(text, end + 1);
        let group = text.get(end + 1..next).unwrap_or_default();
        let same_kind = separator == b'-' || group.bytes().all(|b| b.is_ascii_digit());
        if group.is_empty() || !same_kind {
            break;
        }
        groups.push(group);
        end = next;
    }
    let digits = groups.concat().bytes().all(|b| b.is_ascii_digit());
    let lengths: Vec<usize> = groups.iter().map(|group| group.len()).collect();
    if digits {
        let known = matches!(lengths[..], [3, 3] | [4, 4] | [2, 2, 2] | [2, 2, 2, 2])
            || ((4..=8).contains(&lengths.len()) && lengths.iter().all(|len| *len == 1));
        return known.then(|| Token {
            code: groups.concat(),
            end,
        });
    }
    let upper = groups.iter().all(|group| {
        group
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
    });
    let known = separator == b'-'
        && matches!(lengths[..], [a, b] if (3..=5).contains(&a) && (3..=5).contains(&b));
    (known && upper).then(|| Token {
        code: groups.join("-"),
        end,
    })
}

/// 4 to 8 digits that are not a year, or letters and digits mixed. Not "15Min".
fn single(run: &str) -> bool {
    let digits = run.bytes().filter(u8::is_ascii_digit).count();
    if digits == run.len() {
        let year = run.len() == 4 && (run.starts_with("19") || run.starts_with("20"));
        return (4..=8).contains(&run.len()) && !year;
    }
    let upper = !run.bytes().any(|b| b.is_ascii_lowercase());
    let lengths = if upper { 4..=10 } else { 5..=8 };
    let amount = words::measures(run.trim_start_matches(|c: char| c.is_ascii_digit()));
    digits > 0 && lengths.contains(&run.len()) && !amount
}

/// Not the start of an address, an amount, a date or a longer id.
fn may_end(text: &str, token: &Token) -> bool {
    let mut after = text[token.end..].chars();
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    match after.next() {
        Some('/' | '@' | '%' | '=' | '_') => false,
        Some('.' | ',' | ':') => !digit(after.next()),
        Some('-') => !after.next().is_some_and(|c| c.is_ascii_alphanumeric()),
        // The first part of a phone or card number.
        Some(' ') if token.code.bytes().all(|b| b.is_ascii_digit()) => {
            after.by_ref().take(3).filter(char::is_ascii_digit).count() < 3
        }
        _ => true,
    }
}
