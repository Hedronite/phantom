//! Request targets: one percent-decoding pass, then the path and the query.
//!
//! The target is decoded exactly once. A percent escape that names a
//! separator (`%2f`, `%5c`) or NUL is refused rather than decoded, so a
//! client cannot smuggle a new path segment or a truncated string past the
//! router. `.` and `..` are refused as segments, and the path must be
//! absolute, so nothing here reaches the filesystem as a path of the
//! client's choosing.
//!
//! Query parameters are `name=value`, decoded the same way. A repeated name,
//! an empty name, and a parameter without `=` are all refused: the router
//! never guesses which of two values was meant.

use phantom_fractal_proto::ErrorKind;

use crate::ops::Failure;

/// A decoded request target.
pub(crate) struct Target {
    /// The path segments, decoded, without the leading slash.
    pub(crate) segments: Vec<String>,
    /// The query parameters in the order the client wrote them.
    pub(crate) query: Vec<(String, String)>,
}

/// Parses `target`: `/a/b?x=1`.
pub(crate) fn parse(target: &str) -> Result<Target, Failure> {
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target, ""),
    };
    if !path.starts_with('/') {
        return Err(refuse("the request target must start with /"));
    }
    let mut segments = Vec::new();
    for raw in path.split('/').skip(1) {
        if raw.is_empty() {
            return Err(refuse("the request path has an empty segment"));
        }
        segments.push(segment(raw)?);
    }
    Ok(Target {
        segments,
        query: pairs(query)?,
    })
}

/// One path segment: decoded, with no `.`, `..`, backslash or NUL.
fn segment(raw: &str) -> Result<String, Failure> {
    let text = decode(raw)?;
    if text == "." || text == ".." || text.contains('\\') || text.contains('\0') {
        return Err(refuse(
            "a path segment may not be . or .. and may not hold a backslash",
        ));
    }
    Ok(text)
}

/// The query parameters of `query`, which may be empty.
fn pairs(query: &str) -> Result<Vec<(String, String)>, Failure> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    for piece in query.split('&') {
        if piece.is_empty() {
            return Err(refuse("the query has an empty parameter"));
        }
        let (name, value) = piece
            .split_once('=')
            .ok_or_else(|| refuse("a query parameter has no =value"))?;
        let name = decode(name)?;
        if name.is_empty() {
            return Err(refuse("a query parameter has no name"));
        }
        if pairs.iter().any(|(seen, _)| seen == &name) {
            return Err(refuse("a query parameter is repeated"));
        }
        pairs.push((name, decode(value)?));
    }
    Ok(pairs)
}

/// One percent-decoding pass. A separator or NUL escape is refused.
pub(crate) fn decode(text: &str) -> Result<String, Failure> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(byte) = bytes.get(index).copied() {
        if byte != b'%' {
            out.push(byte);
            index += 1;
            continue;
        }
        let escape = bytes
            .get(index + 1..index + 3)
            .ok_or_else(|| refuse("a percent escape is cut short"))?;
        let (Some(high), Some(low)) = (escape.first().copied(), escape.get(1).copied()) else {
            return Err(refuse("a percent escape is cut short"));
        };
        let byte = unhex(high, low).ok_or_else(|| refuse("a percent escape is not hexadecimal"))?;
        if matches!(byte, b'/' | b'\\' | 0) {
            return Err(refuse(
                "a percent escape names a separator or NUL, which is refused",
            ));
        }
        out.push(byte);
        index += 3;
    }
    String::from_utf8(out).map_err(|_| refuse("a percent escape is not UTF-8"))
}

/// The byte two hexadecimal digits name.
fn unhex(high: u8, low: u8) -> Option<u8> {
    Some(hex_digit(high)? * 16 + hex_digit(low)?)
}

/// The value of one hexadecimal digit.
fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A usage failure shaped for the router's status table.
fn refuse(message: &str) -> Failure {
    Failure::new(ErrorKind::Usage, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_splits_into_segments_and_pairs() {
        let target = parse("/v1/repos/a-00000000/symbols?q=x&source=true").expect("parses");
        assert_eq!(
            target.segments,
            ["v1", "repos", "a-00000000", "symbols"],
            "{:?}",
            target.segments
        );
        assert_eq!(
            target.query,
            [
                ("q".to_owned(), "x".to_owned()),
                ("source".to_owned(), "true".to_owned())
            ]
        );
        let bare = parse("/v1/health").expect("parses");
        assert!(bare.query.is_empty());
    }

    #[test]
    fn a_percent_escape_decodes_once_and_only_once() {
        assert_eq!(decode("a%3Ab").expect("decodes"), "a:b");
        assert_eq!(decode("%2541").expect("decodes"), "%41");
        assert_eq!(decode("plain").expect("decodes"), "plain");
        assert_eq!(decode("%7e").expect("decodes"), "~");
        for refused in ["%2f", "%2F", "%5c", "%00", "%zz", "%4", "a%"] {
            let failure = decode(refused).expect_err(refused);
            assert_eq!(failure.kind(), phantom_fractal_proto::ErrorKind::Usage);
        }
        assert!(decode("%ff").is_err(), "not UTF-8");
    }

    #[test]
    fn a_segment_or_query_the_router_cannot_place_is_refused() {
        for target in ["health", "/v1//health", "/v1/./x", "/v1/../x", "/v1/a\\b"] {
            assert!(parse(target).is_err(), "{target}");
        }
        assert!(parse("/v1/a?=1").is_err(), "no name");
        assert!(parse("/v1/a?x").is_err(), "no value");
        assert!(parse("/v1/a?x=1&&y=2").is_err(), "empty piece");
        assert!(parse("/v1/a?x=1&x=2").is_err(), "repeated");
    }

    #[test]
    fn a_percent_encoded_separator_is_refused_in_a_segment() {
        assert!(parse("/v1/a%2fb").is_err());
        assert!(parse("/v1/a%5Cb").is_err());
        assert!(parse("/v1/a%00b").is_err());
    }

    #[test]
    fn a_query_value_is_decoded_under_the_same_refusal() {
        let target = parse("/v1/a?q=a%3Ab").expect("the value decodes");
        assert_eq!(target.query, [("q".to_owned(), "a:b".to_owned())]);
        // A separator escape is refused in a value too: one rule, everywhere.
        assert!(parse("/v1/a?path=src%2Flib.rs").is_err());
    }

    #[test]
    fn hexadecimal_digits_are_read_in_both_cases() {
        assert_eq!(hex_digit(b'0'), Some(0));
        assert_eq!(hex_digit(b'9'), Some(9));
        assert_eq!(hex_digit(b'a'), Some(10));
        assert_eq!(hex_digit(b'F'), Some(15));
        assert_eq!(hex_digit(b'g'), None);
        assert_eq!(unhex(b'4', b'1'), Some(0x41));
        assert_eq!(unhex(b'0', b'f'), Some(15), "the low nibble alone");
        assert_eq!(unhex(b'f', b'f'), Some(255));
        assert_eq!(unhex(b'z', b'1'), None);
    }
}
