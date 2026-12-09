//! 3-level identifier tokenization matching `onec_vecgraph.chunking.search_tokens`.

use sha1::{Digest, Sha1};
use std::collections::HashSet;

#[inline]
fn is_alnum_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || ('\u{0410}'..='\u{042F}').contains(&c) // А-Я
        || ('\u{0430}'..='\u{044F}').contains(&c) // а-я
        || c == 'Ё'
        || c == 'ё'
}

#[inline]
fn is_ident_char(c: char) -> bool {
    is_alnum_char(c) || c == '_'
}

#[inline]
fn is_lower_char(c: char) -> bool {
    c.is_ascii_lowercase() || ('\u{0430}'..='\u{044F}').contains(&c) || c == 'ё'
}

#[inline]
fn is_upper_char(c: char) -> bool {
    c.is_ascii_uppercase() || ('\u{0410}'..='\u{042F}').contains(&c) || c == 'Ё'
}

#[inline]
fn is_camel_left(c: char) -> bool {
    is_lower_char(c) || c.is_ascii_digit()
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

/// Deterministic ASCII FTS5 source filter token (`src_<sha1(lower(source))[:12]>`).
/// Matches Python `text_search.source_tag(source_name)` bit-for-bit.
pub fn source_tag(source_name: &str) -> String {
    let low = lower_1c(source_name);
    let hash = Sha1::digest(low.as_bytes());
    let mut hex = String::with_capacity(16);
    hex.push_str("src_");
    for &b in &hash[..6] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    hex
}

/// Split identifiers into 3-level tokens:
/// 1) full identifier with `_` (`ДИТ_ЦенаБезДоставки`),
/// 2) `_`-delimited segments (`ДИТ`, `ЦенаБезДоставки`),
/// 3) CamelCase + acronym sub-words (`Цена`, `Без`, `Доставки`; `НДСРасчет` -> `НДС`, `Расчет`).
/// Case-insensitively deduplicated, order preserved.
pub fn search_tokens<'a, I>(sources: I) -> String
where
    I: IntoIterator<Item = Option<&'a str>>,
{
    let mut out: Vec<&'a str> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut add = |tok: &'a str| {
        if tok.is_empty() || !tok.chars().any(is_alnum_char) {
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
        // Split on non-identifier chars (`[^0-9A-Za-zА-Яа-яЁё_]+`)
        let mut start: Option<usize> = None;
        for (idx, ch) in src.char_indices() {
            if is_ident_char(ch) {
                if start.is_none() {
                    start = Some(idx);
                }
            } else if let Some(s) = start.take() {
                emit_ident(&src[s..idx], &mut add);
            }
        }
        if let Some(s) = start {
            emit_ident(&src[s..], &mut add);
        }
    }

    out.join(" ")
}

#[inline]
fn emit_ident<'a, F: FnMut(&'a str)>(ident: &'a str, add: &mut F) {
    if ident.is_empty() || !ident.chars().any(is_alnum_char) {
        return;
    }
    add(ident);
    if ident.contains('_') {
        for part in ident.split('_') {
            emit_camel_part(part, add);
        }
    } else {
        emit_camel_part(ident, add);
    }
}

#[inline]
fn emit_camel_part<'a, F: FnMut(&'a str)>(part: &'a str, add: &mut F) {
    if part.is_empty() {
        return;
    }
    add(part);
    // Split on:
    //   (?<=[a-zа-яё0-9])(?=[A-ZА-ЯЁ])
    //   | (?<=[A-ZА-ЯЁ])(?=[A-ZА-ЯЁ][a-zа-яё])
    let mut sub_start = 0usize;
    let mut prev: Option<char> = None;
    let mut iter = part.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if let Some(p) = prev {
            let next_ch = iter.peek().map(|&(_, c)| c);
            let split_camel = is_camel_left(p) && is_upper_char(ch);
            let split_acronym =
                is_upper_char(p) && is_upper_char(ch) && next_ch.is_some_and(is_lower_char);
            if split_camel || split_acronym {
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
    fn splits_camel_underscore_and_acronyms() {
        assert_eq!(
            search_tokens([Some("ПродажиТоваров"), Some("продажи_товаров")]),
            "ПродажиТоваров Продажи Товаров продажи_товаров"
        );
        assert_eq!(
            search_tokens([Some("ДИТ_ЦенаБезДоставки"), None]),
            "ДИТ_ЦенаБезДоставки ДИТ ЦенаБезДоставки Цена Без Доставки"
        );
        assert_eq!(
            search_tokens([Some("НДСРасчет HTTPЗапрос ТНВЭДКод"), None]),
            "НДСРасчет НДС Расчет HTTPЗапрос HTTP Запрос ТНВЭДКод ТНВЭД Код"
        );
        assert_eq!(
            search_tokens([Some("ОбщийМодуль.РассчитатьСебестоимость"), None]),
            "ОбщийМодуль Общий Модуль РассчитатьСебестоимость Рассчитать Себестоимость"
        );
        assert_eq!(search_tokens([Some("1C83Test"), Some("")]), "1C83Test 1 C83 Test");
        assert_eq!(search_tokens([Some("___"), Some("  ")]), "");
    }

    #[test]
    fn source_tag_is_deterministic_ascii() {
        let t1 = source_tag("ДИТ_РасширениеАдаптацияУТ");
        let t2 = source_tag("дит_расширениеадаптацияут");
        assert_eq!(t1, t2);
        assert!(t1.starts_with("src_"));
        assert_eq!(t1.len(), 16);
    }
}
