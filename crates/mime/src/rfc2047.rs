//! Merges adjacent RFC 2047 encoded-words of the same charset in message and MIME part headers
//! before `mail-parser` decodes them.
//!
//! `mail-parser` decodes each encoded-word into a `String` on its own. Some mailers (such as
//! `.NET`'s `System.Net.Mail`) wrap UTF-8 `Q`- or `B`-encoded headers at byte boundaries rather
//! than character boundaries, splitting a multi-byte UTF-8 character across two adjacent
//! encoded-words (`...=CF?= =?utf-8?Q?=84...`). Decoding each word separately turns the split
//! character into U+FFFD replacement characters. Joining the raw decoded bytes of adjacent
//! same-charset encoded-words into one `B`-encoded word preserves every multi-byte character
//! across the boundary while keeping bodies, non-adjacent words, and differing charsets untouched.

use std::borrow::Cow;
use std::ops::Range;

use mail_parser::{HeaderValue, MessageParser};

/// Decodes RFC 2047 encoded-words in a header text value (such as a sender display name), using
/// the same adjacent-word merge and charset decoding as [`crate::parse`]. Plain text without `=?`
/// is returned borrowed without allocation, and malformed encoded-words stay safe without
/// panicking.
pub fn decode_encoded_words(text: &str) -> Cow<'_, str> {
    if !text.contains("=?") {
        return Cow::Borrowed(text);
    }
    let mut raw = Vec::with_capacity("Subject: ".len() + text.len() + 4);
    raw.extend_from_slice(b"Subject: ");
    for b in text.bytes() {
        raw.push(if matches!(b, b'\r' | b'\n') { b' ' } else { b });
    }
    raw.extend_from_slice(b"\r\n\r\n");
    let normalized = merge_encoded_words(&raw);
    let Some(message) = MessageParser::default().parse(&normalized) else {
        return Cow::Borrowed(text);
    };
    match message.header("Subject") {
        Some(HeaderValue::Text(decoded)) => Cow::Owned(decoded.as_ref().to_owned()),
        Some(HeaderValue::Empty) => Cow::Owned(String::new()),
        _ => Cow::Borrowed(text),
    }
}

/// Maximum MIME container nesting depth walked when collecting part and attached-message headers.
const MAX_MIME_DEPTH: usize = 32;

/// Returns `raw` with adjacent same-charset RFC 2047 encoded-words in the top-level header block,
/// every MIME part header block, and attached `message/rfc822` / `message/global` headers merged
/// into one `B`-encoded word. Borrows `raw` with no allocation when nothing needs merging.
pub(crate) fn merge_encoded_words(raw: &[u8]) -> Cow<'_, [u8]> {
    if find_encoded_start(raw).is_none() {
        return Cow::Borrowed(raw);
    }

    let mut out: Option<Vec<u8>> = None;
    let mut copied = 0;
    // DFS pre-order with children pushed in reverse visits every header block in strictly
    // increasing, non-overlapping byte order.
    let mut stack = vec![(0..raw.len(), false, 0usize)];

    while let Some((range, default_message, depth)) = stack.pop() {
        let (header_end, body_start) = split_header_and_body(raw, range.clone());
        if range.start < header_end {
            merge_block(raw, range.start, header_end, &mut out, &mut copied);
        }
        if body_start >= range.end
            || depth >= MAX_MIME_DEPTH
            || find_encoded_start(&raw[body_start..range.end]).is_none()
        {
            continue;
        }
        let header = &raw[range.start..header_end];
        match content_kind(header, default_message) {
            ContentKind::Multipart {
                boundary,
                is_digest,
            } => {
                let parts = split_multipart_parts(raw, body_start..range.end, &boundary);
                for child in parts.into_iter().rev() {
                    stack.push((child, is_digest, depth + 1));
                }
            }
            ContentKind::Message => {
                if !has_encoded_transfer(header) {
                    stack.push((body_start..range.end, false, depth + 1));
                }
            }
            ContentKind::Other => {}
        }
    }

    match out {
        Some(mut buf) => {
            buf.extend_from_slice(&raw[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(raw),
    }
}

// Each word starts with a fresh decoder. In ISO-2022-JP the reset at the end of
// one word and the shift at the start of the next produce U+FFFD if joined.
// Match the aliases and separators that mail-parser accepts.
fn needs_word_boundary(charset: &[u8]) -> bool {
    let starts_with = |name: &[u8]| {
        charset.len() >= name.len()
            && charset
                .iter()
                .zip(name)
                .all(|(&a, &b)| a.eq_ignore_ascii_case(&b) || (a == b'_' && b == b'-'))
    };
    let matches = |name: &[u8]| charset.len() == name.len() && starts_with(name);
    starts_with(b"iso-2022-")
        || matches(b"csiso2022jp")
        || matches(b"csiso2022kr")
        || matches(b"utf-7")
        || matches(b"csutf7")
        || matches(b"hz-gb-2312")
}

fn merge_block(
    raw: &[u8],
    block_start: usize,
    block_end: usize,
    out: &mut Option<Vec<u8>>,
    copied: &mut usize,
) {
    let header = &raw[block_start..block_end];
    let mut cursor = LineCursor::new();
    let mut i = 0;

    while let Some(rel) = find_encoded_start(&header[i..]) {
        let start = i + rel;
        let first = match cursor.parse_word(header, start) {
            WordResult::Word(w) => w,
            WordResult::NoCloseOnLine => {
                i = cursor.line_end;
                continue;
            }
            WordResult::Invalid => {
                i = start + 2;
                continue;
            }
        };
        let mut end = start + first.len;
        if needs_word_boundary(first.base_charset) {
            i = end;
            continue;
        }
        let mut combined = first.bytes;
        let mut merged = 1usize;

        loop {
            let ws = skip_fws(&header[end..]);
            let next_start = end + ws;
            let WordResult::Word(next) = cursor.parse_word(header, next_start) else {
                break;
            };
            if !next.base_charset.eq_ignore_ascii_case(first.base_charset) {
                break;
            }
            combined.extend_from_slice(&next.bytes);
            end = next_start + next.len;
            merged += 1;
        }

        if merged >= 2 {
            let abs_start = block_start + start;
            let abs_end = block_start + end;
            let buf = out.get_or_insert_with(|| Vec::with_capacity(raw.len()));
            buf.extend_from_slice(&raw[*copied..abs_start]);
            buf.extend_from_slice(b"=?");
            buf.extend_from_slice(first.charset);
            buf.extend_from_slice(b"?B?");
            encode_base64(&combined, buf);
            buf.extend_from_slice(b"?=");
            *copied = abs_end;
        }
        i = end;
    }
}

/// Returns `(header_end, body_start)` inside `range`. `header_end` is the offset of the blank
/// line ending the header block (or `range.end` when there is none); `body_start` is the first
/// byte after that blank line.
fn split_header_and_body(raw: &[u8], range: Range<usize>) -> (usize, usize) {
    let mut start = range.start;
    while start < range.end {
        let end = raw[start..range.end]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(range.end, |n| start + n + 1);
        let line = &raw[start..end];
        if line == b"\r\n" || line == b"\n" {
            return (start, end);
        }
        start = end;
    }
    (range.end, range.end)
}

enum ContentKind {
    Multipart { boundary: Vec<u8>, is_digest: bool },
    Message,
    Other,
}

fn header_value<'a>(block: &'a [u8], wanted: &[u8]) -> Option<&'a [u8]> {
    let mut found: Option<&'a [u8]> = None;
    let mut current: Option<(Range<usize>, Range<usize>)> = None;
    let mut pos = 0;

    while pos < block.len() {
        let end = block[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(block.len(), |n| pos + n + 1);
        let line = &block[pos..end];
        if matches!(line.first(), Some(b' ' | b'\t')) {
            if let Some((_, value)) = current.as_mut() {
                value.end = end;
            }
        } else {
            if let Some((name, value)) = current.take()
                && block[name].trim_ascii().eq_ignore_ascii_case(wanted)
            {
                found = Some(&block[value]);
            }
            if let Some(colon) = line.iter().position(|&b| b == b':') {
                current = Some((pos..pos + colon, pos + colon + 1..end));
            }
        }
        pos = end;
    }
    if let Some((name, value)) = current
        && block[name].trim_ascii().eq_ignore_ascii_case(wanted)
    {
        found = Some(&block[value]);
    }
    found
}

fn unfold_value(raw: &[u8]) -> Vec<u8> {
    raw.iter()
        .copied()
        .filter(|&b| b != b'\r' && b != b'\n')
        .collect()
}

fn skip_ws_and_comments(val: &[u8], i: &mut usize) {
    while *i < val.len() {
        match val[*i] {
            b' ' | b'\t' => *i += 1,
            b'(' => {
                *i += 1;
                let mut depth = 1usize;
                while *i < val.len() && depth > 0 {
                    match val[*i] {
                        b'\\' => *i = (*i + 2).min(val.len()),
                        b'(' => {
                            depth += 1;
                            *i += 1;
                        }
                        b')' => {
                            depth -= 1;
                            *i += 1;
                        }
                        _ => *i += 1,
                    }
                }
            }
            _ => break,
        }
    }
}

fn content_kind(header: &[u8], default_message: bool) -> ContentKind {
    let Some(raw_ct) = header_value(header, b"Content-Type") else {
        return if default_message {
            ContentKind::Message
        } else {
            ContentKind::Other
        };
    };
    let val = unfold_value(raw_ct);
    let mut i = 0;
    skip_ws_and_comments(&val, &mut i);
    let ctype_start = i;
    while i < val.len() && !matches!(val[i], b'/' | b';' | b'(' | b' ' | b'\t') {
        i += 1;
    }
    let ctype = &val[ctype_start..i];
    skip_ws_and_comments(&val, &mut i);
    let subtype = if val.get(i) == Some(&b'/') {
        i += 1;
        skip_ws_and_comments(&val, &mut i);
        let sub_start = i;
        while i < val.len() && !matches!(val[i], b';' | b'(' | b' ' | b'\t') {
            i += 1;
        }
        &val[sub_start..i]
    } else {
        b"".as_slice()
    };

    if ctype.eq_ignore_ascii_case(b"message")
        && (subtype.eq_ignore_ascii_case(b"rfc822") || subtype.eq_ignore_ascii_case(b"global"))
    {
        return ContentKind::Message;
    }
    if !ctype.eq_ignore_ascii_case(b"multipart") {
        return ContentKind::Other;
    }

    let is_digest = subtype.eq_ignore_ascii_case(b"digest");
    while i < val.len() {
        // Advance to the next `;` outside quoted strings and comments.
        let mut in_quotes = false;
        while i < val.len() {
            match val[i] {
                b'\\' if in_quotes => i = (i + 2).min(val.len()),
                b'"' => {
                    in_quotes = !in_quotes;
                    i += 1;
                }
                b'(' if !in_quotes => skip_ws_and_comments(&val, &mut i),
                b';' if !in_quotes => {
                    i += 1;
                    break;
                }
                _ => i += 1,
            }
        }
        skip_ws_and_comments(&val, &mut i);
        let name_start = i;
        while i < val.len() && !matches!(val[i], b'=' | b';' | b'(' | b' ' | b'\t') {
            i += 1;
        }
        let param_name = &val[name_start..i];
        skip_ws_and_comments(&val, &mut i);
        if val.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        skip_ws_and_comments(&val, &mut i);

        let mut param_value = Vec::new();
        if val.get(i) == Some(&b'"') {
            i += 1;
            while i < val.len() {
                match val[i] {
                    b'\\' => {
                        if let Some(&escaped) = val.get(i + 1) {
                            param_value.push(escaped);
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    b'"' => {
                        i += 1;
                        break;
                    }
                    b => {
                        param_value.push(b);
                        i += 1;
                    }
                }
            }
        } else {
            let val_start = i;
            while i < val.len() && !matches!(val[i], b';' | b'(' | b' ' | b'\t') {
                i += 1;
            }
            param_value.extend_from_slice(&val[val_start..i]);
        }

        if param_name.eq_ignore_ascii_case(b"boundary") && !param_value.is_empty() {
            return ContentKind::Multipart {
                boundary: param_value,
                is_digest,
            };
        }
    }

    ContentKind::Other
}

fn has_encoded_transfer(header: &[u8]) -> bool {
    let Some(raw_cte) = header_value(header, b"Content-Transfer-Encoding") else {
        return false;
    };
    let val = unfold_value(raw_cte);
    let mut i = 0;
    skip_ws_and_comments(&val, &mut i);
    let start = i;
    while i < val.len() && !matches!(val[i], b';' | b'(' | b' ' | b'\t') {
        i += 1;
    }
    let token = &val[start..i];
    token.eq_ignore_ascii_case(b"base64") || token.eq_ignore_ascii_case(b"quoted-printable")
}

/// Splits a multipart body range on `--<boundary>` delimiter lines, returning each part's byte
/// range in document order.
fn split_multipart_parts(raw: &[u8], body: Range<usize>, boundary: &[u8]) -> Vec<Range<usize>> {
    let mut parts = Vec::new();
    let mut part_start: Option<usize> = None;
    let mut pos = body.start;

    while pos < body.end {
        let line_end = raw[pos..body.end]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(body.end, |n| pos + n + 1);
        let mut content_end = line_end;
        if content_end > pos && raw[content_end - 1] == b'\n' {
            content_end -= 1;
        }
        if content_end > pos && raw[content_end - 1] == b'\r' {
            content_end -= 1;
        }

        let line = &raw[pos..content_end];
        if let Some(after_dashes) = line.strip_prefix(b"--")
            && let Some(tail) = after_dashes.strip_prefix(boundary)
        {
            let is_close = tail.starts_with(b"--");
            let is_open = !is_close && tail.iter().all(|&b| b == b' ' || b == b'\t');
            if is_close || is_open {
                if let Some(ps) = part_start.take() {
                    let mut pe = pos;
                    if pe > ps && raw[pe - 1] == b'\n' {
                        pe -= 1;
                    }
                    if pe > ps && raw[pe - 1] == b'\r' {
                        pe -= 1;
                    }
                    if ps < pe {
                        parts.push(ps..pe);
                    }
                }
                if is_close {
                    break;
                }
                part_start = Some(line_end);
            }
        }
        pos = line_end;
    }

    if let Some(ps) = part_start
        && ps < body.end
    {
        parts.push(ps..body.end);
    }
    parts
}

fn find_encoded_start(slice: &[u8]) -> Option<usize> {
    slice.windows(2).position(|w| w == b"=?")
}

/// Advances across RFC 5322 linear whitespace (spaces, tabs, and folded continuations `\r\n ` /
/// `\r\n\t` / `\n ` / `\n\t`) without crossing a non-folded newline.
fn skip_fws(slice: &[u8]) -> usize {
    let mut i = 0;
    while i < slice.len() {
        match slice[i] {
            b' ' | b'\t' => i += 1,
            b'\r' if matches!(slice.get(i + 1..i + 3), Some([b'\n', b' ' | b'\t'])) => i += 3,
            b'\n' if matches!(slice.get(i + 1), Some(b' ' | b'\t')) => i += 2,
            _ => break,
        }
    }
    i
}

struct Word<'a> {
    charset: &'a [u8],
    base_charset: &'a [u8],
    bytes: Vec<u8>,
    len: usize,
}

enum WordResult<'a> {
    Word(Word<'a>),
    Invalid,
    NoCloseOnLine,
}

/// Tracks the current header line bounds and the next `?=` position on that line so repeated
/// unclosed `=?` sequences stay linear in the header length.
struct LineCursor {
    line_end: usize,
    close_cache: Option<(usize, usize)>,
}

impl LineCursor {
    fn new() -> Self {
        Self {
            line_end: 0,
            close_cache: None,
        }
    }

    fn ensure_line(&mut self, header: &[u8], pos: usize) {
        if pos >= self.line_end {
            self.line_end = pos
                + header[pos..]
                    .iter()
                    .position(|&b| b == b'\r' || b == b'\n')
                    .unwrap_or(header.len() - pos);
            self.close_cache = None;
        }
    }

    fn next_close(&mut self, header: &[u8], from: usize) -> Option<usize> {
        if let Some((searched_from, close_pos)) = self.close_cache
            && from >= searched_from
        {
            if close_pos == self.line_end {
                return None;
            }
            if close_pos >= from {
                return Some(close_pos);
            }
        }
        let close_pos = header[from..self.line_end]
            .windows(2)
            .position(|w| w == b"?=")
            .map_or(self.line_end, |rel| from + rel);
        self.close_cache = Some((from, close_pos));
        (close_pos < self.line_end).then_some(close_pos)
    }

    fn parse_word<'a>(&mut self, header: &'a [u8], start: usize) -> WordResult<'a> {
        self.ensure_line(header, start);
        let line = &header[start..self.line_end];
        if !line.starts_with(b"=?") {
            return WordResult::Invalid;
        }
        let after_open = &line[2..];
        let Some(q1) = after_open
            .iter()
            .position(|&b| matches!(b, b'?' | b'=' | b' ' | b'\t'))
        else {
            return WordResult::Invalid;
        };
        if after_open[q1] != b'?' {
            return WordResult::Invalid;
        }
        let charset = &after_open[..q1];
        let base_charset = match charset.iter().position(|&b| b == b'*') {
            Some(star) => &charset[..star],
            None => charset,
        };
        if base_charset.len() < 2 {
            return WordResult::Invalid;
        }

        let enc_idx = 2 + q1 + 1;
        let Some(&enc) = line.get(enc_idx) else {
            return WordResult::Invalid;
        };
        if line.get(enc_idx + 1) != Some(&b'?') {
            return WordResult::Invalid;
        }
        let payload_start = start + enc_idx + 2;
        let Some(close_pos) = self.next_close(header, payload_start) else {
            return WordResult::NoCloseOnLine;
        };
        let payload = &header[payload_start..close_pos];

        let bytes = match enc {
            b'Q' | b'q' => match decode_q(payload) {
                Some(b) => b,
                None => return WordResult::Invalid,
            },
            b'B' | b'b' => match decode_b(payload) {
                Some(b) => b,
                None => return WordResult::Invalid,
            },
            _ => return WordResult::Invalid,
        };

        WordResult::Word(Word {
            charset,
            base_charset,
            bytes,
            len: (close_pos - start) + 2,
        })
    }
}

fn decode_q(payload: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(payload.len());
    let mut i = 0;
    while i < payload.len() {
        match payload[i] {
            b'_' => {
                out.push(b' ');
                i += 1;
            }
            b'=' => {
                let hi = hex_val(*payload.get(i + 1)?)?;
                let lo = hex_val(*payload.get(i + 2)?)?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    Some(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn decode_b(payload: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(payload.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u8 = 0;
    let mut padded = false;

    for &b in payload {
        match b {
            b' ' | b'\t' => continue,
            b'=' => {
                padded = true;
                continue;
            }
            _ if padded => return None,
            _ => {
                let v = b64_val(b)?;
                acc = (acc << 6) | u32::from(v);
                bits += 6;
                if bits >= 8 {
                    bits -= 8;
                    out.push((acc >> bits) as u8);
                    acc &= (1 << bits) - 1;
                }
            }
        }
    }
    Some(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_base64(input: &[u8], out: &mut Vec<u8>) {
    let (chunks, remainder) = input.as_chunks::<3>();
    for &[a, b, c] in chunks {
        let n = (u32::from(a) << 16) | (u32::from(b) << 8) | u32::from(c);
        out.push(B64_ALPHABET[((n >> 18) & 0x3f) as usize]);
        out.push(B64_ALPHABET[((n >> 12) & 0x3f) as usize]);
        out.push(B64_ALPHABET[((n >> 6) & 0x3f) as usize]);
        out.push(B64_ALPHABET[(n & 0x3f) as usize]);
    }
    match remainder {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(B64_ALPHABET[((n >> 18) & 0x3f) as usize]);
            out.push(B64_ALPHABET[((n >> 12) & 0x3f) as usize]);
            out.push(b'=');
            out.push(b'=');
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(B64_ALPHABET[((n >> 18) & 0x3f) as usize]);
            out.push(B64_ALPHABET[((n >> 12) & 0x3f) as usize]);
            out.push(B64_ALPHABET[((n >> 6) & 0x3f) as usize]);
            out.push(b'=');
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn preserves_word_boundaries_for_stateful_charsets() {
        for charset in [
            "csISO2022JP",
            "iso_2022_jp",
            "ISO-2022-KR",
            "csISO2022KR",
            "utf-7",
            "csUTF7",
            "HZ-GB-2312",
        ] {
            let raw = format!("Subject: =?{charset}?Q?A?= =?{charset}?Q?B?=\r\n\r\n");
            assert!(
                matches!(merge_encoded_words(raw.as_bytes()), Cow::Borrowed(_)),
                "{charset}"
            );
        }
    }

    #[test]
    fn borrows_when_no_adjacent_words_need_merging() {
        let raw = b"From: Lina <lina@example.com>\r\nSubject: =?utf-8?Q?Caf=C3=A9?=\r\n\r\nBody";
        assert!(matches!(merge_encoded_words(raw), Cow::Borrowed(_)));
    }

    #[test]
    fn leaves_body_and_distinct_headers_or_charsets_alone() {
        let raw = concat!(
            "From: =?utf-8?Q?A?=\r\n",
            "Subject: =?utf-8?Q?B?= =?iso-8859-7?Q?=C1?=\r\n",
            "\r\n",
            "=?utf-8?Q?x?= =?utf-8?Q?y?=\r\n",
        )
        .as_bytes();
        assert!(matches!(merge_encoded_words(raw), Cow::Borrowed(_)));
    }

    #[test]
    fn leaves_multipart_and_attached_message_bodies_alone() {
        let raw = concat!(
            "From: Lina <lina@example.com>\r\n",
            "Content-Type: multipart/mixed; boundary=\"m\"\r\n",
            "\r\n",
            "Preamble =?utf-8?Q?x?= =?utf-8?Q?y?=\r\n",
            "--m\r\n",
            "Content-Type: text/plain\r\n",
            "\r\n",
            "=?utf-8?Q?x?= =?utf-8?Q?y?=\r\n",
            "--m\r\n",
            "Content-Type: message/rfc822\r\n",
            "\r\n",
            "Subject: Plain\r\n",
            "\r\n",
            "=?utf-8?Q?x?= =?utf-8?Q?y?=\r\n",
            "--m--\r\n",
        )
        .as_bytes();
        assert!(matches!(merge_encoded_words(raw), Cow::Borrowed(_)));
    }

    #[test]
    fn unclosed_256kb_header_stays_linear() {
        for (pattern, suffix) in [
            (b"=?utf-8?Q?x".as_slice(), b"".as_slice()),
            (b"=?utf-8?Q?x ".as_slice(), b"".as_slice()),
            (b"=?utf-8?Q?x\r\n ".as_slice(), b"".as_slice()),
            (b"=?utf-8?B?YWJj ".as_slice(), b"".as_slice()),
            (b"=?utf-8?Q?x ".as_slice(), b"?=".as_slice()),
        ] {
            let mut raw = Vec::with_capacity(264 * 1024);
            raw.extend_from_slice(b"Subject: ");
            while raw.len() < 256 * 1024 {
                raw.extend_from_slice(pattern);
            }
            raw.extend_from_slice(suffix);
            raw.extend_from_slice(b"\r\n\r\nBody\r\n");

            let start = Instant::now();
            let merged = merge_encoded_words(&raw);
            let elapsed = start.elapsed();
            assert!(matches!(merged, Cow::Borrowed(_)));
            assert!(
                elapsed < Duration::from_secs(1),
                "256 KB open-word header took {elapsed:?} for pattern {pattern:?}"
            );
        }
    }

    #[test]
    fn survives_garbage_inputs() {
        let alphabet = b"=?utf-8QB09AFaf+/ \t\r\n*:_x\xcf\x84-;\"()";
        let mut state: u64 = 0x517C_C1B7_2722_0A95;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..4_000 {
            let len = (next() % 180) as usize;
            let input: Vec<u8> = (0..len)
                .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                .collect();
            let _ = merge_encoded_words(&input);
        }
    }

    #[test]
    fn decode_encoded_words_borrows_plain_text_and_is_idempotent() {
        for plain in [
            "",
            "Lina Haddad",
            "Иван Петров",
            "Ελένη",
            "山田太郎",
            "Hossam Aḥmad",
            "Jean-Luc, Jr. (Work)",
        ] {
            let decoded = decode_encoded_words(plain);
            assert!(matches!(decoded, Cow::Borrowed(_)), "{plain}");
            assert_eq!(decoded, plain);
            assert_eq!(decode_encoded_words(&decoded), plain);
        }
    }

    #[test]
    fn decode_encoded_words_handles_charsets_encodings_and_split_utf8() {
        // UTF-8 Base64 (Cyrillic)
        assert_eq!(
            decode_encoded_words("=?UTF-8?B?0JjQstCw0L0g0J/QtdGC0YDQvtCy?="),
            "Иван Петров"
        );
        // UTF-8 Q-encoding and mixed plain + encoded words
        assert_eq!(
            decode_encoded_words("Dr. =?UTF-8?Q?Ren=C3=A9?= =?UTF-8?Q?_M=C3=BCller?= Jr."),
            "Dr. René Müller Jr."
        );
        // Split multi-byte UTF-8 character across adjacent words (PR #895)
        assert_eq!(
            decode_encoded_words("=?utf-8?Q?=CE=91=CE?= =?utf-8?Q?=BB=CE=AF=CE=BD=CE=B1?="),
            "Αλίνα"
        );
        // Folded lines inside a stored display name
        assert_eq!(
            decode_encoded_words("=?utf-8?Q?=CE=91=CE?=\r\n =?utf-8?Q?=BB=CE=AF=CE=BD=CE=B1?="),
            "Αλίνα"
        );
        // KOI8-R ("Иван")
        assert_eq!(decode_encoded_words("=?KOI8-R?B?6dfBzg==?="), "Иван");
        // Windows-1251 ("Иван")
        assert_eq!(decode_encoded_words("=?Windows-1251?B?yOLg7Q==?="), "Иван");
        // ISO-8859-1 ("René")
        assert_eq!(decode_encoded_words("=?ISO-8859-1?Q?Ren=E9?="), "René");
        // Stateful ISO-2022-JP words stay separate
        assert_eq!(
            decode_encoded_words(
                "=?ISO-2022-JP?B?GyRCTEBGfBsoQg==?= =?ISO-2022-JP?B?GyRCMnE1RBsoQg==?="
            ),
            "明日会議"
        );
        // Mixed encoded word and plain UTF-8 text
        assert_eq!(
            decode_encoded_words("=?UTF-8?B?0JjQstCw0L0=?= Петров"),
            "Иван Петров"
        );
        // Encoded word inside quotes still decodes without leaving raw RFC 2047 text
        let quoted = decode_encoded_words("\"=?UTF-8?B?0JjQstCw0L0=?=\"");
        assert!(
            quoted.contains("Иван") && !quoted.contains("=?"),
            "{quoted:?}"
        );
        // RFC 2231 language tag
        assert_eq!(decode_encoded_words("=?UTF-8*en?Q?Caf=C3=A9?="), "Café");
        // Idempotent on decoded output
        let once = decode_encoded_words("=?UTF-8?B?0JjQstCw0L0=?=");
        assert_eq!(once, "Иван");
        assert!(matches!(decode_encoded_words(&once), Cow::Borrowed("Иван")));
    }

    #[test]
    fn decode_encoded_words_survives_malformed_and_edge_inputs() {
        for tricky in [
            "=?UTF-8?Q?unclosed",
            "=?UTF-8?X?abc?=",
            "=?UTF-8?B?!!!?=",
            "=?UTF-8?Q?a=ZZb?=",
            "=?UNKNOWN-CHARSET-999?B?YWJj?=",
            "=?UTF-8?B??=",
            "=?UTF-8?Q?___?=",
            "a =? b",
            "=?UTF-8?Q?foo?=\r\n\r\nInjected: yes",
            "=?UTF-8?Q?foo=0D=0Abar?=",
            "=?UTF-8?Q?foo=00bar?=",
        ] {
            let decoded = decode_encoded_words(tricky);
            // Must never panic, and must not drop text after injected blank lines.
            if tricky.contains("Injected: yes") {
                assert!(decoded.contains("Injected: yes"), "{decoded:?}");
            }
            // Decoding an already-processed malformed string must not panic either.
            let _ = decode_encoded_words(&decoded);
        }
        assert_eq!(decode_encoded_words("=?UTF-8?B??="), "");
        assert_eq!(decode_encoded_words("=?UTF-8?Q?___?="), "   ");
        assert_eq!(
            decode_encoded_words("=?UTF-8?Q?unclosed"),
            "=?UTF-8?Q?unclosed"
        );
        assert_eq!(decode_encoded_words("a =? b"), "a =? b");

        // Fuzz-style sweep over arbitrary combinations of RFC 2047 tokens and control chars.
        let alphabet = [
            '=', '?', 'u', 't', 'f', '-', '8', 'Q', 'B', '0', '9', 'A', 'F', '+', '/', ' ', '\t',
            '\r', '\n', '*', ':', '_', 'x', '"', '(', ')', '\0', 'é',
        ];
        let mut state: u64 = 0x243F_6A88_85A3_08D3;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..2_000 {
            let len = (next() % 120) as usize;
            let input: String = (0..len)
                .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                .collect();
            let _ = decode_encoded_words(&input);
        }
    }
}
