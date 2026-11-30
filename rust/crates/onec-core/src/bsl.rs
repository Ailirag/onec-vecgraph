//! Fast, exact BSL (1C:Enterprise) module parser matching `onec_vecgraph.bsl.parser`.
//!
//! Single-pass byte-level string/comment stripper + zero-regex lexical scanner for
//! procedures/functions, directives, extension overrides, regions, and call sites.

use serde::{Deserialize, Serialize};

use crate::tokens::lower_1c;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub qualifier: Option<String>,
    pub method: String,
    pub line: usize, // 1-based absolute line in module (0 = unknown)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Routine {
    pub name: String,
    pub kind: String, // "Procedure" | "Function"
    pub export: bool,
    pub start_line: usize,
    pub end_line: usize,
    pub region: Option<String>,
    pub directive: Option<String>,
    pub override_mode: Option<String>,
    pub override_target: Option<String>,
    pub unterminated: bool,
    pub calls: Vec<Call>,
}

const DECL_MAX_LINES: usize = 30;

#[inline]
fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic()
        || c == '_'
        || ('\u{0410}'..='\u{042F}').contains(&c) // А-Я
        || ('\u{0430}'..='\u{044F}').contains(&c) // а-я
        || c == 'Ё'
        || c == 'ё'
}

#[inline]
fn is_ident_continue(c: char) -> bool {
    is_ident_start(c) || c.is_ascii_digit()
}

#[inline]
fn is_directive_letter(c: char) -> bool {
    c.is_ascii_alphabetic()
        || ('\u{0410}'..='\u{042F}').contains(&c)
        || ('\u{0430}'..='\u{044F}').contains(&c)
        || c == 'Ё'
        || c == 'ё'
}

#[inline]
fn is_word_boundary_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Case-insensitive check against the 54 BSL keywords excluded from call extraction.
fn is_keyword(s: &str) -> bool {
    // Fast length pre-filter (shortest keyword is "И" = 2 UTF-8 bytes or "If" = 2, longest is 34 bytes)
    if s.len() < 2 || s.len() > 36 {
        return false;
    }
    let low = lower_1c(s);
    matches!(
        low.as_str(),
        "если"
            | "тогда"
            | "иначеесли"
            | "иначе"
            | "конецесли"
            | "для"
            | "каждого"
            | "из"
            | "по"
            | "цикл"
            | "конеццикла"
            | "пока"
            | "возврат"
            | "новый"
            | "прервать"
            | "продолжить"
            | "попытка"
            | "исключение"
            | "конецпопытки"
            | "и"
            | "или"
            | "не"
            | "истина"
            | "ложь"
            | "неопределено"
            | "перейти"
            | "выполнить"
            | "вызватьисключение"
            | "процедура"
            | "функция"
            | "if"
            | "then"
            | "elsif"
            | "else"
            | "endif"
            | "for"
            | "each"
            | "in"
            | "to"
            | "do"
            | "while"
            | "enddo"
            | "return"
            | "new"
            | "break"
            | "continue"
            | "try"
            | "except"
            | "endtry"
            | "and"
            | "or"
            | "not"
            | "true"
            | "false"
            | "undefined"
            | "goto"
            | "execute"
            | "raise"
    )
}

fn override_mode(name_low: &str) -> Option<&'static str> {
    match name_low {
        "вместо" | "around" => Some("Вместо"),
        "перед" | "before" => Some("Перед"),
        "после" | "after" => Some("После"),
        "изменениеиконтроль" | "changeandvalidate" => Some("ИзменениеИКонтроль"),
        _ => None,
    }
}

/// Replace string literals and `//` comments with spaces (preserving newlines).
///
/// Exact byte-level port of `onec_vecgraph.bsl.parser.strip_comments_strings`:
/// handles multiline 1C strings (`|` continuation), `//` comments between multiline string parts,
/// `""` escaped quotes, and drops unterminated strings at end-of-line so they never eat the file.
pub fn strip_comments_strings(text: &str) -> String {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = Vec::with_capacity(n);
    let mut i = 0usize;
    let mut in_str = false;

    while i < n {
        let b = bytes[i];
        if in_str {
            if b == b'\n' {
                out.push(b'\n');
                i += 1;
                let mut j = i;
                while j < n && (bytes[j] == b' ' || bytes[j] == b'\t') {
                    j += 1;
                }
                if j + 1 < n && bytes[j] == b'/' && bytes[j + 1] == b'/' {
                    let mut end = j + 2;
                    while end < n && bytes[end] != b'\n' {
                        end += 1;
                    }
                    // Emit 1 space per Unicode codepoint in i..end (skipping UTF-8 continuation bytes)
                    for &cb in &bytes[i..end] {
                        if (cb & 0xC0) != 0x80 {
                            out.push(b' ');
                        }
                    }
                    i = end;
                } else if !(j < n && bytes[j] == b'|') {
                    in_str = false;
                }
                continue;
            }
            if b == b'"' {
                if i + 1 < n && bytes[i + 1] == b'"' {
                    out.push(b' ');
                    out.push(b' ');
                    i += 2;
                    continue;
                }
                in_str = false;
                out.push(b' ');
            } else if (b & 0xC0) != 0x80 {
                out.push(b' ');
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push(b' ');
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            i += 2;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        out.push(b);
        i += 1;
    }

    // SAFETY: input is valid UTF-8 and we only replaced/dropped ASCII delimiters (`"`, `//`)
    // or replaced full UTF-8 codepoints inside strings with ASCII spaces.
    unsafe { String::from_utf8_unchecked(out) }
}

/// Skip leading Unicode whitespace, returning byte offset.
#[inline]
fn skip_ws(s: &str, mut pos: usize) -> usize {
    for (rel, ch) in s[pos..].char_indices() {
        if !ch.is_whitespace() {
            return pos + rel;
        }
    }
    pos = s.len();
    pos
}

/// Scan an identifier starting at `pos`, returning `Some((ident_str, end_pos))`.
#[inline]
fn scan_ident(s: &str, pos: usize) -> Option<(&str, usize)> {
    let slice = &s[pos..];
    let mut chars = slice.char_indices();
    let (_, first) = chars.next()?;
    if !is_ident_start(first) {
        return None;
    }
    for (rel, ch) in chars {
        if !is_ident_continue(ch) {
            return Some((&slice[..rel], pos + rel));
        }
    }
    Some((slice, s.len()))
}

/// Match `^\s*&([A-Za-zА-Яа-яЁё]+)\s*(?:\(\s*"([^"]*)"\s*\))?`
fn match_directive(raw_line: &str) -> Option<(&str, Option<&str>)> {
    let mut pos = skip_ws(raw_line, 0);
    if !raw_line[pos..].starts_with('&') {
        return None;
    }
    pos += 1;
    let start = pos;
    let mut end = start;
    for (rel, ch) in raw_line[start..].char_indices() {
        if !is_directive_letter(ch) {
            end = start + rel;
            break;
        }
        end = start + rel + ch.len_utf8();
    }
    if end == start {
        return None;
    }
    let name = &raw_line[start..end];

    // Optional `(\s*"([^"]*)"\s*)`
    let after_ws = skip_ws(raw_line, end);
    let mut arg: Option<&str> = None;
    if raw_line[after_ws..].starts_with('(') {
        let p1 = skip_ws(raw_line, after_ws + 1);
        if raw_line[p1..].starts_with('"') {
            let q_start = p1 + 1;
            if let Some(q_rel) = raw_line[q_start..].find('"') {
                let q_end = q_start + q_rel;
                let p2 = skip_ws(raw_line, q_end + 1);
                if raw_line[p2..].starts_with(')') {
                    arg = Some(&raw_line[q_start..q_end]);
                }
            }
        }
    }
    Some((name, arg))
}

/// Match `^\s*#(?:Область|Region)\s+({_IDENT})`
fn match_region_start(line: &str) -> Option<&str> {
    let mut pos = skip_ws(line, 0);
    if !line[pos..].starts_with('#') {
        return None;
    }
    pos += 1;
    let (kw, kw_end) = scan_ident(line, pos)?;
    let low = lower_1c(kw);
    if low != "область" && low != "region" {
        return None;
    }
    let after_ws = skip_ws(line, kw_end);
    if after_ws == kw_end {
        return None; // requires at least one whitespace
    }
    let (region_name, _) = scan_ident(line, after_ws)?;
    Some(region_name)
}

/// Match `^\s*#(?:КонецОбласти|EndRegion)\b`
fn match_region_end(line: &str) -> bool {
    let mut pos = skip_ws(line, 0);
    if !line[pos..].starts_with('#') {
        return false;
    }
    pos += 1;
    let Some((kw, kw_end)) = scan_ident(line, pos) else {
        return false;
    };
    let low = lower_1c(kw);
    if low != "конецобласти" && low != "endregion" {
        return false;
    }
    // Word boundary check
    line[kw_end..]
        .chars()
        .next()
        .map_or(true, |c| !is_word_boundary_char(c))
}

/// Match `^\s*(Процедура|Функция|Procedure|Function)\s+({_IDENT})\s*\((.*)$`
/// Returns `(is_function, name, tail_start_offset_after_open_paren)`.
fn match_decl(line: &str) -> Option<(bool, &str, usize)> {
    let pos = skip_ws(line, 0);
    let (kw, kw_end) = scan_ident(line, pos)?;
    let is_func = match lower_1c(kw).as_str() {
        "функция" | "function" => true,
        "процедура" | "procedure" => false,
        _ => return None,
    };
    let name_start = skip_ws(line, kw_end);
    if name_start == kw_end {
        return None;
    }
    let (name, name_end) = scan_ident(line, name_start)?;
    let paren_pos = skip_ws(line, name_end);
    if !line[paren_pos..].starts_with('(') {
        return None;
    }
    Some((is_func, name, paren_pos + 1))
}

/// Check `re.search(r"\)\s*(Экспорт|Export)\b", decl_text, re.IGNORECASE)`
fn has_export_after_paren(decl_text: &str) -> bool {
    let mut search_from = 0usize;
    while let Some(rel) = decl_text[search_from..].find(')') {
        let after = skip_ws(decl_text, search_from + rel + 1);
        if let Some((word, word_end)) = scan_ident(decl_text, after) {
            let low = lower_1c(word);
            if (low == "экспорт" || low == "export")
                && decl_text[word_end..]
                    .chars()
                    .next()
                    .map_or(true, |c| !is_word_boundary_char(c))
            {
                return true;
            }
        }
        search_from = search_from + rel + 1;
    }
    false
}

/// Match `(?:^|;)\s*(КонецПроцедуры|КонецФункции|EndProcedure|EndFunction)\b`
/// Returns the byte offset of the match start (0 for `^`, or index of `;`).
fn find_end_keyword(line: &str) -> Option<usize> {
    let check_at = |anchor: usize, after_anchor: usize| -> bool {
        let p = skip_ws(line, after_anchor);
        let Some((kw, kw_end)) = scan_ident(line, p) else {
            return false;
        };
        let low = lower_1c(kw);
        let is_end = matches!(
            low.as_str(),
            "конецпроцедуры" | "конецфункции" | "endprocedure" | "endfunction"
        );
        if !is_end {
            return false;
        }
        let _ = anchor;
        line[kw_end..]
            .chars()
            .next()
            .map_or(true, |c| !is_word_boundary_char(c))
    };

    if check_at(0, 0) {
        return Some(0);
    }
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == b';' {
            if check_at(pos, pos + 1) {
                return Some(pos);
            }
        }
        pos += 1;
    }
    None
}

/// Extract every call site `(?:(IDENT)\s*\.\s*)?(IDENT)\s*\(` from a cleaned routine body in O(N).
fn find_calls(body: &str, body_start_line: usize) -> Vec<Call> {
    let mut calls = Vec::new();
    let bytes = body.as_bytes();
    let n = bytes.len();
    let mut pos = 0usize;
    let mut cur_line = body_start_line;

    // Advance `pos` to `target`, counting newlines passed along the way.
    #[inline]
    fn advance_counting(bytes: &[u8], pos: &mut usize, cur_line: &mut usize, target: usize, track: bool) {
        if track {
            for &b in &bytes[*pos..target] {
                if b == b'\n' {
                    *cur_line += 1;
                }
            }
        }
        *pos = target;
    }

    let track = body_start_line > 0;

    while pos < n {
        let b = bytes[pos];
        if b == b'\n' {
            if track {
                cur_line += 1;
            }
            pos += 1;
            continue;
        }
        // Fast ASCII non-ident skip
        if b < 0x80 && !(b.is_ascii_alphabetic() || b == b'_') {
            pos += 1;
            continue;
        }

        let Some((id1, id1_end)) = scan_ident(body, pos) else {
            // Non-ASCII non-ident char: step by its UTF-8 char length
            let ch_len = body[pos..].chars().next().map_or(1, char::len_utf8);
            pos += ch_len;
            continue;
        };

        let id1_line = if track { cur_line } else { 0 };
        let after_id1 = skip_ws(body, id1_end);

        if after_id1 < n && bytes[after_id1] == b'(' {
            if !is_keyword(id1) {
                calls.push(Call {
                    qualifier: None,
                    method: id1.to_string(),
                    line: id1_line,
                });
            }
            advance_counting(bytes, &mut pos, &mut cur_line, after_id1 + 1, track);
            continue;
        }

        if after_id1 < n && bytes[after_id1] == b'.' {
            let after_dot = skip_ws(body, after_id1 + 1);
            if let Some((id2, id2_end)) = scan_ident(body, after_dot) {
                let after_id2 = skip_ws(body, id2_end);
                if after_id2 < n && bytes[after_id2] == b'(' {
                    if !is_keyword(id2) {
                        let qual = if is_keyword(id1) {
                            None
                        } else {
                            Some(id1.to_string())
                        };
                        calls.push(Call {
                            qualifier: qual,
                            method: id2.to_string(),
                            line: id1_line,
                        });
                    }
                    advance_counting(bytes, &mut pos, &mut cur_line, after_id2 + 1, track);
                    continue;
                }
            }
            // Did NOT end in `(`, e.g. `A.B.C()`: advance only past `id1` and `.` so `B.C()` is matched next!
            advance_counting(bytes, &mut pos, &mut cur_line, after_id1 + 1, track);
            continue;
        }

        // Neither `(` nor `.` follows id1
        advance_counting(bytes, &mut pos, &mut cur_line, id1_end, track);
    }

    calls
}

#[inline]
fn paren_delta(s: &str) -> isize {
    let mut d = 0isize;
    for &b in s.as_bytes() {
        if b == b'(' {
            d += 1;
        } else if b == b')' {
            d -= 1;
        }
    }
    d
}

/// Parse a BSL module into routines and call sites — 1:1 semantic parity with Python `parse_module`.
pub fn parse_module(text: &str) -> Vec<Routine> {
    let clean = strip_comments_strings(text);
    let lines: Vec<&str> = clean.split('\n').collect();
    let raw_lines: Vec<&str> = text.split('\n').collect();

    let mut routines: Vec<Routine> = Vec::new();
    let mut current: Option<Routine> = None;
    let mut body_start = 0usize;
    let mut region: Option<String> = None;
    let mut pending_directive: Option<String> = None;
    let mut pending_override: Option<(String, Option<String>)> = None;
    let mut body_buf = String::new();
    let mut decl_buf = String::new();

    for idx in 0..lines.len() {
        let line = lines[idx];
        if current.is_none() {
            if let Some((dname, darg)) = match_directive(raw_lines[idx]) {
                let dlow = lower_1c(dname);
                if let Some(mode) = override_mode(&dlow) {
                    pending_override = Some((mode.to_string(), darg.map(str::to_string)));
                } else {
                    pending_directive = Some(dname.to_string());
                }
                continue;
            }
            if let Some(reg) = match_region_start(line) {
                region = Some(reg.to_string());
                continue;
            }
            if match_region_end(line) {
                region = None;
                continue;
            }
            if let Some((is_func, name, tail_offset)) = match_decl(line) {
                decl_buf.clear();
                decl_buf.push_str(line);
                let mut depth = paren_delta(line);
                let mut scan = idx;
                while depth > 0 && scan + 1 < lines.len() && scan - idx < DECL_MAX_LINES {
                    scan += 1;
                    decl_buf.push(' ');
                    decl_buf.push_str(lines[scan]);
                    depth += paren_delta(lines[scan]);
                }
                let export = has_export_after_paren(&decl_buf);
                let (ov_mode, ov_target) = match pending_override.take() {
                    Some((m, t)) => (Some(m), t),
                    None => (None, None),
                };
                let mut rt = Routine {
                    name: name.to_string(),
                    kind: if is_func {
                        "Function".to_string()
                    } else {
                        "Procedure".to_string()
                    },
                    export,
                    start_line: idx + 1,
                    end_line: idx + 1,
                    region: region.clone(),
                    directive: pending_directive.take(),
                    override_mode: ov_mode,
                    override_target: ov_target,
                    unterminated: false,
                    calls: Vec::new(),
                };
                body_start = scan + 1;
                let tail = if scan == idx {
                    &lines[scan][tail_offset..]
                } else {
                    lines[scan]
                };
                if let Some(em_start) = find_end_keyword(tail) {
                    rt.end_line = scan + 1;
                    rt.calls = find_calls(&tail[..em_start], scan + 1);
                    routines.push(rt);
                } else {
                    current = Some(rt);
                }
            }
        } else if let Some(em_start) = find_end_keyword(line) {
            let mut rt = current.take().unwrap();
            rt.end_line = idx + 1;
            body_buf.clear();
            let mut first = true;
            if body_start < idx {
                for l in &lines[body_start..idx] {
                    if !first {
                        body_buf.push('\n');
                    }
                    first = false;
                    body_buf.push_str(l);
                }
            }
            if !first {
                body_buf.push('\n');
            }
            body_buf.push_str(&line[..em_start]);
            rt.calls = find_calls(&body_buf, body_start + 1);
            routines.push(rt);
        }
    }

    if let Some(mut rt) = current.take() {
        rt.end_line = lines.len();
        body_buf.clear();
        if body_start < lines.len() {
            for (k, l) in lines[body_start..].iter().enumerate() {
                if k > 0 {
                    body_buf.push('\n');
                }
                body_buf.push_str(l);
            }
        }
        rt.calls = find_calls(&body_buf, body_start + 1);
        rt.unterminated = true;
        routines.push(rt);
    }

    routines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_routines_calls_and_overrides() {
        let src = r#"
#Область Главное
&НаСервере
&Вместо("ПередЗаписью")
Процедура Запустить(А,
    Б) Экспорт
    Помощник();
    ОбщийМодуль.Сделать(Параметр);
    // ЛишнийВызов()
    Т = "строка с ВызовВСтроке()";
    А.Б.Цепочка();
КонецПроцедуры
#КонецОбласти

Функция Х() Возврат 1; КонецФункции

Процедура ОднострочныйКонец()
    Если Истина Тогда Б(); КонецЕсли;КонецПроцедуры
"#;
        let rts = parse_module(src);
        assert_eq!(rts.len(), 3);
        assert_eq!(rts[0].name, "Запустить");
        assert!(rts[0].export);
        assert_eq!(rts[0].region.as_deref(), Some("Главное"));
        assert_eq!(rts[0].directive.as_deref(), Some("НаСервере"));
        assert_eq!(rts[0].override_mode.as_deref(), Some("Вместо"));
        assert_eq!(rts[0].override_target.as_deref(), Some("ПередЗаписью"));
        let methods: Vec<(&Option<String>, &str)> = rts[0]
            .calls
            .iter()
            .map(|c| (&c.qualifier, c.method.as_str()))
            .collect();
        assert_eq!(
            methods,
            vec![
                (&None, "Помощник"),
                (&Some("ОбщийМодуль".to_string()), "Сделать"),
                (&Some("Б".to_string()), "Цепочка"),
            ]
        );
        assert_eq!(rts[1].name, "Х");
        assert_eq!(rts[1].end_line, rts[1].start_line);
        assert_eq!(rts[2].name, "ОднострочныйКонец");
        assert_eq!(rts[2].calls.len(), 1);
        assert_eq!(rts[2].calls[0].method, "Б");
    }

    #[test]
    fn handles_commented_multiline_string() {
        let src = "Процедура Первая()\n    Т = \"Колонки:\n        //|СтароеПоле\");\n        |НовоеПоле\");\n    Сообщить(Т);\nКонецПроцедуры\n\nФункция Вторая() Экспорт\n    Возврат 1;\nКонецФункции\n";
        let rts = parse_module(src);
        assert_eq!(rts.len(), 2);
        assert_eq!(rts[0].end_line, 6);
        assert!(rts[1].export);
    }
}
