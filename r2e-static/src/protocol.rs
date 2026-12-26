//! HTTP protocol helpers for static file serving: hex ETag encoding,
//! RFC 7233 single-range parsing, `Accept-Encoding` negotiation, and
//! `If-None-Match` comparison.

const HEX_LUT: &[u8; 16] = b"0123456789abcdef";

pub(crate) fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        hex.push(HEX_LUT[(b >> 4) as usize] as char);
        hex.push(HEX_LUT[(b & 0xf) as usize] as char);
    }
    hex
}

pub(crate) struct ByteRange {
    pub(crate) start: u64,
    pub(crate) end_inclusive: u64,
}

pub(crate) fn parse_byte_range(header_val: &str, file_size: u64) -> Option<ByteRange> {
    let s = header_val.strip_prefix("bytes=")?;
    if s.contains(',') || file_size == 0 {
        return None;
    }

    if let Some(suffix) = s.strip_prefix('-') {
        let n: u64 = suffix.parse().ok()?;
        if n == 0 || n > file_size {
            return None;
        }
        Some(ByteRange {
            start: file_size - n,
            end_inclusive: file_size - 1,
        })
    } else if s.ends_with('-') {
        let start: u64 = s.trim_end_matches('-').parse().ok()?;
        if start >= file_size {
            return None;
        }
        Some(ByteRange {
            start,
            end_inclusive: file_size - 1,
        })
    } else {
        let (start_str, end_str) = s.split_once('-')?;
        let start: u64 = start_str.parse().ok()?;
        let end: u64 = end_str.parse().ok()?;
        if start > end || start >= file_size {
            return None;
        }
        Some(ByteRange {
            start,
            end_inclusive: end.min(file_size - 1),
        })
    }
}

pub(crate) fn accepts_encoding(accept: &str, encoding: &str) -> bool {
    accept.split(',').any(|part| {
        let mut iter = part.split(';');
        let name = iter.next().unwrap_or("").trim();
        let matches = name.eq_ignore_ascii_case(encoding) || name == "*";
        if !matches {
            return false;
        }
        for param in iter {
            let param = param.trim();
            if let Some(q) = param.strip_prefix("q=")
                && let Ok(val) = q.trim().parse::<f32>()
            {
                return val > 0.0;
            }
        }
        true
    })
}

pub(crate) fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if_none_match.split(',').any(|candidate| {
        let trimmed = candidate.trim();
        let val = trimmed.strip_prefix("W/").unwrap_or(trimmed);
        val == etag
    })
}
