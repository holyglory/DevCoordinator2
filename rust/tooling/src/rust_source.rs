//! Lexical boundaries shared by the test catalog and repository checks.

/// At an apostrophe, distinguish a lifetime or loop label from a character.
pub(crate) fn lifetime(source: &str, at: usize) -> bool {
    let Some(rest) = source[at..].strip_prefix('\'') else {
        return false;
    };
    rest.chars().next().is_some_and(|ch| {
        (ch == '_' || ch.is_alphabetic()) && !rest[ch.len_utf8()..].starts_with('\'')
    })
}

/// Return the byte after a possibly nested block comment.
pub(crate) fn block_comment_end(bytes: &[u8], mut at: usize) -> usize {
    at += 2;
    let mut depth = 1;
    while at < bytes.len() && depth > 0 {
        if bytes[at..].starts_with(b"/*") {
            depth += 1;
            at += 2;
        } else if bytes[at..].starts_with(b"*/") {
            depth -= 1;
            at += 2;
        } else {
            at += 1;
        }
    }
    at
}

/// Raw string content and the byte following its closing delimiter.
pub(crate) fn raw_string(source: &str, at: usize) -> Option<(&str, usize)> {
    let rest = source[at..].strip_prefix('r')?;
    let quoted = rest.trim_start_matches('#');
    let body = quoted.strip_prefix('"')?;
    let hashes = &rest[..rest.len() - quoted.len()];
    let suffix = format!("\"{hashes}");
    Some(match body.split_once(&suffix) {
        Some((contents, tail)) => (contents, source.len() - tail.len()),
        None => (body, source.len()),
    })
}
