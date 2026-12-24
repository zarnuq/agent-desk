//! Names and values as listings print them, and the words that make a press need a yes. Shared
//! by the browser verbs and the controls of native apps.

/// A name or value as the listings print it: quoted, on one line.
pub fn quote(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\n' | '\u{2028}' | '\u{2029}' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\\' => out.push_str("\\\\"),
            c if c == q => out.extend(['\\', c]),
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if unseen(c) => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// Characters that show nothing and reorder or hide what is around them. Emoji and some scripts
/// need the joiners, U+200C and U+200D.
fn unseen(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

/// What an app calls itself or its window, printed bare: one line, no control characters, not long.
pub fn tame(s: &str, chars: usize) -> String {
    cut(&squeeze(&s.replace(|c: char| c.is_control() || unseen(c), " ")), chars).to_owned()
}

pub fn squeeze(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn cut(s: &str, chars: usize) -> &str {
    s.char_indices().nth(chars).map_or(s, |(i, _)| &s[..i])
}

const RISKY: &[&str] = &[
    "delete", "remove", "erase", "purge", "destroy", "wipe", "discard", "permanently", "empty trash", "close account", "deactivate", "unsubscribe",
    "cancel subscription", "cancel plan", "cancel order", "trash", "recycle bin", "pay", "purchase", "buy", "place order", "checkout",
    "confirm order", "transfer", "send money",
];

/// Does pressing something of this name need --confirmed? It can lose data or spend money.
pub fn risky(name: &str) -> bool {
    has_word(name, RISKY)
}

/// One of WORDS in TEXT, as whole words.
pub fn has_word(text: &str, words: &[&str]) -> bool {
    let text = text.to_lowercase();
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    words.iter().any(|w| text.match_indices(w).any(|(i, _)| !word(text[..i].chars().next_back()) && !word(text[i + w.len()..].chars().next())))
}

pub fn on_off(value: &str) -> Option<bool> {
    match value.trim().to_lowercase().as_str() {
        "on" | "true" | "yes" | "checked" | "1" => Some(true),
        "off" | "false" | "no" | "unchecked" | "0" => Some(false),
        _ => None,
    }
}

/// %20 and the like.
pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// "s" unless there is one.
pub fn s(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risky_names_are_whole_words() {
        for yes in ["Delete", "Delete account…", "Pay now", "Move to trash", "Cancel subscription", "PLACE ORDER"] {
            assert!(risky(yes), "{yes}");
        }
        for no in ["Payload", "Cancel", "Undeleted", "Display", "Buyer's guide", "removed_items", ""] {
            assert!(!risky(no), "{no}");
        }
    }

    #[test]
    fn values_print_on_one_line() {
        assert_eq!((quote("it's"), quote("a\n'\"")), ("\"it's\"".into(), "'a\\n\\'\"'".into()));
        assert_eq!(quote("a\u{202e}b\u{1b}"), "'a\\u{202e}b\\x1b'");
        assert_eq!(tame(" a\nok\u{1b}[31m\u{200b} ", 6), "a ok [");
        assert_eq!((cut("æøå", 2), squeeze(" a \n b "), s(1), s(2)), ("æø", "a b".into(), "", "s"));
    }
}
