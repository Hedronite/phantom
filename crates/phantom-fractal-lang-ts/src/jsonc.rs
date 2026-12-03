//! URL-safe JSONC stripper: removes `//` and `/* */` outside strings only.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsoncError {
    UnterminatedString,
    UnterminatedComment,
}

/// Strips `//` line comments, `/* */` block comments, and trailing commas before `}` or `]`.
pub fn strip_jsonc(input: &str) -> Result<String, JsoncError> {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        i = step_jsonc(bytes, i, &mut out)?;
    }
    Ok(trim_trailing_commas(&out))
}

/// Consumes one lexical unit starting at `i`, returning the next index.
fn step_jsonc(bytes: &[u8], i: usize, out: &mut String) -> Result<usize, JsoncError> {
    match bytes[i] {
        b'"' => copy_string(bytes, i, out),
        b'\'' => copy_single_quoted(bytes, i, out),
        b'/' => step_slash(bytes, i, out),
        other => {
            out.push(other as char);
            Ok(i + 1)
        }
    }
}

/// Handles a `/`: `//` line comment, `/* */` block comment, or a literal slash.
fn step_slash(bytes: &[u8], i: usize, out: &mut String) -> Result<usize, JsoncError> {
    match bytes.get(i + 1) {
        Some(b'/') => Ok(skip_line_comment(bytes, i + 2)),
        Some(b'*') => skip_block_comment(bytes, i + 2),
        _ => {
            out.push('/');
            Ok(i + 1)
        }
    }
}

fn copy_string(bytes: &[u8], start: usize, out: &mut String) -> Result<usize, JsoncError> {
    out.push('"');
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            if i + 1 >= bytes.len() {
                return Err(JsoncError::UnterminatedString);
            }
            out.push(b as char);
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if b == b'"' {
            out.push('"');
            return Ok(i + 1);
        }
        out.push(b as char);
        i += 1;
    }
    Err(JsoncError::UnterminatedString)
}

fn copy_single_quoted(bytes: &[u8], start: usize, out: &mut String) -> Result<usize, JsoncError> {
    out.push('\'');
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            if i + 1 >= bytes.len() {
                return Err(JsoncError::UnterminatedString);
            }
            out.push(b as char);
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if b == b'\'' {
            out.push('\'');
            return Ok(i + 1);
        }
        out.push(b as char);
        i += 1;
    }
    Err(JsoncError::UnterminatedString)
}

fn skip_line_comment(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize) -> Result<usize, JsoncError> {
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return Ok(i + 2);
        }
        i += 1;
    }
    Err(JsoncError::UnterminatedComment)
}

fn trim_trailing_commas(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ','
            && let Some(next) = next_non_ws(&chars, i + 1)
            && matches!(chars[next], '}' | ']')
        {
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn next_non_ws(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    (i < chars.len()).then_some(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_url_in_string() {
        let raw = r#"{"url":"http://example.test/path"}"#;
        let stripped = strip_jsonc(raw).unwrap();
        assert!(stripped.contains("http://example.test"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stripped).unwrap()["url"],
            "http://example.test/path"
        );
    }

    #[test]
    fn strips_comments_and_trailing_comma() {
        let raw = r#"{
          // line
          "a": 1,
          /* block */
          "b": 2,
        }"#;
        let stripped = strip_jsonc(raw).unwrap();
        let v: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(v["a"], 1);
        assert_eq!(v["b"], 2);
    }

    #[test]
    fn line_comment_outside_strings_stripped() {
        let raw = "{\n  \"a\": 1 // inline\n  ,\"b\": 2\n}";
        let stripped = strip_jsonc(raw).unwrap();
        let v: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(v["a"], 1);
        assert_eq!(v["b"], 2);
        assert!(!stripped.contains("inline"));
    }

    #[test]
    fn leading_line_comment_removed() {
        let stripped = strip_jsonc("// lead\n{\"z\":0}").unwrap();
        assert_eq!(stripped.trim(), "{\"z\":0}");
    }

    #[test]
    fn block_comment_inner_slashes() {
        let raw = "{\"a\":1/* still */}";
        assert_eq!(strip_jsonc(raw).unwrap(), "{\"a\":1}");
    }

    #[test]
    fn slashes_inside_double_quotes_not_comments() {
        let raw = r#"{"path":"a//b","blob":"/*not-comment*/"}"#;
        let stripped = strip_jsonc(raw).unwrap();
        assert_eq!(stripped, r#"{"path":"a//b","blob":"/*not-comment*/"}"#);
        let v: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(v["path"], "a//b");
    }

    #[test]
    fn single_quoted_value_is_preserved() {
        let raw = r#"{'name':'alpha', 'other':'beta\\tail'}"#;
        let stripped = strip_jsonc(raw).unwrap();
        assert!(stripped.contains("alpha"));
        assert!(stripped.contains("name"));
        assert!(stripped.contains("beta"));
    }

    #[test]
    fn unterminated_single_quoted_string_errors() {
        assert!(matches!(
            strip_jsonc(r#"{'open"#),
            Err(JsoncError::UnterminatedString)
        ));
    }

    #[test]
    fn escaped_backslash_before_quote_in_double_string() {
        let raw = r#"{"x":"a\\\"b"}"#;
        let stripped = strip_jsonc(raw).unwrap();
        assert!(stripped.contains("a"));
        assert!(stripped.contains("b"));
    }

    #[test]
    fn line_comment_to_eof_without_newline() {
        let raw = r#"{"a":1} // tail"#;
        let stripped = strip_jsonc(raw).unwrap();
        let v: serde_json::Value = serde_json::from_str(stripped.trim()).unwrap();
        assert_eq!(v["a"], 1);
    }

    #[test]
    fn block_comment_unterminated_errors() {
        assert!(matches!(
            strip_jsonc("/* never ends"),
            Err(JsoncError::UnterminatedComment)
        ));
    }

    #[test]
    fn trailing_comma_before_array_bracket() {
        let raw = r#"{"arr":[1,2,],}"#;
        let stripped = strip_jsonc(raw).unwrap();
        let v: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(v["arr"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn only_single_quoted_literals() {
        let raw = "'solo'";
        let stripped = strip_jsonc(raw).unwrap();
        assert_eq!(stripped, "'solo'");
    }

    #[test]
    fn lone_slash_not_block_comment() {
        let raw = r#"{"n":1}/tail"#;
        let stripped = strip_jsonc(raw).unwrap();
        assert_eq!(stripped, raw);
    }

    #[test]
    fn unicode_escape_in_double_string() {
        let raw = r#"{"u":"\u0041"}"#;
        let stripped = strip_jsonc(raw).unwrap();
        let v: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(v["u"], "A");
    }

    #[test]
    fn block_comment_to_eof() {
        let raw = "{\"a\":1}/*end";
        assert_eq!(strip_jsonc(raw), Err(JsoncError::UnterminatedComment));
        let closed = "{\"a\":1}/*ok*/";
        assert_eq!(strip_jsonc(closed).unwrap(), "{\"a\":1}");
    }

    #[test]
    fn double_quoted_trailing_backslash_is_unterminated() {
        assert_eq!(strip_jsonc("\"a\\"), Err(JsoncError::UnterminatedString));
    }

    #[test]
    fn single_quoted_trailing_backslash_is_unterminated() {
        assert_eq!(strip_jsonc("'a\\"), Err(JsoncError::UnterminatedString));
    }

    #[test]
    fn single_quoted_escape_pushes_following_byte_exactly() {
        assert_eq!(strip_jsonc(r"'a\nb'").unwrap(), r"'a\nb'");
        assert_eq!(strip_jsonc(r"'x\\y'").unwrap(), r"'x\\y'");
    }

    #[test]
    fn block_comment_ending_in_star_is_unterminated() {
        assert_eq!(strip_jsonc("/*x*"), Err(JsoncError::UnterminatedComment));
    }

    #[test]
    fn block_comment_inner_slash_not_terminator() {
        assert_eq!(strip_jsonc("{\"a\":1/* / */}").unwrap(), "{\"a\":1}");
    }

    #[test]
    fn trailing_comma_then_only_whitespace_to_eof() {
        assert_eq!(strip_jsonc("1,  ").unwrap(), "1,  ");
        assert_eq!(strip_jsonc("[1,\n").unwrap(), "[1,\n");
    }

    #[test]
    fn object_trailing_comma_before_close_brace() {
        let raw = "{ \"n\" : 1 ,\n\t  }";
        let stripped = strip_jsonc(raw).unwrap();
        assert_eq!(stripped.replace([' ', '\n', '\t'], ""), "{\"n\":1}");
    }
}
