use alloc::{
    borrow::Cow,
    format,
    string::{String, ToString},
    vec::Vec,
};

use crate::core::{f64_to_f16, f64_to_f32, tag, Encoder, Header};
use crate::de::{Error, DEFAULT_RECURSION_LIMIT};

use super::applications::{
    append_indefinite_string_chunk, base64_content, base64_content_into, concat_strings,
    hex_content, hex_content_into, one_bytes_arg, one_text_arg, same_args,
};
#[cfg(feature = "cdn-cri")]
use super::cri::cri_atom;
use super::datetime::datetime_atom;
use super::encode::{encode_uint, write_definite_bytes, write_definite_text, write_uint};
use super::float::float_atom;
#[cfg(feature = "cdn-hash")]
use super::hash::{hash_args, hash_atom};
use super::ip::ip_atom;
use super::number::{is_app_byte_any, parse_hex_float, parse_integer, strip_sign};
use super::types::{Arg, Atom, Indicator};

#[derive(Clone, Copy, Eq, PartialEq)]
enum NumKind {
    DecInt,
    DecFloat,
    HexInt,
    HexFloat,
    OctInt,
    BinInt,
}

pub(super) fn item_to_vec(input: &str) -> Result<Vec<u8>, Error> {
    normalized(input, |input| {
        let mut parser = Parser::new(input);
        let mut out = Vec::new();
        parser.skip_ws()?;
        parser.item(&mut out, DEFAULT_RECURSION_LIMIT)?;
        parser.skip_ws()?;
        if !parser.eof() {
            return Err(parser.syntax());
        }
        Ok(out)
    })
}

pub(super) fn sequence_to_vec(input: &str) -> Result<Vec<u8>, Error> {
    normalized(input, |input| {
        Parser::new(input).sequence_to_vec(None, DEFAULT_RECURSION_LIMIT)
    })
}

// CR is ignored before tokenization, while diagnostic offsets still name
// bytes of the original source. An escaped \r is not removed here.
fn normalized(
    input: &str,
    parse: impl FnOnce(&str) -> Result<Vec<u8>, Error>,
) -> Result<Vec<u8>, Error> {
    let text = if input.contains('\r') {
        Cow::Owned(input.replace('\r', ""))
    } else {
        Cow::Borrowed(input)
    };
    parse(&text).map_err(|error| {
        if matches!(text, Cow::Borrowed(_)) {
            return error;
        }
        let offset = |pos: usize| {
            input
                .bytes()
                .enumerate()
                .filter(|(_, byte)| *byte != b'\r')
                .nth(pos)
                .map_or(input.len(), |(i, _)| i)
        };
        match error {
            Error::Syntax(pos) => Error::Syntax(offset(pos)),
            Error::Semantic(Some(pos), message) => Error::Semantic(Some(offset(pos)), message),
            other => other,
        }
    })
}

pub(super) struct Parser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    pub(super) fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn eof(&self) -> bool {
        self.pos == self.input.len()
    }

    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn syntax(&self) -> Error {
        Error::Syntax(self.pos)
    }

    fn semantic(&self, msg: impl Into<String>) -> Error {
        Error::semantic(self.pos, msg)
    }

    fn bytes(&self) -> &'a [u8] {
        self.input.as_bytes()
    }

    fn peek_byte(&self) -> Option<u8> {
        self.input.as_bytes().get(self.pos).copied()
    }

    fn eat_byte(&mut self, byte: u8) -> bool {
        if self.peek_byte() == Some(byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_byte(&mut self, byte: u8) -> Result<(), Error> {
        if self.eat_byte(byte) {
            Ok(())
        } else {
            Err(self.syntax())
        }
    }

    fn starts_with(&self, s: &str) -> bool {
        self.rest().starts_with(s)
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn eat(&mut self, s: &str) -> bool {
        if self.starts_with(s) {
            self.pos += s.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, s: &str) -> Result<(), Error> {
        if self.eat(s) {
            Ok(())
        } else {
            Err(self.syntax())
        }
    }

    fn skip_comment(&mut self, close: &str) -> Result<(), Error> {
        let end = self.rest().find(close).ok_or_else(|| self.syntax())?;
        if let Some(invalid) = self.rest()[..end]
            .bytes()
            .position(|b| b < b' ' && b != b'\t' && b != b'\n')
        {
            return Err(Error::Syntax(self.pos + invalid));
        }
        self.pos += end + close.len();
        Ok(())
    }

    fn consume_ws(&mut self) -> Result<bool, Error> {
        let start = self.pos;
        let bytes = self.bytes();

        loop {
            while let Some(&b) = bytes.get(self.pos) {
                if matches!(b, b'\t' | b'\n' | b' ') {
                    self.pos += 1;
                } else {
                    break;
                }
            }

            match bytes.get(self.pos) {
                Some(b'#') => {
                    self.pos += 1;
                    self.skip_comment("\n")?;
                }
                Some(b'/') => {
                    if bytes.get(self.pos + 1) == Some(&b'*') {
                        self.pos += 2;
                        self.skip_comment("*/")?;
                    } else if bytes.get(self.pos + 1) == Some(&b'/') {
                        return Err(self.syntax());
                    } else {
                        self.pos += 1;
                        self.skip_comment("/")?;
                    }
                }
                _ => break,
            }
        }

        Ok(self.pos != start)
    }

    fn skip_ws(&mut self) -> Result<(), Error> {
        self.consume_ws().map(|_| ())
    }

    fn parse_spec(&mut self) -> Indicator {
        if !self.eat_byte(b'_') {
            return Indicator::None;
        }

        let start = self.pos;
        let bytes = self.bytes();
        while let Some(&b) = bytes.get(self.pos) {
            if b == b'_' || b.is_ascii_alphanumeric() {
                self.pos += 1;
            } else {
                break;
            }
        }
        match &self.input[start..self.pos] {
            "" => Indicator::Indefinite,
            "i" => Indicator::Immediate,
            "0" => Indicator::Ai(0),
            "1" => Indicator::Ai(1),
            "2" => Indicator::Ai(2),
            "3" => Indicator::Ai(3),
            _ => Indicator::Reserved,
        }
    }

    // Finishes one list entry: an optional comma, then `close` (end of input
    // for `None`). Returns true once the list is closed; open entries must be
    // separated by a comma or by blank space and comments.
    fn list_end(&mut self, close: Option<&str>) -> Result<bool, Error> {
        let spaced = self.consume_ws()?;
        let comma = self.eat_byte(b',');
        if comma {
            self.skip_ws()?;
        }
        let closed = match close {
            Some(close) => self.eat(close),
            None => self.eof(),
        };
        if closed || comma || spaced {
            Ok(closed)
        } else {
            Err(self.syntax())
        }
    }

    fn sequence_to_vec(&mut self, end: Option<&str>, depth: usize) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.skip_ws()?;
        let empty = match end {
            Some(end) => self.eat(end),
            None => self.eof(),
        };
        if !empty {
            loop {
                self.item(&mut out, depth)?;
                if self.list_end(end)? {
                    break;
                }
            }
        }
        Ok(out)
    }

    fn sequence_args(&mut self, depth: usize) -> Result<Vec<Arg>, Error> {
        self.expect("<<")?;
        let mut args = Vec::new();
        self.skip_ws()?;
        if !self.eat(">>") {
            loop {
                let mut encoded = Vec::new();
                self.item(&mut encoded, depth)?;
                args.push(Arg::Encoded(encoded));
                if self.list_end(Some(">>"))? {
                    break;
                }
            }
        }
        Ok(args)
    }

    fn item(&mut self, out: &mut Vec<u8>, depth: usize) -> Result<(), Error> {
        if depth == 0 {
            return Err(Error::RecursionLimitExceeded);
        }

        self.skip_ws()?;
        let Some(b) = self.peek_byte() else {
            return Err(self.syntax());
        };

        match b {
            b'[' => self.array(out, depth - 1),
            b'{' => self.map(out, depth - 1),
            b'"' => {
                let text = self.quoted_string_cow(b'"')?;
                let spec = self.parse_spec();
                self.emit_text(out, &text, spec)
            }
            b'\'' => {
                let text = self.quoted_string_cow(b'\'')?;
                let spec = self.parse_spec();
                self.emit_bytes(out, text.as_bytes(), spec)
            }
            b'`' => {
                let text = self.raw_string_str()?;
                let spec = self.parse_spec();
                self.emit_text(out, text, spec)
            }
            b'<' => {
                self.expect("<<")?;
                let bytes = self.sequence_to_vec(Some(">>"), depth - 1)?;
                let spec = self.parse_spec();
                self.emit_bytes(out, &bytes, spec)
            }
            b'(' if self.starts_with("(_") => self.stream_string(out, depth - 1),
            b'-' | b'.' | b'0'..=b'9' => self.number_or_tag(out, depth - 1),
            b'A'..=b'Z' | b'a'..=b'z' => self.word_item(out, depth - 1),
            _ => Err(self.syntax()),
        }
    }

    fn string_atom(&mut self, b: u8, depth: usize) -> Result<Atom, Error> {
        match b {
            b'"' => self
                .quoted_string_cow(b'"')
                .map(|s| Atom::Text(s.into_owned())),
            b'\'' => self
                .quoted_string_cow(b'\'')
                .map(|s| Atom::Bytes(s.into_owned().into_bytes())),
            b'`' => self.raw_string_str().map(|s| Atom::Text(s.to_string())),
            b'<' => {
                self.expect("<<")?;
                self.sequence_to_vec(Some(">>"), depth).map(Atom::Bytes)
            }
            _ => Err(self.syntax()),
        }
    }

    fn array(&mut self, out: &mut Vec<u8>, depth: usize) -> Result<(), Error> {
        self.expect_byte(b'[')?;
        self.container(out, 4, "]", |parser, body| parser.item(body, depth))
    }

    fn map(&mut self, out: &mut Vec<u8>, depth: usize) -> Result<(), Error> {
        self.expect_byte(b'{')?;
        self.container(out, 5, "}", |parser, body| {
            parser.item(body, depth)?;
            parser.skip_ws()?;
            parser.expect_byte(b':')?;
            parser.item(body, depth)
        })
    }

    // Parses the entries of an array or map after its opening bracket.
    // Definite containers write directly into `out` after reserving 1 byte
    // for the common small header, shifting only when the header is wider.
    fn container(
        &mut self,
        out: &mut Vec<u8>,
        major: u8,
        close: &str,
        mut entry: impl FnMut(&mut Self, &mut Vec<u8>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let spec = self.parse_spec();
        let spaced = self.consume_ws()?;
        if spec != Indicator::None && !spaced && !matches!(self.peek_byte(), Some(b']' | b'}')) {
            return Err(self.syntax());
        }

        let indefinite = spec == Indicator::Indefinite;
        let header_pos = out.len();
        out.push(if indefinite { (major << 5) | 31 } else { 0 });
        let mut count = 0usize;
        if !self.eat(close) {
            loop {
                entry(self, out)?;
                count += 1;
                if self.list_end(Some(close))? {
                    break;
                }
            }
        }

        if indefinite {
            out.push(0xff);
            Ok(())
        } else {
            self.patch_header(out, header_pos, 1, major, count as u64, spec)
        }
    }

    fn patch_header(
        &self,
        out: &mut Vec<u8>,
        header_pos: usize,
        reserved: usize,
        major: u8,
        value: u64,
        spec: Indicator,
    ) -> Result<(), Error> {
        let mut header = [0u8; 9];
        let header_len = encode_uint(&mut header, major, value, spec)
            .map_err(|msg| Error::semantic(self.pos, msg.to_string()))?;
        let body_start = header_pos + reserved;
        let body_end = out.len();
        if header_len > reserved {
            out.resize(body_end + (header_len - reserved), 0);
            out.copy_within(body_start..body_end, header_pos + header_len);
        } else if header_len < reserved {
            out.copy_within(body_start..body_end, header_pos + header_len);
            out.truncate(body_end - (reserved - header_len));
        }
        out[header_pos..header_pos + header_len].copy_from_slice(&header[..header_len]);
        Ok(())
    }

    fn stream_string(&mut self, out: &mut Vec<u8>, depth: usize) -> Result<(), Error> {
        self.expect("(_")?;
        if !self.consume_ws()? {
            return Err(self.syntax());
        }

        if depth == 0 {
            return Err(Error::RecursionLimitExceeded);
        }
        // Revision 29 retains this spelling for string literals, including
        // the base-encoded bytes in its examples. Use ilbs/ilts to specify
        // an individual chunk's encoded width.
        let header = out.len();
        out.push(0);
        loop {
            let b = self.peek_byte().ok_or_else(|| self.syntax())?;
            if matches!(b, b'h' | b'b') {
                let prefix = self.app_prefix()?;
                if !matches!(prefix, "h" | "b64") {
                    return Err(self.syntax());
                }
                if matches!(self.peek_byte(), Some(b'\'' | b'`')) {
                    if out[header] != 0 && out[header] != 0x5f {
                        return Err(self.semantic("stream string chunks must have one type"));
                    }
                    out[header] = 0x5f;
                    self.emit_base_literal(prefix, out, false)?;
                } else {
                    let atom = self.prefixed(prefix, depth - 1)?;
                    if !matches!(atom, Atom::Bytes(_)) {
                        return Err(self.semantic("stream string chunks must be strings"));
                    }
                    if out[header] != 0 && out[header] != 0x5f {
                        return Err(self.semantic("stream string chunks must have one type"));
                    }
                    out[header] = 0x5f;
                    self.emit_atom(out, atom, Indicator::None)?;
                }
            } else {
                let atom = self.string_atom(b, depth - 1)?;
                let indefinite_header = match atom {
                    Atom::Bytes(_) => 0x5f,
                    Atom::Text(_) => 0x7f,
                    _ => return Err(self.semantic("stream string chunks must be strings")),
                };
                if out[header] != 0 && out[header] != indefinite_header {
                    return Err(self.semantic("stream string chunks must have one type"));
                }
                out[header] = indefinite_header;
                self.emit_atom(out, atom, Indicator::None)?;
            }
            if self.list_end(Some(")"))? {
                break;
            }
        }

        out.push(0xff);
        Ok(())
    }

    fn word_item(&mut self, out: &mut Vec<u8>, depth: usize) -> Result<(), Error> {
        match self.peek_byte() {
            Some(b'f') if self.keyword("false") => return Ok(Encoder::from(out).simple(20)?),
            Some(b't') if self.keyword("true") => return Ok(Encoder::from(out).simple(21)?),
            Some(b'n') if self.keyword("null") => return Ok(Encoder::from(out).simple(22)?),
            Some(b'u') if self.keyword("undefined") => return Ok(Encoder::from(out).simple(23)?),
            Some(b'I') if self.keyword("Infinity") => {
                let spec = self.parse_spec();
                return self.emit_atom(out, Atom::Float(f64::INFINITY), spec);
            }
            Some(b'N') if self.keyword("NaN") => {
                let spec = self.parse_spec();
                return self.emit_atom(out, Atom::Float(f64::NAN), spec);
            }
            Some(b's') if self.eat("simple(") => {
                self.skip_ws()?;
                let n = self.dec_u64_no_leading()?;
                self.skip_ws()?;
                self.expect_byte(b')')?;
                let simple =
                    u8::try_from(n).map_err(|_| self.semantic("simple value must fit in u8"))?;
                if (24..=31).contains(&simple) {
                    return Err(self.semantic("simple values 24 through 31 are reserved"));
                }
                return Ok(Encoder::from(out).simple(simple)?);
            }
            _ => {}
        }

        let prefix = self.app_prefix()?;
        if matches!(prefix, "h" | "b64") && matches!(self.peek_byte(), Some(b'\'' | b'`')) {
            return self.emit_base_literal(prefix, out, true);
        }

        let atom = self.prefixed(prefix, depth)?;
        let spec = self.parse_spec();
        self.emit_atom(out, atom, spec)
    }

    fn emit_base_literal(
        &mut self,
        prefix: &str,
        out: &mut Vec<u8>,
        allow_spec: bool,
    ) -> Result<(), Error> {
        let argument_offset = self.pos;
        let content = if self.peek_byte() == Some(b'\'') {
            self.quoted_string_cow(b'\'')?
        } else {
            Cow::Borrowed(self.raw_string_str()?)
        };
        let spec = if allow_spec {
            self.parse_spec()
        } else {
            Indicator::None
        };
        let guess = if prefix == "h" {
            content.len() / 2
        } else {
            content.len() * 3 / 4
        };
        let reserved = if spec == Indicator::Indefinite {
            0
        } else if guess <= 23 {
            1
        } else if guess <= u8::MAX as usize {
            2
        } else if guess <= u16::MAX as usize {
            3
        } else {
            5
        };
        let header_pos = out.len();
        out.resize(header_pos + reserved, 0);
        let body_start = out.len();
        if prefix == "h" {
            hex_content_into(&content, out, argument_offset)?;
        } else {
            base64_content_into(&content, out, argument_offset)?;
        }
        let body_len = out.len() - body_start;
        if spec == Indicator::Indefinite {
            if body_len != 0 {
                return Err(self.semantic("only empty byte strings can use the `_` indicator"));
            }
            out.extend_from_slice(&[0x5f, 0xff]);
            return Ok(());
        }
        self.patch_header(out, header_pos, reserved, 2, body_len as u64, spec)
    }

    fn prefixed(&mut self, prefix: &str, depth: usize) -> Result<Atom, Error> {
        let argument_offset = self.pos;
        let args = match self.peek_byte() {
            Some(b'<') => self.sequence_args(depth)?,
            Some(b'\'') => alloc::vec![Arg::Text(self.quoted_string_cow(b'\'')?.into_owned())],
            Some(b'`') => alloc::vec![Arg::Text(self.raw_string_str()?.to_string())],
            _ => return Err(self.syntax()),
        };
        self.apply_app_sequence(prefix, args).map_err(|error| {
            // Extensions work on decoded strings or computed CBOR values,
            // whose offsets are not source offsets. Locate evaluation errors
            // at the argument's opening delimiter; parse errors above keep
            // their precise source position, including nested extensions.
            match error {
                Error::Syntax(_) => Error::Syntax(argument_offset),
                Error::Semantic(_, message) => Error::semantic(argument_offset, message),
                other => other,
            }
        })
    }

    fn keyword(&mut self, word: &str) -> bool {
        if !self.starts_with(word) {
            return false;
        }
        let end = self.pos + word.len();
        if self.bytes().get(end).copied().is_some_and(is_app_byte_any) {
            return false;
        }
        self.pos = end;
        true
    }

    fn app_prefix(&mut self) -> Result<&'a str, Error> {
        let start = self.pos;
        let bytes = self.bytes();
        let Some(&first) = bytes.get(self.pos) else {
            return Err(self.syntax());
        };
        let uppercase = first.is_ascii_uppercase();
        if !(first.is_ascii_lowercase() || uppercase) {
            return Err(self.syntax());
        }
        self.pos += 1;

        while let Some(&b) = bytes.get(self.pos) {
            let valid = b.is_ascii_digit()
                || b == b'-'
                || if uppercase {
                    b.is_ascii_uppercase()
                } else {
                    b.is_ascii_lowercase()
                };
            if valid {
                self.pos += 1;
            } else {
                break;
            }
        }

        Ok(&self.input[start..self.pos])
    }

    fn number_or_tag(&mut self, out: &mut Vec<u8>, depth: usize) -> Result<(), Error> {
        let bytes = self.bytes();
        let negative = bytes.get(self.pos) == Some(&b'-');
        if negative && bytes.get(self.pos + 1) == Some(&b'I') && self.keyword("-Infinity") {
            let spec = self.parse_spec();
            return self.emit_atom(out, Atom::Float(f64::NEG_INFINITY), spec);
        }

        // Fast path for plain decimal integers without indicators or tags.
        let mut p = self.pos + usize::from(negative);
        if let Some(&first) = bytes.get(p) {
            let valid_start = (b'1'..=b'9').contains(&first)
                || (first == b'0'
                    && !matches!(
                        bytes.get(p + 1),
                        Some(b'0'..=b'9' | b'x' | b'X' | b'o' | b'O' | b'b' | b'B')
                    ));
            if valid_start {
                let mut val = u64::from(first - b'0');
                p += 1;
                let mut overflow = false;
                while let Some(&b) = bytes.get(p) {
                    if b.is_ascii_digit() {
                        if let Some(next) = val
                            .checked_mul(10)
                            .and_then(|v| v.checked_add(u64::from(b - b'0')))
                        {
                            val = next;
                        } else {
                            overflow = true;
                            break;
                        }
                        p += 1;
                    } else {
                        break;
                    }
                }
                if !overflow && !matches!(bytes.get(p), Some(b'.' | b'e' | b'E' | b'(' | b'_')) {
                    self.pos = p;
                    let (major, arg) = if negative && val != 0 {
                        (1u8, val - 1)
                    } else {
                        (0u8, val)
                    };
                    if arg <= 23 {
                        out.push((major << 5) | arg as u8);
                    } else {
                        let mut buf = [0u8; 9];
                        let len = encode_uint(&mut buf, major, arg, Indicator::None)
                            .expect("preferred uint encoding is infallible");
                        out.extend_from_slice(&buf[..len]);
                    }
                    return Ok(());
                }
            }
        }

        let start = self.pos;
        let (lex, kind) = self.number_lexeme()?;
        let spec = self.parse_spec();

        if !negative && kind == NumKind::DecInt && self.peek_byte() == Some(b'(') {
            self.pos += 1;
            let tag_number = lex
                .parse::<u64>()
                .map_err(|_| self.semantic("tag number must fit in u64"))?;
            self.write_len(out, 6, tag_number, spec)?;
            self.skip_ws()?;
            self.item(out, depth)?;
            self.skip_ws()?;
            self.expect_byte(b')')?;
            return Ok(());
        }

        let atom = self.parse_number_atom(lex, kind, start)?;
        self.emit_atom(out, atom, spec)
    }

    fn number_lexeme(&mut self) -> Result<(&'a str, NumKind), Error> {
        let start = self.pos;
        self.eat("-");

        if self.eat("0x") || self.eat("0X") {
            let mut digits_before = 0usize;
            while self.peek().is_some_and(|ch| ch.is_ascii_hexdigit()) {
                digits_before += 1;
                self.bump();
            }
            let mut digits_after = 0usize;
            if self.eat(".") {
                while self.peek().is_some_and(|ch| ch.is_ascii_hexdigit()) {
                    digits_after += 1;
                    self.bump();
                }
            }
            if digits_before + digits_after == 0 {
                return Err(self.syntax());
            }
            let kind = if matches!(self.peek(), Some('p' | 'P')) {
                self.bump();
                if matches!(self.peek(), Some('+' | '-')) {
                    self.bump();
                }
                let exp_start = self.pos;
                while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                    self.bump();
                }
                if self.pos == exp_start {
                    return Err(self.syntax());
                }
                NumKind::HexFloat
            } else if digits_after > 0 {
                return Err(self.syntax());
            } else {
                NumKind::HexInt
            };
            return Ok((&self.input[start..self.pos], kind));
        }

        if self.eat("0o") || self.eat("0O") {
            let digit_start = self.pos;
            while matches!(self.peek(), Some('0'..='7')) {
                self.bump();
            }
            if self.pos == digit_start {
                return Err(self.syntax());
            }
            return Ok((&self.input[start..self.pos], NumKind::OctInt));
        }

        if self.eat("0b") || self.eat("0B") {
            let digit_start = self.pos;
            while matches!(self.peek(), Some('0' | '1')) {
                self.bump();
            }
            if self.pos == digit_start {
                return Err(self.syntax());
            }
            return Ok((&self.input[start..self.pos], NumKind::BinInt));
        }

        let integer_start = self.pos;
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            self.bump();
        }
        let integer = &self.input[integer_start..self.pos];
        if integer.len() > 1 && integer.starts_with('0') {
            return Err(Error::Syntax(integer_start + 1));
        }
        let mut is_float = false;
        if self.eat(".") {
            is_float = true;
            let frac_start = self.pos;
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                self.bump();
            }
            if integer.is_empty() && self.pos == frac_start {
                return Err(self.syntax());
            }
        } else if integer.is_empty() {
            return Err(self.syntax());
        }

        if matches!(self.peek(), Some('e' | 'E')) {
            is_float = true;
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            let exp_start = self.pos;
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                self.bump();
            }
            if self.pos == exp_start {
                return Err(self.syntax());
            }
        }

        let kind = if is_float {
            NumKind::DecFloat
        } else {
            NumKind::DecInt
        };
        Ok((&self.input[start..self.pos], kind))
    }

    fn parse_number_atom(&self, lex: &str, kind: NumKind, offset: usize) -> Result<Atom, Error> {
        let (negative, digits) = strip_sign(lex);
        match kind {
            NumKind::HexFloat => Ok(Atom::Float(parse_hex_float(lex, offset)?)),
            NumKind::HexInt => parse_integer(negative, &digits[2..], 16, offset),
            NumKind::OctInt => parse_integer(negative, &digits[2..], 8, offset),
            NumKind::BinInt => parse_integer(negative, &digits[2..], 2, offset),
            NumKind::DecInt => parse_integer(negative, digits, 10, offset),
            NumKind::DecFloat => {
                let value = lex.parse::<f64>().map_err(|_| {
                    Error::semantic(offset, format!("invalid decimal float `{lex}`"))
                })?;
                // Overflowing to infinity would silently change the data;
                // `Infinity` spells the infinite values explicitly.
                if value.is_infinite() {
                    return Err(Error::semantic(
                        offset,
                        format!("decimal float `{lex}` overflows the f64 range"),
                    ));
                }
                Ok(Atom::Float(value))
            }
        }
    }

    fn quoted_string_cow(&mut self, quote: u8) -> Result<Cow<'a, str>, Error> {
        self.expect_byte(quote)?;
        let start = self.pos;
        let bytes = self.bytes();
        while self.pos < bytes.len() {
            let b = bytes[self.pos];
            if b == quote {
                let s = &self.input[start..self.pos];
                self.pos += 1;
                return Ok(Cow::Borrowed(s));
            }
            if b == b'\\' {
                let mut out = String::from(&self.input[start..self.pos]);
                self.pos += 1;
                self.escape(&mut out, quote as char)?;
                return self.finish_quoted_string(out, quote).map(Cow::Owned);
            }
            // The `unescaped` grammar excludes the C0 controls other than
            // LF (source CR is removed before parsing) but allows DEL and
            // the C1 range.
            if b < 0x20 && b != b'\n' {
                self.pos += 1;
                return Err(self.syntax());
            }
            self.pos += 1;
        }
        Err(self.syntax())
    }

    fn finish_quoted_string(&mut self, mut out: String, quote: u8) -> Result<String, Error> {
        let bytes = self.bytes();
        let mut seg_start = self.pos;
        while self.pos < bytes.len() {
            let b = bytes[self.pos];
            if b == quote {
                out.push_str(&self.input[seg_start..self.pos]);
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                out.push_str(&self.input[seg_start..self.pos]);
                self.pos += 1;
                self.escape(&mut out, quote as char)?;
                seg_start = self.pos;
                continue;
            }
            if b < 0x20 && b != b'\n' {
                self.pos += 1;
                return Err(self.syntax());
            }
            self.pos += 1;
        }
        Err(self.syntax())
    }

    fn escape(&mut self, out: &mut String, quote: char) -> Result<(), Error> {
        let Some(ch) = self.bump() else {
            return Err(self.syntax());
        };
        match ch {
            '"' if quote == '"' => out.push('"'),
            '\'' if quote == '\'' => out.push('\''),
            '/' if quote == '"' => out.push('/'),
            '\\' => out.push('\\'),
            'b' => out.push('\u{08}'),
            'f' => out.push('\u{0c}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                let c = self.unicode_escape(quote)?;
                out.push(c);
            }
            _ => return Err(self.syntax()),
        }
        Ok(())
    }

    fn unicode_escape(&mut self, quote: char) -> Result<char, Error> {
        let value = if self.eat("{") {
            let start = self.pos;
            while self.peek().is_some_and(|ch| ch.is_ascii_hexdigit()) {
                self.bump();
            }
            if self.pos == start {
                return Err(self.syntax());
            }
            let digits = &self.input[start..self.pos];
            self.expect("}")?;
            u32::from_str_radix(digits, 16).map_err(|_| self.syntax())?
        } else {
            let high = self.hex4()?;
            if (0xd800..=0xdbff).contains(&high) {
                self.expect("\\")?;
                if !matches!(self.bump(), Some('u')) {
                    return Err(self.syntax());
                }
                let low = self.hex4()?;
                if !(0xdc00..=0xdfff).contains(&low) {
                    return Err(self.syntax());
                }
                0x10000 + (((high - 0xd800) << 10) | (low - 0xdc00))
            } else if (0xdc00..=0xdfff).contains(&high) {
                return Err(self.syntax());
            } else {
                high
            }
        };

        if quote == '\'' && (0x20..=0x7e).contains(&value) {
            return Err(
                self.semantic("single-quoted strings cannot use \\u escapes for printable ASCII")
            );
        }
        char::from_u32(value).ok_or_else(|| self.syntax())
    }

    fn hex4(&mut self) -> Result<u32, Error> {
        let start = self.pos;
        for _ in 0..4 {
            if self.peek().is_some_and(|ch| ch.is_ascii_hexdigit()) {
                self.bump();
            } else {
                return Err(self.syntax());
            }
        }
        u32::from_str_radix(&self.input[start..self.pos], 16).map_err(|_| self.syntax())
    }

    fn raw_string_str(&mut self) -> Result<&'a str, Error> {
        let start = self.pos;
        while self.eat_byte(b'`') {}
        let width = self.pos - start;
        if !(1..=8).contains(&width) {
            return Err(Error::Syntax(start));
        }
        let delimiter = &self.input[start..self.pos];
        let content_start = self.pos;
        let Some(end_rel) = self.rest().find(delimiter) else {
            return Err(self.syntax());
        };
        let content_end = self.pos + end_rel;
        let mut content = &self.input[content_start..content_end];
        self.pos = content_end + width;
        if self.peek_byte() == Some(b'`') {
            return Err(Error::Syntax(content_end));
        }

        // Source CR is removed before parsing, so LF is the only newline.
        if content.is_empty()
            || content
                .bytes()
                .any(|b| (b < 0x20 && b != b'\n') || b == 0x7f)
        {
            return Err(self.syntax());
        }
        if let Some(stripped) = content.strip_prefix('\n') {
            content = stripped;
        } else if content.starts_with(' ') && content.ends_with(' ') && content.len() >= 2 {
            content = &content[1..content.len() - 1];
        }

        Ok(content)
    }

    fn apply_app_sequence(&self, prefix: &str, args: Vec<Arg>) -> Result<Atom, Error> {
        match prefix {
            "dt" | "DT" => {
                let content = one_text_arg(prefix, args, self.pos)?;
                datetime_atom(&content, prefix == "DT", self.pos)
            }
            "ip" | "IP" => {
                let content = one_text_arg(prefix, args, self.pos)?;
                ip_atom(&content, prefix == "IP", self.pos)
            }
            "b1" | "t1" | "bytes" => concat_strings(prefix, args, self.pos),
            "same" => same_args(args, self.pos),
            "ilbs" | "ilts" => {
                let want_major = if prefix == "ilbs" { 2 } else { 3 };
                let mut out = Vec::new();
                out.push(if want_major == 2 { 0x5f } else { 0x7f });
                for arg in args {
                    append_indefinite_string_chunk(&mut out, prefix, want_major, arg, self.pos)?;
                }
                out.push(0xff);
                Ok(Atom::Raw(out))
            }
            "float" => {
                let bytes = one_bytes_arg(prefix, args, self.pos)?;
                float_atom(&bytes, self.pos)
            }
            "h" | "b64" => {
                let content = one_text_arg(prefix, args, self.pos)?;
                if prefix == "h" {
                    hex_content(&content, self.pos).map(Atom::Bytes)
                } else {
                    Ok(Atom::Bytes(base64_content(&content, self.pos)?))
                }
            }
            #[cfg(feature = "cdn-hash")]
            "hash" => {
                let (data, alg) = hash_args(args, self.pos)?;
                Ok(hash_atom(data, alg))
            }
            #[cfg(feature = "cdn-cri")]
            "cri" | "CRI" => {
                let content = one_text_arg(prefix, args, self.pos)?;
                cri_atom(&content, prefix == "CRI", self.pos)
            }
            #[cfg(not(feature = "cdn-hash"))]
            "hash" => Err(self.semantic("hash requires the cdn-hash feature")),
            #[cfg(not(feature = "cdn-cri"))]
            "cri" | "CRI" => Err(self.semantic("CRI literals require the cdn-cri feature")),
            _ => Err(self.semantic(format!("unsupported CDN application extension `{prefix}`"))),
        }
    }

    fn emit_bytes(&self, out: &mut Vec<u8>, bytes: &[u8], spec: Indicator) -> Result<(), Error> {
        if spec == Indicator::Indefinite {
            if !bytes.is_empty() {
                return Err(self.semantic("only empty byte strings can use the `_` indicator"));
            }
            out.extend_from_slice(&[0x5f, 0xff]);
            return Ok(());
        }
        write_definite_bytes(out, bytes, spec)
    }

    fn emit_text(&self, out: &mut Vec<u8>, text: &str, spec: Indicator) -> Result<(), Error> {
        if spec == Indicator::Indefinite {
            if !text.is_empty() {
                return Err(self.semantic("only empty text strings can use the `_` indicator"));
            }
            out.extend_from_slice(&[0x7f, 0xff]);
            return Ok(());
        }
        write_definite_text(out, text, spec)
    }

    fn emit_atom(&self, out: &mut Vec<u8>, atom: Atom, spec: Indicator) -> Result<(), Error> {
        match atom {
            Atom::Integer { negative, argument } => {
                self.write_len(out, u8::from(negative), argument, spec)
            }
            Atom::Bignum { negative, argument } => {
                self.write_len(
                    out,
                    6,
                    if negative { tag::BIGNEG } else { tag::BIGPOS },
                    Indicator::None,
                )?;
                write_definite_bytes(out, &argument, Indicator::None)
            }
            Atom::Float(x) => self.write_float(out, x, spec),
            Atom::Bytes(x) => self.emit_bytes(out, &x, spec),
            Atom::Text(x) => self.emit_text(out, &x, spec),
            Atom::Raw(x) => {
                out.extend_from_slice(&x);
                Ok(())
            }
        }
    }

    fn write_float(&self, out: &mut Vec<u8>, value: f64, spec: Indicator) -> Result<(), Error> {
        match spec {
            Indicator::None | Indicator::Reserved | Indicator::Indefinite => {
                Encoder::from(out).push(Header::Float(value))?;
                Ok(())
            }
            Indicator::Immediate => Err(self.semantic("float cannot use `_i` encoding indicator")),
            Indicator::Ai(1) => {
                let bits = f64_to_f16(value)
                    .ok_or_else(|| self.semantic("float cannot be represented as binary16"))?;
                out.push(0xf9);
                out.extend_from_slice(&bits.to_be_bytes());
                Ok(())
            }
            Indicator::Ai(2) => {
                let bits = f64_to_f32(value).ok_or_else(|| {
                    self.semantic("float cannot be represented exactly as binary32")
                })?;
                out.push(0xfa);
                out.extend_from_slice(&bits.to_be_bytes());
                Ok(())
            }
            Indicator::Ai(3) => {
                out.push(0xfb);
                out.extend_from_slice(&value.to_bits().to_be_bytes());
                Ok(())
            }
            Indicator::Ai(0) => Err(self.semantic("float cannot use `_0` encoding indicator")),
            Indicator::Ai(_) => Err(self.semantic("unsupported float encoding indicator")),
        }
    }

    fn write_len(
        &self,
        out: &mut Vec<u8>,
        major: u8,
        value: u64,
        spec: Indicator,
    ) -> Result<(), Error> {
        write_uint(out, major, value, spec)
            .map_err(|msg| Error::semantic(self.pos, msg.to_string()))
    }

    fn dec_u64(&mut self) -> Result<u64, Error> {
        let start = self.pos;
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            self.bump();
        }
        if self.pos == start {
            return Err(self.syntax());
        }
        self.input[start..self.pos]
            .parse()
            .map_err(|_| self.semantic("integer must fit in u64"))
    }

    fn dec_u64_no_leading(&mut self) -> Result<u64, Error> {
        let start = self.pos;
        let value = self.dec_u64()?;
        let digits = &self.input[start..self.pos];
        if digits.len() > 1 && digits.starts_with('0') {
            return Err(self.syntax());
        }
        Ok(value)
    }
}
