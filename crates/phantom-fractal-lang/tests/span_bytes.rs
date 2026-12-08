//! `span_bytes` (SPEC-w22 G1a): the one place a node's byte span is cut to
//! its source, so every extractor's span is inside the text and never
//! inverted.
use phantom_fractal_lang::span_bytes;

const SRC: &[u8] = b"abcdef";

#[test]
fn a_span_inside_the_source_is_returned_as_given() {
    assert_eq!(span_bytes(SRC, 0, 3), (0, 3), "a prefix");
    assert_eq!(span_bytes(SRC, 2, 6), (2, 6), "a suffix to the end");
    assert_eq!(span_bytes(SRC, 1, 4), (1, 4), "an interior span");
}

#[test]
fn an_empty_span_stays_empty() {
    assert_eq!(span_bytes(SRC, 0, 0), (0, 0), "the start");
    assert_eq!(span_bytes(SRC, 3, 3), (3, 3), "inside");
    assert_eq!(span_bytes(SRC, 6, 6), (6, 6), "exactly at the end");
}

#[test]
fn an_inverted_span_collapses_to_its_start() {
    assert_eq!(span_bytes(SRC, 4, 2), (4, 4), "end before start");
    assert_eq!(span_bytes(SRC, 1, 0), (1, 1), "end one before start");
}

#[test]
fn a_span_past_the_end_is_cut_to_the_source() {
    assert_eq!(span_bytes(SRC, 0, 99), (0, 6), "end past the end");
    assert_eq!(span_bytes(SRC, 5, 99), (5, 6), "start inside, end past");
    assert_eq!(span_bytes(SRC, 99, 99), (6, 6), "start past the end");
    assert_eq!(span_bytes(SRC, 99, 0), (6, 6), "start past, end before");
}

#[test]
fn an_empty_source_answers_an_empty_span() {
    assert_eq!(span_bytes(b"", 0, 0), (0, 0), "nothing to span");
    assert_eq!(span_bytes(b"", 4, 9), (0, 0), "anything at all");
}

#[test]
fn a_multibyte_span_lands_on_a_character_boundary() {
    // "é" is two bytes, so a two-byte span is the whole character.
    let text = "é";
    let src = text.as_bytes();
    let (start, end) = span_bytes(src, 0, 2);
    assert_eq!((start, end), (0, 2), "the whole character");
    let (start, end) = (
        usize::try_from(start).unwrap_or(0),
        usize::try_from(end).unwrap_or(0),
    );
    assert!(text.is_char_boundary(start) && text.is_char_boundary(end));
    // A span into the middle of it is cut back to the source length, never
    // past it, so the reply can slice the text without panicking.
    assert_eq!(
        span_bytes(src, 0, 9),
        (0, 2),
        "past the end of the character"
    );
}
