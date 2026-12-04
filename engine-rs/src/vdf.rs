//! Valve KeyValues text as used by Steam manifests and library lists.
//! Keep entry order: secondary libraries are scanned in the order Steam lists them.

use std::iter::Peekable;
use std::{ops::Range, str::CharIndices};

#[derive(Debug, PartialEq)]
pub enum Value {
    Text(String),
    Block(Block),
}

#[derive(Debug, Default, PartialEq)]
pub struct Block(pub Vec<(String, Value)>);

impl Block {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }
}

#[derive(Debug)]
enum Token {
    Text(String),
    Open,
    Close,
}

fn next(
    chars: &mut Peekable<CharIndices<'_>>,
) -> Result<Option<(Token, Range<usize>)>, &'static str> {
    while let Some((start, ch)) = chars.next() {
        match ch {
            ' ' | '\t' | '\r' | '\n' => continue,
            '/' if chars.next_if(|(_, ch)| *ch == '/').is_some() => {
                for (_, ch) in chars.by_ref() {
                    if ch == '\n' {
                        break;
                    }
                }
            }
            '{' => return Ok(Some((Token::Open, start..start + 1))),
            '}' => return Ok(Some((Token::Close, start..start + 1))),
            '"' => {
                let mut text = String::new();
                while let Some((offset, ch)) = chars.next() {
                    match ch {
                        '"' => return Ok(Some((Token::Text(text), start..offset + 1))),
                        '\\' => text.push(chars.next().ok_or("unterminated VDF escape")?.1),
                        _ => text.push(ch),
                    }
                }
                return Err("unterminated VDF string");
            }
            ch => {
                let mut text = String::from(ch);
                while let Some((_, ch)) =
                    chars.next_if(|(_, c)| !matches!(c, ' ' | '\t' | '\r' | '\n' | '"' | '{' | '}'))
                {
                    text.push(ch);
                }
                let end = start + text.len();
                return Ok(Some((Token::Text(text), start..end)));
            }
        }
    }
    Ok(None)
}

fn parse_block(
    chars: &mut Peekable<CharIndices<'_>>,
    depth: usize,
    unique: bool,
) -> Result<Block, &'static str> {
    if depth > 128 {
        return Err("VDF exceeds maximum nesting depth");
    }
    let mut block = Block::default();
    loop {
        let key = match next(chars)?.map(|(token, _)| token) {
            Some(Token::Text(key)) => key,
            Some(Token::Close) if depth > 0 => return Ok(block),
            None if depth == 0 => return Ok(block),
            _ => return Err("expected VDF key"),
        };
        let value = match next(chars)?.map(|(token, _)| token) {
            Some(Token::Text(text)) => Value::Text(text),
            Some(Token::Open) => Value::Block(parse_block(chars, depth + 1, unique)?),
            _ => return Err("expected VDF value"),
        };
        // Python's dict replaces an existing value without moving the key.
        if let Some((_, entry)) = block.0.iter_mut().find(|(name, _)| name == &key) {
            if unique {
                return Err("duplicate VDF key");
            }
            *entry = value;
        } else {
            block.0.push((key, value));
        }
    }
}

pub fn parse(text: &str) -> Result<Block, &'static str> {
    parse_block(
        &mut text
            .trim_start_matches('\u{feff}')
            .char_indices()
            .peekable(),
        0,
        false,
    )
}

pub(crate) fn parse_unique(text: &str) -> Result<Block, &'static str> {
    parse_block(
        &mut text
            .trim_start_matches('\u{feff}')
            .char_indices()
            .peekable(),
        0,
        true,
    )
}

pub(crate) type KeyValueSpans = (Range<usize>, Range<usize>);

/// Locate the value of a scoped key in an already validated document.
/// The first range is the key token; the second is the value token (or opening brace).
pub(crate) fn locate(text: &str, keys: &[&str]) -> Result<Option<KeyValueSpans>, &'static str> {
    fn search(
        chars: &mut Peekable<CharIndices<'_>>,
        keys: Option<&[&str]>,
        depth: usize,
    ) -> Result<Option<KeyValueSpans>, &'static str> {
        if depth > 128 {
            return Err("VDF exceeds maximum nesting depth");
        }
        loop {
            let (key, key_range) = match next(chars)? {
                Some((Token::Text(key), range)) => (key, range),
                Some((Token::Close, _)) if depth > 0 => return Ok(None),
                None if depth == 0 => return Ok(None),
                _ => return Err("expected VDF key"),
            };
            let (value, value_range) = next(chars)?.ok_or("expected VDF value")?;
            let remaining = keys
                .and_then(|keys| keys.split_first())
                .and_then(|(first, rest)| key.eq_ignore_ascii_case(first).then_some(rest));
            if remaining == Some(&[]) {
                return Ok(Some((key_range, value_range)));
            }
            match value {
                Token::Open => {
                    if let Some(found) = search(chars, remaining, depth + 1)? {
                        return Ok(Some(found));
                    }
                }
                Token::Text(_) => (),
                Token::Close => return Err("expected VDF value"),
            }
        }
    }
    let trimmed = text.trim_start_matches('\u{feff}');
    let offset = text.len() - trimmed.len();
    let shift = |r: Range<usize>| r.start + offset..r.end + offset;
    Ok(
        search(&mut trimmed.char_indices().peekable(), Some(keys), 0)?
            .map(|(key, value)| (shift(key), shift(value))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_steam_tokens_in_order_without_confusing_quoted_braces_with_blocks() {
        let document = parse(
            r#"// library paths
            libraryfolders { 8 { path "/games/库" } 2 { path "D:\\Steam" } }
            "label" "{" "label" "updated\"text"
        "#,
        )
        .unwrap();
        let Some(Value::Block(libraries)) = document.get("libraryfolders") else {
            panic!("missing libraries")
        };
        assert_eq!(
            libraries
                .0
                .iter()
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>(),
            ["8", "2"]
        );
        let Some(Value::Block(second)) = libraries.get("2") else {
            panic!("missing second library")
        };
        assert_eq!(second.get("path"), Some(&Value::Text(r"D:\Steam".into())));
        assert_eq!(
            document.get("label"),
            Some(&Value::Text("updated\"text".into()))
        );
        assert!(parse("AppState { name").is_err());
    }
}
