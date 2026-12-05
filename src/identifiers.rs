//! Identifier boundaries shared by memory indexing and queries.

use unicode_normalization::UnicodeNormalization;

pub(crate) fn parts(text: &str) -> Vec<String> {
    let normalized: String = text.nfc().collect();
    let mut result = Vec::new();
    for word in normalized.split(|c: char| !c.is_alphanumeric()) {
        let chars: Vec<char> = word.chars().collect();
        let mut start = 0;
        for i in 1..chars.len() {
            let prev = chars[i - 1];
            let cur = chars[i];
            let boundary = prev.is_numeric() != cur.is_numeric()
                || (prev.is_lowercase() && cur.is_uppercase())
                || (prev.is_uppercase()
                    && cur.is_uppercase()
                    && chars.get(i + 1).is_some_and(|c| c.is_lowercase()));
            if boundary {
                result.push(chars[start..i].iter().collect::<String>().to_lowercase());
                start = i;
            }
        }
        if start < chars.len() {
            result.push(chars[start..].iter().collect::<String>().to_lowercase());
        }
    }
    result
}

pub(crate) fn index_parts(text: &str) -> String {
    let normalized: String = text.nfc().collect();
    normalized
        .split(|c: char| !c.is_alphanumeric())
        .flat_map(|word| {
            let split = parts(word);
            // Ordinary words already live in title/body; avoid doubling their weight.
            if split.len() > 1 {
                split
            } else {
                Vec::new()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn map_key(text: &str) -> String {
    text.nfc()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_boundaries() {
        for (input, expected) in [
            ("parseUserId", "parse user id"),
            ("HTTPServer", "http server"),
            ("userID2", "user id 2"),
            ("UserID", "user id"),
            ("parse_user-id", "parse user id"),
            ("XMLHttpRequest", "xml http request"),
            ("HTMLElem", "html elem"),
            ("v2Beta", "v 2 beta"),
            ("açãoÚtil", "ação útil"),
            ("açãoÚtil", "ação útil"),
        ] {
            assert_eq!(parts(input).join(" "), expected);
        }
        assert_eq!(index_parts("plain words parseUserId"), "parse user id");
    }
}
