//! Sub-word identifier tokenization matching `onec_vecgraph.chunking.search_tokens`.

use std::collections::HashSet;

#[inline]
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || ('\u{0410}'..='\u{042F}').contains(&c) // А-Я
        || ('\u{0430}'..='\u{044F}').contains(&c) // а-я
        || c == 'Ё'
        || c == 'ё'
}

#[inline]
fn is_camel_left(c: char) -> bool {
    c.is_ascii_lowercase()
        || c.is_ascii_digit()
        || ('\u{0430}'..='\u{044F}').contains(&c)
        || c == 'ё'
}

#[inline]
fn is_camel_right(c: char) -> bool {
    c.is_ascii_uppercase() || ('\u{0410}'..='\u{042F}').contains(&c) || c == 'Ё'
}

/// Fast lowercase helper tailored for ASCII + Cyrillic (exact match to Python `.lower()`).
#[inline]
pub fn lower_1c(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'A'..='Z' => out.push((c as u8 + 32) as char),
            '\u{0410}'..='\u{042F}' => {
                // SAFETY: А..=Я (0x0410..=0x042F) + 0x20 = а..=я (0x0430..=0x044F)
                out.push(char::from_u32(c as u32 + 0x20).unwrap());
            }
            'Ё' => out.push('ё'),
            _ if c.is_ascii() || ('\u{0430}'..='\u{044F}').contains(&c) || c == 'ё' => out.push(c),
            _ => {
                for lc in c.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    out
}

/// Split identifiers into sub-word tokens (`ПродажиТоваров` -> `ПродажиТоваров Продажи Товаров`),
/// keeping the originals; case-insensitively deduplicated, order preserved.
pub fn search_tokens<'a, I>(sources: I) -> String
where
    I: IntoIterator<Item = Option<&'a str>>,
{
    let mut out: Vec<&'a str> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut add = |tok: &'a str| {
        if tok.is_empty() {
            return;
        }
        let low = lower_1c(tok);
        if !low.is_empty() && seen.insert(low) {
            out.push(tok);
        }
    };

    for src_opt in sources {
        let Some(src) = src_opt else {
            continue;
        };
        if src.is_empty() {
            continue;
        }
        // Split on non-word chars (`[^0-9A-Za-zА-Яа-яЁё]+`)
        let mut start: Option<usize> = None;
        for (idx, ch) in src.char_indices() {
            if is_word_char(ch) {
                if start.is_none() {
                    start = Some(idx);
                }
            } else if let Some(s) = start.take() {
                emit_part(&src[s..idx], &mut add);
            }
        }
        if let Some(s) = start {
            emit_part(&src[s..], &mut add);
        }
    }

    out.join(" ")
}

#[inline]
fn emit_part<'a, F: FnMut(&'a str)>(part: &'a str, add: &mut F) {
    if part.is_empty() {
        return;
    }
    add(part);
    // Split on CamelCase boundary: (?<=[a-zа-яё0-9])(?=[A-ZА-ЯЁ])
    let mut sub_start = 0usize;
    let mut prev: Option<char> = None;
    for (idx, ch) in part.char_indices() {
        if let Some(p) = prev {
            if is_camel_left(p) && is_camel_right(ch) {
                add(&part[sub_start..idx]);
                sub_start = idx;
            }
        }
        prev = Some(ch);
    }
    if sub_start > 0 {
        add(&part[sub_start..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_camel_and_deduplicates() {
        assert_eq!(
            search_tokens([Some("ПродажиТоваров"), Some("продажи_товаров")]),
            "ПродажиТоваров Продажи Товаров"
        );
        assert_eq!(
            search_tokens([Some("ОбщийМодуль.РассчитатьСебестоимость"), None]),
            "ОбщийМодуль Общий Модуль РассчитатьСебестоимость Рассчитать Себестоимость"
        );
        assert_eq!(search_tokens([Some("1C83Test"), Some("")]), "1C83Test 1 C83 Test");
    }
}
