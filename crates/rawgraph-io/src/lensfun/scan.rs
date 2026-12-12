//! A small tag scanner for the lensfun database XML.
//!
//! The database is plain XML without namespaces, CDATA or an internal DTD subset: elements with
//! attributes, text, comments and one `<!DOCTYPE ...>` line. The scanner turns the text into a flat
//! token list; it never panics and ignores whatever it does not understand (an unterminated tag
//! ends the scan).

/// One piece of the document.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Token {
    /// `<name a="b">`; `empty` for `<name a="b"/>`.
    Open { name: String, attrs: Vec<(String, String)>, empty: bool },
    /// `</name>`.
    Close(String),
    /// Text between tags, trimmed and unescaped; never empty.
    Text(String),
}

/// Replaces the five predefined entities and numeric character references.
pub(super) fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|&e| e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let ch = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => name
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| name.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Byte index of the `>` that ends the tag at the start of `s`, skipping quoted attribute values.
fn tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (i, b) in s.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            None => {}
        }
    }
    None
}

/// Attributes of a start tag body (everything after the element name).
fn attributes(mut s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    loop {
        s = s.trim_start();
        let Some(eq) = s.find('=') else { break };
        let key = s[..eq].trim();
        let after = s[eq + 1..].trim_start();
        let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
        let body = &after[1..];
        let Some(close) = body.find(quote) else { break };
        if !key.is_empty() {
            out.push((key.to_owned(), unescape(&body[..close])));
        }
        s = &body[close + 1..];
    }
    out
}

fn tag(body: &str) -> Option<Token> {
    if let Some(name) = body.strip_prefix('/') {
        return Some(Token::Close(name.trim().to_owned()));
    }
    let (body, empty) = match body.strip_suffix('/') {
        Some(b) => (b, true),
        None => (body, false),
    };
    let name_end = body.find(|c: char| c.is_whitespace()).unwrap_or(body.len());
    let name = &body[..name_end];
    if name.is_empty() {
        return None;
    }
    Some(Token::Open { name: name.to_owned(), attrs: attributes(&body[name_end..]), empty })
}

fn push_text(out: &mut Vec<Token>, text: &str) {
    let t = text.trim();
    if !t.is_empty() {
        out.push(Token::Text(unescape(t)));
    }
}

/// Splits `src` into tokens. Comments, the XML declaration and the DOCTYPE are dropped.
pub(super) fn tokenize(src: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut rest = src;
    while !rest.is_empty() {
        let Some(i) = rest.find('<') else {
            push_text(&mut out, rest);
            break;
        };
        push_text(&mut out, &rest[..i]);
        rest = &rest[i..];
        if let Some(after) = rest.strip_prefix("<!--") {
            match after.find("-->") {
                Some(e) => rest = &after[e + 3..],
                None => break,
            }
            continue;
        }
        let Some(end) = tag_end(rest) else { break };
        let body = &rest[1..end];
        rest = &rest[end + 1..];
        if body.starts_with('?') || body.starts_with('!') {
            continue;
        }
        if let Some(t) = tag(body) {
            out.push(t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_attributes_text_and_comments() {
        let t = tokenize(
            "<?xml version=\"1.0\"?>\n<!DOCTYPE a SYSTEM \"x.dtd\">\n<a k='1' j=\"2 > 1\"><!-- <b> -->\n <b/>text &amp; more &#215; &#xD7;</a>",
        );
        assert_eq!(
            t,
            vec![
                Token::Open { name: "a".into(), attrs: vec![("k".into(), "1".into()), ("j".into(), "2 > 1".into())], empty: false },
                Token::Open { name: "b".into(), attrs: vec![], empty: true },
                Token::Text("text & more \u{d7} \u{d7}".into()),
                Token::Close("a".into()),
            ]
        );
    }

    #[test]
    fn truncated_input_does_not_panic() {
        let src = "<a x=\"1\"><b y='2'/>t</a><c d=\"unterminated";
        for n in 0..src.len() {
            if src.is_char_boundary(n) {
                let _ = tokenize(&src[..n]);
            }
        }
        assert_eq!(unescape("a & b &bogus; &#99999999;"), "a & b &bogus; &#99999999;");
    }
}
