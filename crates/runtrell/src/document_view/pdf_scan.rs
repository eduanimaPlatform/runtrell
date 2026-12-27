// SPDX-License-Identifier: Apache-2.0
use super::flate_size;
use crate::{Error, Result};
use std::collections::{BTreeMap, BTreeSet};

fn invalid_pdf() -> Error {
    Error::Invalid("DOCUMENT_PDF".into())
}

fn whitespace(byte: u8) -> bool {
    b"\0\t\n\x0c\r ".contains(&byte)
}

fn delimiter(byte: u8) -> bool {
    whitespace(byte) || b"()<>[]{}/%".contains(&byte)
}

fn trim_start(bytes: &[u8], predicate: impl Fn(u8) -> bool) -> &[u8] {
    &bytes[bytes
        .iter()
        .position(|&byte| !predicate(byte))
        .unwrap_or(bytes.len())..]
}

fn skip_trivia(mut bytes: &[u8]) -> &[u8] {
    loop {
        bytes = trim_start(bytes, whitespace);
        if !bytes.starts_with(b"%") {
            return bytes;
        }
        bytes = trim_start(bytes, |byte| !b"\r\n".contains(&byte));
    }
}

fn name_is(mut raw: &[u8], name: &[u8]) -> bool {
    raw = match raw.strip_prefix(b"/") {
        Some(raw) => raw,
        None => return false,
    };
    for &expected in name {
        let Some((&first, rest)) = raw.split_first() else {
            return false;
        };
        if first == b'#' {
            let Some((hex, tail)) = rest.split_at_checked(2) else {
                return false;
            };
            if std::str::from_utf8(hex)
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                != Some(expected)
            {
                return false;
            }
            raw = tail;
        } else if first == expected {
            raw = rest;
        } else {
            return false;
        }
    }
    raw.is_empty()
}

fn integer(bytes: &[u8]) -> Option<usize> {
    usize::try_from(std::str::from_utf8(bytes).ok()?.parse::<i64>().ok()?).ok()
}

fn digits_end(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count()
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn token(&mut self) -> Option<&'a [u8]> {
        self.0 = skip_trivia(self.0);
        let bytes = self.0;
        let end = match *bytes.first()? {
            b'<' | b'>' if bytes.starts_with(b"<<") || bytes.starts_with(b">>") => 2,
            b'<' => {
                let tail = &bytes[1..];
                let length = tail
                    .iter()
                    .take_while(|&&byte| byte.is_ascii_hexdigit() || whitespace(byte))
                    .count();
                if tail.get(length) != Some(&b'>') {
                    self.0 = &tail[length..];
                    return None;
                }
                length + 2
            }
            b'(' => {
                let mut depth = 1usize;
                let mut tail = bytes[1..].iter();
                loop {
                    match tail.next() {
                        None => {
                            self.0 = &[];
                            return None;
                        }
                        Some(b'\\') => {
                            tail.next();
                        }
                        Some(b'(') => depth += 1,
                        Some(b')') => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                bytes.len() - tail.len()
            }
            first if first != b'/' && delimiter(first) => 1,
            _ => bytes[1..]
                .iter()
                .position(|&byte| delimiter(byte))
                .map_or(bytes.len(), |end| end + 1),
        };
        let (token, rest) = bytes.split_at(end);
        self.0 = rest;
        Some(token)
    }

    fn value(&mut self) -> Option<&'a [u8]> {
        let start = skip_trivia(self.0);
        let token = self.token()?;
        if matches!(token, b"<<" | b"[") {
            let mut depth = 1usize;
            while depth != 0 {
                match self.token()? {
                    b"<<" | b"[" => depth += 1,
                    b">>" | b"]" => depth -= 1,
                    _ => {}
                }
            }
        } else if token.iter().all(u8::is_ascii_digit) {
            let generation = skip_trivia(self.0);
            let end = digits_end(generation);
            if end > 0
                && let Some(rest) = skip_trivia(&generation[end..]).strip_prefix(b"R")
            {
                self.0 = rest;
            }
        }
        Some(&start[..start.len() - self.0.len()])
    }
}

#[derive(Default)]
struct Fields<'a> {
    kind: &'a [u8],
    filter: Option<&'a [u8]>,
    decode_params: Option<&'a [u8]>,
    length: Option<usize>,
    prev: Option<usize>,
    hybrid: Option<usize>,
    encrypted: bool,
}

fn dictionary<'a>(cursor: &mut Cursor<'a>) -> Option<Fields<'a>> {
    let mut fields = Fields::default();
    loop {
        let key = cursor.token()?;
        if key == b">>" {
            return Some(fields);
        }
        if !key.starts_with(b"/") {
            return None;
        }
        let value = cursor.value()?;
        if name_is(key, b"Type") {
            fields.kind = value;
        } else if name_is(key, b"Length") {
            fields.length = integer(value);
        } else if name_is(key, b"Filter") {
            fields.filter = Some(value);
        } else if name_is(key, b"DecodeParms") {
            fields.decode_params = Some(value);
        } else if name_is(key, b"Prev") {
            fields.prev = integer(value);
        } else if name_is(key, b"XRefStm") {
            fields.hybrid = integer(value);
        } else if name_is(key, b"Encrypt") {
            fields.encrypted = true;
        }
    }
}

fn stream_start(bytes: &[u8]) -> Option<&[u8]> {
    let bytes = trim_start(skip_trivia(bytes).strip_prefix(b"stream")?, |byte| {
        b" \t".contains(&byte)
    });
    bytes
        .strip_prefix(b"\r\n")
        .or_else(|| bytes.strip_prefix(b"\r"))
        .or_else(|| bytes.strip_prefix(b"\n"))
}

fn structural_size(bytes: &[u8], fields: &Fields<'_>, remaining: u64) -> Result<u64> {
    let length = fields.length.ok_or_else(invalid_pdf)?;
    let (content, end) = bytes.split_at_checked(length).ok_or_else(invalid_pdf)?;
    let end = end
        .strip_prefix(b"\r\n")
        .or_else(|| end.strip_prefix(b"\r"))
        .or_else(|| end.strip_prefix(b"\n"))
        .unwrap_or(end);
    if !end.starts_with(b"endstream") {
        return Err(invalid_pdf());
    }
    let Some(filter) = fields.filter else {
        return Ok(length as u64);
    };
    let name = if let Some(array) = filter.strip_prefix(b"[") {
        let mut cursor = Cursor(array);
        let name = cursor.token().ok_or_else(invalid_pdf)?;
        if cursor.token() != Some(b"]") {
            return Err(invalid_pdf());
        }
        name
    } else {
        filter
    };
    // Predictor processing can allocate independently of the Flate output.
    if !name_is(name, b"FlateDecode")
        || fields.decode_params.is_some_and(|params| params != b"null")
    {
        return Err(invalid_pdf());
    }
    flate_size(content, remaining)
}

fn xref_fields<'a>(
    bytes: &'a [u8],
    offset: usize,
    streams: &'a BTreeMap<usize, Fields<'a>>,
    work: &mut usize,
) -> Result<(Option<usize>, Option<usize>)> {
    let input = bytes.get(offset..).ok_or_else(invalid_pdf)?;
    let limit = input.len().min(*work);
    let mut cursor = Cursor(&input[..limit]);
    let first = cursor.token().ok_or_else(invalid_pdf)?;
    let table;
    let fields = if first == b"xref" {
        // Read the subsections before accepting a trailer dictionary. In
        // particular, do not search for the word "trailer" in arbitrary bytes.
        loop {
            let token = cursor.token().ok_or_else(invalid_pdf)?;
            if token == b"trailer" {
                break;
            }
            integer(token).ok_or_else(invalid_pdf)?;
            let count = cursor.token().and_then(integer).ok_or_else(invalid_pdf)?;
            for _ in 0..count {
                cursor.token().and_then(integer).ok_or_else(invalid_pdf)?;
                cursor.token().and_then(integer).ok_or_else(invalid_pdf)?;
                if !matches!(cursor.token(), Some(b"n" | b"f")) {
                    return Err(invalid_pdf());
                }
            }
        }
        if cursor.token() != Some(b"<<") {
            return Err(invalid_pdf());
        }
        table = dictionary(&mut cursor).ok_or_else(invalid_pdf)?;
        &table
    } else {
        if !first.iter().all(u8::is_ascii_digit)
            || !cursor
                .token()
                .is_some_and(|token| token.iter().all(u8::is_ascii_digit))
            || cursor.token() != Some(b"obj")
        {
            return Err(invalid_pdf());
        }
        let position = offset + limit - skip_trivia(cursor.0).len();
        streams.get(&position).ok_or_else(invalid_pdf)?
    };
    *work -= limit - cursor.0.len();
    if fields.encrypted {
        return Err(Error::Unsupported("encrypted_pdf".into()));
    }
    Ok((fields.prev, fields.hybrid))
}

pub(super) fn preflight(bytes: &[u8], mut remaining: u64) -> Result<u64> {
    // Match the loader's PDF header and final startxref search window.
    let header = bytes
        .windows(5)
        .position(|window| window == b"%PDF-")
        .ok_or_else(invalid_pdf)?;
    let bytes = &bytes[header..];
    let eof = bytes[bytes.len().saturating_sub(512)..]
        .windows(5)
        .rposition(|window| window == b"%%EOF")
        .map(|pos| pos + bytes.len().saturating_sub(512))
        .ok_or_else(invalid_pdf)?;
    let start = eof.checked_sub(25).ok_or_else(invalid_pdf)?;
    let startxref = bytes[start..eof]
        .windows(9)
        .rposition(|window| window == b"startxref")
        .map(|pos| start + pos + 9)
        .ok_or_else(invalid_pdf)?;
    let mut tail = Cursor(&bytes[startxref..eof]);
    let mut xref_offsets = vec![tail.token().and_then(integer).ok_or_else(invalid_pdf)?];
    let mut xref_streams = BTreeMap::new();
    let mut unresolved_stream_length = false;

    // Examine every dictionary opener, even inside another object or stream.
    // The loader can seek directly to offsets that skip the surrounding syntax.
    // Bound rescanning of overlapping dictionaries and malformed candidates.
    let mut work = bytes.len().saturating_mul(8);
    for (pos, _) in bytes
        .windows(2)
        .enumerate()
        .filter(|(_, window)| *window == b"<<")
    {
        let input = &bytes[pos + 2..];
        let limit = input.len().min(work);
        let mut cursor = Cursor(&input[..limit]);
        let fields = dictionary(&mut cursor);
        let consumed = limit - cursor.0.len();
        work = work
            .checked_sub(consumed + 1)
            .ok_or(Error::RequestByteLimit)?;
        let Some(fields) = fields else {
            if limit < input.len() {
                return Err(Error::RequestByteLimit);
            }
            continue;
        };
        let Some(content) = stream_start(&input[consumed..]) else {
            continue;
        };
        let is_xref = name_is(fields.kind, b"XRef");
        if is_xref || name_is(fields.kind, b"ObjStm") {
            let size = structural_size(content, &fields, remaining)?;
            remaining = remaining.checked_sub(size).ok_or(Error::RequestByteLimit)?;
            if is_xref {
                xref_streams.insert(pos, fields);
            }
        } else if fields.length.is_none() {
            unresolved_stream_length = true;
        }
    }
    // Resolving an indirect length through a compressed xref entry can make
    // the loader expand the referenced container without checking its type.
    if unresolved_stream_length && !xref_streams.is_empty() {
        return Err(invalid_pdf());
    }
    let mut visited = BTreeSet::new();
    while let Some(offset) = xref_offsets.pop() {
        if visited.insert(offset) {
            let (prev, hybrid) = xref_fields(bytes, offset, &xref_streams, &mut work)?;
            xref_offsets.extend(prev);
            xref_offsets.extend(hybrid);
        }
    }
    Ok(remaining)
}
