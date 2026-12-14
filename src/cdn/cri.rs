use alloc::{borrow::Cow, string::String, vec::Vec};

use crate::de::Error;

use super::encode::{
    encode_uint, write_array_len, write_definite_bytes, write_definite_text, write_int, write_tag,
};
use super::ip::{parse_ipv4, parse_ipv6};
use super::types::{Atom, Indicator, CRI_TAG};

pub(super) fn cri_atom(content: &str, tagged: bool, offset: usize) -> Result<Atom, Error> {
    let iri = iref::IriRef::new(content)
        .map_err(|_| Error::semantic(offset, "cri requires a valid IRI reference"))?;
    let mut out = Vec::with_capacity(content.len() + 16);
    if tagged {
        write_tag(&mut out, CRI_TAG)?;
    }
    write_cri_reference(&mut out, iri, offset)?;
    Ok(Atom::Raw(out))
}

fn write_cri_reference(out: &mut Vec<u8>, iri: &iref::IriRef, offset: usize) -> Result<(), Error> {
    let array_pos = out.len();
    out.push(0x80);
    let mut ends = [0usize; 6];
    let mut n = 0usize;

    let original_path = iri.path().as_str();
    let mut path = original_path;
    let relative = iri.scheme().is_none() && iri.authority().is_none();
    match iri.scheme() {
        Some(scheme) => {
            write_cri_scheme(out, scheme.as_str())?;
            ends[n] = out.len();
            n += 1;
            match iri.authority() {
                Some(authority) => write_cri_authority(out, authority, offset)?,
                None => out.push(
                    if original_path.is_empty() || original_path.starts_with('/') {
                        0xf6
                    } else {
                        0xf5
                    },
                ),
            }
            ends[n] = out.len();
            n += 1;
        }
        None => {
            if let Some(authority) = iri.authority() {
                out.push(0xf6);
                ends[n] = out.len();
                n += 1;
                write_cri_authority(out, authority, offset)?;
                ends[n] = out.len();
                n += 1;
            } else {
                path = write_cri_discard(out, path, offset)?;
                ends[n] = out.len();
                n += 1;
            }
        }
    }

    if original_path.is_empty() {
        out.push(if relative { 0xf6 } else { 0x80 });
    } else {
        // Keep the empty segment in a path like "/" or "../".
        let p = original_path.strip_prefix('/').unwrap_or(path);
        write_cri_path(out, p, offset)?;
    }
    ends[n] = out.len();
    n += 1;

    match iri.query() {
        Some(query) => write_cri_query(out, query.as_str(), offset)?,
        None => out.push(if relative { 0xf6 } else { 0x80 }),
    }
    ends[n] = out.len();
    n += 1;

    match iri.fragment() {
        Some(fragment) => {
            let dec =
                percent_decode_component(fragment.as_str(), PercentContext::Fragment, offset)?;
            write_definite_text(out, &dec, Indicator::None)?;
        }
        None => out.push(0xf6),
    }
    ends[n] = out.len();
    n += 1;

    while n > 0 {
        let prev = if n == 1 { array_pos + 1 } else { ends[n - 2] };
        if matches!(&out[prev..ends[n - 1]], [0xf6] | [0x80]) {
            out.truncate(prev);
            n -= 1;
        } else {
            break;
        }
    }
    if relative && n == 1 && out[array_pos + 1..] == [0] {
        // The empty URI reference has the interchange form [].
        out.truncate(array_pos + 1);
        n = 0;
    }
    out[array_pos] = 0x80 | n as u8;
    Ok(())
}

fn write_cri_scheme(out: &mut Vec<u8>, scheme: &str) -> Result<(), Error> {
    let lower = scheme.to_ascii_lowercase();
    if let Some(number) = cri_scheme_number(&lower) {
        write_int(out, -1 - i128::from(number));
        Ok(())
    } else {
        write_definite_text(out, &lower, Indicator::None)
    }
}

fn cri_scheme_number(scheme: &str) -> Option<u64> {
    match scheme {
        "coap" => Some(0),
        "coaps" => Some(1),
        "http" => Some(2),
        "https" => Some(3),
        "urn" => Some(4),
        "did" => Some(5),
        "coap+tcp" => Some(6),
        "coaps+tcp" => Some(7),
        "coap+ws" => Some(24),
        "coaps+ws" => Some(25),
        _ => None,
    }
}

fn write_cri_discard<'a>(
    out: &mut Vec<u8>,
    mut path: &'a str,
    offset: usize,
) -> Result<&'a str, Error> {
    if path.is_empty() {
        out.push(0);
        return Ok(path);
    }
    if path.starts_with('/') {
        out.push(0xf5);
        return Ok(path);
    }
    let mut discard = 1;
    while let Some(rest) = path.strip_prefix("../") {
        discard += 1;
        if discard > 127 {
            return Err(Error::semantic(offset, "CRI discard must fit in 0..=127"));
        }
        path = rest;
    }
    // A leading "./" disambiguates a colon in the first relative segment.
    if discard == 1 {
        if let Some(rest) = path.strip_prefix("./") {
            if rest
                .split('/')
                .next()
                .is_some_and(|first| first.contains(':'))
            {
                path = rest;
            }
        }
    }
    write_int(out, discard);
    Ok(path)
}

fn write_cri_authority(
    out: &mut Vec<u8>,
    authority: &iref::iri::Authority,
    offset: usize,
) -> Result<(), Error> {
    let header_pos = out.len();
    out.push(0);
    let mut count = 0usize;

    if let Some(user_info) = authority.user_info() {
        out.push(0xf4);
        let dec = percent_decode_component(user_info.as_str(), PercentContext::UserInfo, offset)?;
        write_definite_text(out, &dec, Indicator::None)?;
        count += 2;
    }

    let host = authority.host().as_str();
    if let Some(ip) = host_ip(host, offset)? {
        write_definite_bytes(out, ip.as_slice(), Indicator::None)?;
        count += 1;
    } else {
        for label in host.split('.') {
            let label = percent_decode_component(label, PercentContext::Host, offset)?;
            if label.contains('.') {
                return Err(Error::semantic(
                    offset,
                    "CRI host labels cannot contain dots",
                ));
            }
            write_definite_text(out, &label.to_lowercase(), Indicator::None)?;
            count += 1;
        }
    }

    if let Some(port) = authority.port() {
        let n = port
            .as_str()
            .parse::<u16>()
            .map_err(|_| Error::semantic(offset, "CRI port must fit in u16"))?;
        write_int(out, i128::from(n));
        count += 1;
    }

    if count <= 23 {
        out[header_pos] = 0x80 | count as u8;
    } else {
        let mut hdr = [0u8; 9];
        let hdr_len = encode_uint(&mut hdr, 4, count as u64, Indicator::None)
            .expect("definite array header is infallible");
        let end = out.len();
        out.resize(end + hdr_len - 1, 0);
        out.copy_within(header_pos + 1..end, header_pos + hdr_len);
        out[header_pos..header_pos + hdr_len].copy_from_slice(&hdr[..hdr_len]);
    }
    Ok(())
}

enum HostIp {
    V4([u8; 4]),
    V6([u8; 16]),
}

impl HostIp {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::V4(b) => b,
            Self::V6(b) => b,
        }
    }
}

fn host_ip(host: &str, offset: usize) -> Result<Option<HostIp>, Error> {
    if let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if inner.starts_with(['v', 'V']) {
            return Err(Error::semantic(
                offset,
                "CRI does not support IPvFuture hosts",
            ));
        }
        if inner.contains('%') {
            return Err(Error::semantic(
                offset,
                "CRI zone identifiers are not supported",
            ));
        }
        return parse_ipv6(inner, offset).map(|b| Some(HostIp::V6(b)));
    }

    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') && host.contains('.') {
        return Ok(parse_ipv4(host, offset).ok().map(HostIp::V4));
    }

    Ok(None)
}

fn write_cri_path(out: &mut Vec<u8>, path: &str, offset: usize) -> Result<(), Error> {
    write_array_len(out, path.bytes().filter(|&b| b == b'/').count() + 1)?;
    for segment in path.split('/') {
        let segment = percent_decode_component(segment, PercentContext::Path, offset)?;
        if &*segment == "." || &*segment == ".." {
            return Err(Error::semantic(
                offset,
                "CRI paths cannot contain dot segments",
            ));
        }
        write_definite_text(out, &segment, Indicator::None)?;
    }
    Ok(())
}

fn write_cri_query(out: &mut Vec<u8>, query: &str, offset: usize) -> Result<(), Error> {
    write_array_len(out, query.bytes().filter(|&b| b == b'&').count() + 1)?;
    for param in query.split('&') {
        let param = percent_decode_component(param, PercentContext::Query, offset)?;
        write_definite_text(out, &param, Indicator::None)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum PercentContext {
    UserInfo,
    Host,
    Path,
    Query,
    Fragment,
}

fn percent_decode_component<'a>(
    input: &'a str,
    context: PercentContext,
    offset: usize,
) -> Result<Cow<'a, str>, Error> {
    let bytes = input.as_bytes();
    if !bytes.contains(&b'%') {
        return Ok(Cow::Borrowed(input));
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(Error::Syntax(offset + i));
            }
            let hi = hex_value(bytes[i + 1]).ok_or(Error::Syntax(offset + i + 1))?;
            let lo = hex_value(bytes[i + 2]).ok_or(Error::Syntax(offset + i + 2))?;
            let byte = (hi << 4) | lo;
            validate_percent_decoded(byte, context, offset + i)?;
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out)
        .map(Cow::Owned)
        .map_err(|_| Error::semantic(offset, "CRI percent-decoded text is not UTF-8"))
}

fn validate_percent_decoded(byte: u8, context: PercentContext, offset: usize) -> Result<(), Error> {
    if !byte.is_ascii() || is_unreserved(byte) {
        return Ok(());
    }

    let would_be_reencoded = match context {
        PercentContext::UserInfo => !is_userinfo_uri_char(byte),
        PercentContext::Host => {
            if byte == b'.' {
                return Err(Error::semantic(
                    offset,
                    "CRI host label dots cannot be percent-encoded",
                ));
            }
            !is_host_uri_char(byte)
        }
        PercentContext::Path => !is_path_uri_char(byte),
        PercentContext::Query => byte == b'&' || !is_query_fragment_uri_char(byte),
        PercentContext::Fragment => !is_query_fragment_uri_char(byte),
    };

    if would_be_reencoded {
        Ok(())
    } else {
        Err(Error::semantic(
            offset,
            "CRI simple form cannot preserve this percent-encoded reserved character",
        ))
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

fn is_sub_delim(byte: u8) -> bool {
    matches!(
        byte,
        b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
    )
}

fn is_userinfo_uri_char(byte: u8) -> bool {
    is_unreserved(byte) || is_sub_delim(byte) || byte == b':'
}

fn is_host_uri_char(byte: u8) -> bool {
    is_unreserved(byte) || is_sub_delim(byte)
}

fn is_path_uri_char(byte: u8) -> bool {
    is_unreserved(byte) || is_sub_delim(byte) || matches!(byte, b':' | b'@')
}

fn is_query_fragment_uri_char(byte: u8) -> bool {
    is_path_uri_char(byte) || matches!(byte, b'/' | b'?')
}
