//! Parallel SQLite FTS5 + symbols/calls indexer producing exact schema v9 DBs
//! bit-for-bit compatible with `onec_vecgraph.lite.fts.FtsIndex`.

use chrono::Local;
use rayon::prelude::*;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::bsl;
use crate::configurator;
use crate::edt;
use crate::tokens::{lower_1c, search_tokens, source_tag};
use crate::walk::{
    describe_bsl_path, list_objects, path_mtime, source_of_path, walk_bsl_files, IndexSource,
};
use crate::xml_dom::read_text_universal;

pub const SCHEMA_VERSION: i32 = 10;
const BODY_CAP_CHARS: usize = 40_000;
const DOC_HEAD_LINES: usize = 40;
const CHUNK_SIZE: usize = 512;
const LOCK_HEARTBEAT_SECS: u64 = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildStats {
    pub files_added: usize,
    pub files_updated: usize,
    pub files_removed: usize,
    pub units_written: usize,
    pub total_units: i64,
    pub total_files: i64,
    pub total_symbols: i64,
    pub total_calls: i64,
    pub seconds: f64,
    pub scan: String,
}

#[derive(Debug, Clone)]
pub struct BuildMeta {
    pub root_str: String,
    pub sources_json: String,
    pub heads_json: String,
    pub dirty_json: String,
    pub lock_path: Option<PathBuf>,
    pub full_walk: bool,
    pub scan_label: String,
}

struct FtsUnitRow {
    exact_name: String,
    title: String,
    tokens: String,
    documentation: String,
    body: String,
    source_tag: String,
    display: String,
    unit: &'static str,
    source: String,
    object: String,
    path: String,
    line: i64,
}

struct CallRow {
    method_low: String,
    qualifier: Option<String>,
    qualifier_low: Option<String>,
    line: i64,
}

struct SymbolRow {
    source: String,
    object: String,
    module: String,
    name: String,
    name_low: String,
    object_low: String,
    start_line: i64,
    end_line: i64,
    export: i64,
    directive: Option<String>,
    override_mode: Option<String>,
    override_target: Option<String>,
    override_target_low: Option<String>,
    calls: Vec<CallRow>,
}

struct PreparedFile {
    key: String,
    mtime: f64,
    kind: &'static str, // "bsl" | "meta"
    is_new: bool,
    units: Vec<FtsUnitRow>,
    symbols: Vec<SymbolRow>,
}

fn cap_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        None => s.to_string(),
        Some((idx, _)) => s[..idx].to_string(),
    }
}

fn join_lines_capped(lines: &[&str], max_chars: usize) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut chars_left = max_chars;
    for (i, line) in lines.iter().enumerate() {
        if chars_left == 0 {
            break;
        }
        if i > 0 {
            out.push('\n');
            chars_left -= 1;
            if chars_left == 0 {
                break;
            }
        }
        let line_chars = line.chars().count();
        if line_chars <= chars_left {
            out.push_str(line);
            chars_left -= line_chars;
        } else {
            out.push_str(&cap_chars(line, chars_left));
            chars_left = 0;
        }
    }
    out
}

fn touch_lock(lock_path: Option<&Path>) {
    let Some(p) = lock_path else {
        return;
    };
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(p) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn open_connection(db_path: &Path) -> Result<Connection, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create dir {}: {}", parent.display(), e))?;
    }
    let con = Connection::open(db_path)
        .map_err(|e| format!("SQLite open {}: {}", db_path.display(), e))?;
    con.busy_timeout(Duration::from_secs(30))
        .map_err(|e| format!("SQLite busy_timeout: {}", e))?;
    con.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA temp_store=MEMORY;
         PRAGMA cache_size=-65536;",
    )
    .map_err(|e| format!("SQLite pragmas: {}", e))?;
    Ok(con)
}

const CREATE_SECONDARY_INDEXES_SQL: &str = "
CREATE INDEX IF NOT EXISTS unit_map_path ON unit_map(path);
CREATE INDEX IF NOT EXISTS symbols_name ON symbols(name_low);
CREATE INDEX IF NOT EXISTS symbols_path ON symbols(path);
CREATE INDEX IF NOT EXISTS symbols_object ON symbols(object_low);
CREATE INDEX IF NOT EXISTS symbols_obj_name ON symbols(object_low, name_low);
CREATE INDEX IF NOT EXISTS symbols_override ON symbols(override_target_low);
CREATE INDEX IF NOT EXISTS calls_qualifier ON calls(qualifier_low);
CREATE INDEX IF NOT EXISTS calls_method ON calls(method_low);
CREATE INDEX IF NOT EXISTS calls_caller ON calls(caller_id);
";

const DROP_SECONDARY_INDEXES_SQL: &str = "
DROP INDEX IF EXISTS unit_map_path;
DROP INDEX IF EXISTS symbols_name;
DROP INDEX IF EXISTS symbols_path;
DROP INDEX IF EXISTS symbols_object;
DROP INDEX IF EXISTS symbols_obj_name;
DROP INDEX IF EXISTS symbols_override;
DROP INDEX IF EXISTS calls_qualifier;
DROP INDEX IF EXISTS calls_method;
DROP INDEX IF EXISTS calls_caller;
";

pub fn ensure_schema(con: &Connection) -> Result<(), String> {
    let ver: i32 = con
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| format!("PRAGMA user_version: {}", e))?;
    if ver == SCHEMA_VERSION {
        return Ok(());
    }
    con.execute_batch(&format!(
        "
        DROP TABLE IF EXISTS units;
        DROP TABLE IF EXISTS units_routine;
        DROP TABLE IF EXISTS units_object;
        DROP TABLE IF EXISTS symbol_trigrams;
        DROP TABLE IF EXISTS unit_map;
        DROP TABLE IF EXISTS files;
        DROP TABLE IF EXISTS meta;
        DROP TABLE IF EXISTS calls;
        DROP TABLE IF EXISTS symbols;
        CREATE VIRTUAL TABLE units_routine USING fts5(
            exact_name, title, tokens, documentation, body, source_tag,
            display UNINDEXED, source UNINDEXED, object UNINDEXED,
            path UNINDEXED, line UNINDEXED,
            tokenize=\"unicode61 remove_diacritics 2 tokenchars '_'\"
        );
        CREATE VIRTUAL TABLE units_object USING fts5(
            exact_name, title, tokens, documentation, body, source_tag,
            display UNINDEXED, source UNINDEXED, object UNINDEXED,
            path UNINDEXED, line UNINDEXED,
            tokenize=\"unicode61 remove_diacritics 2 tokenchars '_'\"
        );
        CREATE TABLE unit_map(path TEXT NOT NULL, tbl TEXT NOT NULL, rowid_ref INTEGER NOT NULL);
        CREATE INDEX unit_map_path ON unit_map(path);
        CREATE TABLE files(path TEXT PRIMARY KEY, mtime REAL NOT NULL, kind TEXT NOT NULL);
        CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE symbols(
            id INTEGER PRIMARY KEY,
            path TEXT NOT NULL, source TEXT NOT NULL, object TEXT NOT NULL, module TEXT NOT NULL,
            name TEXT NOT NULL, name_low TEXT NOT NULL, object_low TEXT NOT NULL,
            start_line INTEGER NOT NULL, end_line INTEGER NOT NULL, export INTEGER NOT NULL,
            directive TEXT,
            override_mode TEXT, override_target TEXT, override_target_low TEXT
        );
        CREATE INDEX symbols_name ON symbols(name_low);
        CREATE INDEX symbols_path ON symbols(path);
        CREATE INDEX symbols_object ON symbols(object_low);
        CREATE INDEX symbols_obj_name ON symbols(object_low, name_low);
        CREATE INDEX symbols_override ON symbols(override_target_low);
        CREATE VIRTUAL TABLE symbol_trigrams USING fts5(
            name, object,
            tokenize='trigram'
        );
        CREATE TABLE calls(
            caller_id INTEGER NOT NULL, method_low TEXT NOT NULL,
            qualifier TEXT, qualifier_low TEXT, line INTEGER NOT NULL
        );
        CREATE INDEX calls_qualifier ON calls(qualifier_low);
        CREATE INDEX calls_method ON calls(method_low);
        CREATE INDEX calls_caller ON calls(caller_id);
        PRAGMA user_version={};
        ",
        SCHEMA_VERSION
    ))
    .map_err(|e| format!("ensure_schema: {}", e))?;
    Ok(())
}

fn prepare_bsl_file(
    sources: &[IndexSource],
    path: &Path,
    key: String,
    mtime: f64,
    is_new: bool,
) -> PreparedFile {
    let (src_name, rel) = source_of_path(sources, path);
    let (_kind, obj_fqn, module) = describe_bsl_path(&rel);
    let text = read_text_universal(path).unwrap_or_default();
    let routines = bsl::parse_module(&text);

    // Match Python `text.splitlines()` (drops a single trailing empty line after trailing `\n`).
    let trimmed = text.strip_suffix('\n').unwrap_or(&text);
    let lines: Vec<&str> = if trimmed.is_empty() && text.is_empty() {
        Vec::new()
    } else {
        trimmed.split('\n').collect()
    };

    let obj_low = lower_1c(&obj_fqn);
    let mut units = Vec::with_capacity(routines.len());
    let mut symbols = Vec::with_capacity(routines.len());
    let mut prev_end = 0usize;

    for rt in routines {
        let start_idx = rt.start_line.saturating_sub(1).min(lines.len());
        let end_idx = rt.end_line.min(lines.len());
        let head_from = prev_end.max(start_idx.saturating_sub(DOC_HEAD_LINES)).min(start_idx);

        let documentation = join_lines_capped(&lines[head_from..start_idx], BODY_CAP_CHARS);
        let body = join_lines_capped(&lines[start_idx..end_idx], BODY_CAP_CHARS);
        let exact_name = rt.name.clone();
        let title = search_tokens([Some(rt.name.as_str())]);
        let tokens = search_tokens([
            Some(rt.name.as_str()),
            Some(obj_fqn.as_str()),
            Some(module.as_str()),
            rt.region.as_deref(),
        ]);
        let src_tag = source_tag(&src_name);

        units.push(FtsUnitRow {
            exact_name,
            title,
            tokens,
            documentation,
            body,
            source_tag: src_tag,
            display: rt.name.clone(),
            unit: "routine",
            source: src_name.clone(),
            object: obj_fqn.clone(),
            path: rel.clone(),
            line: rt.start_line as i64,
        });

        let calls: Vec<CallRow> = rt
            .calls
            .into_iter()
            .map(|c| {
                let qlow = c.qualifier.as_deref().map(lower_1c).filter(|s| !s.is_empty());
                CallRow {
                    method_low: lower_1c(&c.method),
                    qualifier: c.qualifier,
                    qualifier_low: qlow,
                    line: c.line as i64,
                }
            })
            .collect();

        let ov_target_low = rt
            .override_target
            .as_deref()
            .map(lower_1c)
            .filter(|s| !s.is_empty());

        symbols.push(SymbolRow {
            source: src_name.clone(),
            object: obj_fqn.clone(),
            module: module.clone(),
            name_low: lower_1c(&rt.name),
            name: rt.name,
            object_low: obj_low.clone(),
            start_line: rt.start_line as i64,
            end_line: rt.end_line as i64,
            export: if rt.export { 1 } else { 0 },
            directive: rt.directive,
            override_mode: rt.override_mode,
            override_target: rt.override_target,
            override_target_low: ov_target_low,
            calls,
        });

        prev_end = rt.end_line;
    }

    PreparedFile {
        key,
        mtime,
        kind: "bsl",
        is_new,
        units,
        symbols,
    }
}

fn prepare_meta_file(
    sources: &[IndexSource],
    src_idx: usize,
    fqn: &str,
    meta_path: &Path,
    key: String,
    mtime: f64,
    is_new: bool,
) -> PreparedFile {
    let src = &sources[src_idx];
    let card_res = if src.fmt == "edt" {
        edt::parse_slim_object_card(fqn, meta_path)
    } else {
        configurator::parse_slim_object_card(meta_path)
    };
    let mut units = Vec::new();
    if let Ok(Some(card)) = card_res {
        let mut parts: Vec<String> = Vec::new();
        if !card.synonym.is_empty() {
            parts.push(card.synonym.clone());
        }
        let mut tok_refs: Vec<Option<String>> = vec![
            Some(card.kind.clone()),
            Some(card.name.clone()),
            if card.synonym.is_empty() {
                None
            } else {
                Some(card.synonym.clone())
            },
        ];
        for (fname, fsyn) in &card.fields {
            let line = format!("{} {}", fname, fsyn).trim().to_string();
            if !line.is_empty() {
                parts.push(line);
            }
            tok_refs.push(Some(fname.clone()));
            if !fsyn.is_empty() {
                tok_refs.push(Some(fsyn.clone()));
            }
        }
        for (tname, tsyn, fnames) in &card.tabular {
            let line = format!("{} {}", tname, tsyn).trim().to_string();
            if !line.is_empty() {
                parts.push(line);
            }
            tok_refs.push(Some(tname.clone()));
            if !tsyn.is_empty() {
                tok_refs.push(Some(tsyn.clone()));
            }
            for fnm in fnames {
                if !fnm.is_empty() {
                    parts.push(fnm.clone());
                }
                tok_refs.push(Some(fnm.clone()));
            }
        }
        for (ename, esyn) in &card.enum_values {
            let line = format!("{} {}", ename, esyn).trim().to_string();
            if !line.is_empty() {
                parts.push(line);
            }
            tok_refs.push(Some(ename.clone()));
            if !esyn.is_empty() {
                tok_refs.push(Some(esyn.clone()));
            }
        }

        let (_s, rel) = source_of_path(sources, meta_path);
        let exact_name = format!("{} {}", card.kind, card.name);
        let title = search_tokens([
            Some(card.kind.as_str()),
            Some(card.name.as_str()),
            Some(card.synonym.as_str()),
        ]);
        let tokens = search_tokens(tok_refs.iter().map(|o| o.as_deref()));
        let body_joined = parts.join("\n");
        let body = cap_chars(&body_joined, BODY_CAP_CHARS);
        let src_tag = source_tag(&src.name);

        units.push(FtsUnitRow {
            exact_name,
            title,
            tokens,
            documentation: card.synonym,
            body,
            source_tag: src_tag,
            display: fqn.to_string(),
            unit: "object",
            source: src.name.clone(),
            object: fqn.to_string(),
            path: rel,
            line: 1,
        });
    }

    PreparedFile {
        key,
        mtime,
        kind: "meta",
        is_new,
        units,
        symbols: Vec::new(),
    }
}

fn forget_file(con: &Connection, gone: &str) -> Result<(), String> {
    let entries: Vec<(String, i64)> = {
        let mut st = con
            .prepare_cached("SELECT tbl, rowid_ref FROM unit_map WHERE path=?")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([gone], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.flatten().collect()
    };
    {
        let mut del_rt = con
            .prepare_cached("DELETE FROM units_routine WHERE rowid=?")
            .map_err(|e| e.to_string())?;
        let mut del_obj = con
            .prepare_cached("DELETE FROM units_object WHERE rowid=?")
            .map_err(|e| e.to_string())?;
        for (tbl, rid) in entries {
            if tbl == "routine" {
                del_rt.execute([rid]).map_err(|e| e.to_string())?;
            } else {
                del_obj.execute([rid]).map_err(|e| e.to_string())?;
            }
        }
    }
    con.prepare_cached("DELETE FROM unit_map WHERE path=?")
        .map_err(|e| e.to_string())?
        .execute([gone])
        .map_err(|e| e.to_string())?;
    con.prepare_cached("DELETE FROM files WHERE path=?")
        .map_err(|e| e.to_string())?
        .execute([gone])
        .map_err(|e| e.to_string())?;
    con.prepare_cached("DELETE FROM calls WHERE caller_id IN (SELECT id FROM symbols WHERE path=?)")
        .map_err(|e| e.to_string())?
        .execute([gone])
        .map_err(|e| e.to_string())?;
    con.prepare_cached("DELETE FROM symbol_trigrams WHERE rowid IN (SELECT id FROM symbols WHERE path=?)")
        .map_err(|e| e.to_string())?
        .execute([gone])
        .map_err(|e| e.to_string())?;
    con.prepare_cached("DELETE FROM symbols WHERE path=?")
        .map_err(|e| e.to_string())?
        .execute([gone])
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn write_prepared_batch(
    con: &Connection,
    batch: &[PreparedFile],
    fresh_db: bool,
    added: &mut usize,
    updated: &mut usize,
    units_written: &mut usize,
) -> Result<(), String> {
    let mut sel_map = con
        .prepare_cached("SELECT tbl, rowid_ref FROM unit_map WHERE path=?")
        .map_err(|e| e.to_string())?;
    let mut del_rt = con
        .prepare_cached("DELETE FROM units_routine WHERE rowid=?")
        .map_err(|e| e.to_string())?;
    let mut del_obj = con
        .prepare_cached("DELETE FROM units_object WHERE rowid=?")
        .map_err(|e| e.to_string())?;
    let mut del_map = con
        .prepare_cached("DELETE FROM unit_map WHERE path=?")
        .map_err(|e| e.to_string())?;
    let mut del_calls = con
        .prepare_cached("DELETE FROM calls WHERE caller_id IN (SELECT id FROM symbols WHERE path=?)")
        .map_err(|e| e.to_string())?;
    let mut del_tri = con
        .prepare_cached("DELETE FROM symbol_trigrams WHERE rowid IN (SELECT id FROM symbols WHERE path=?)")
        .map_err(|e| e.to_string())?;
    let mut del_syms = con
        .prepare_cached("DELETE FROM symbols WHERE path=?")
        .map_err(|e| e.to_string())?;

    let mut ins_rt = con
        .prepare_cached(
            "INSERT INTO units_routine(exact_name, title, tokens, documentation, body, source_tag, \
             display, source, object, path, line) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
        )
        .map_err(|e| e.to_string())?;
    let mut ins_obj = con
        .prepare_cached(
            "INSERT INTO units_object(exact_name, title, tokens, documentation, body, source_tag, \
             display, source, object, path, line) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
        )
        .map_err(|e| e.to_string())?;
    let mut ins_map = con
        .prepare_cached("INSERT INTO unit_map(path, tbl, rowid_ref) VALUES(?,?,?)")
        .map_err(|e| e.to_string())?;
    let mut ins_file = con
        .prepare_cached("INSERT OR REPLACE INTO files(path, mtime, kind) VALUES(?,?,?)")
        .map_err(|e| e.to_string())?;
    let mut ins_sym = con
        .prepare_cached(
            "INSERT INTO symbols(path, source, object, module, name, name_low, object_low, \
             start_line, end_line, export, directive, override_mode, override_target, override_target_low) \
             VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        )
        .map_err(|e| e.to_string())?;
    let mut ins_tri = con
        .prepare_cached("INSERT INTO symbol_trigrams(rowid, name, object) VALUES(?,?,?)")
        .map_err(|e| e.to_string())?;
    let mut ins_call = con
        .prepare_cached(
            "INSERT INTO calls(caller_id, method_low, qualifier, qualifier_low, line) \
             VALUES(?,?,?,?,?)",
        )
        .map_err(|e| e.to_string())?;

    for pf in batch {
        if !fresh_db && !pf.is_new {
            let old_entries: Vec<(String, i64)> = sel_map
                .query_map([&pf.key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .map_err(|e| e.to_string())?
                .flatten()
                .collect();
            for (tbl, rid) in old_entries {
                if tbl == "routine" {
                    del_rt.execute([rid]).map_err(|e| e.to_string())?;
                } else {
                    del_obj.execute([rid]).map_err(|e| e.to_string())?;
                }
            }
            del_map.execute([&pf.key]).map_err(|e| e.to_string())?;
            if pf.kind == "bsl" {
                del_calls.execute([&pf.key]).map_err(|e| e.to_string())?;
                del_tri.execute([&pf.key]).map_err(|e| e.to_string())?;
                del_syms.execute([&pf.key]).map_err(|e| e.to_string())?;
            }
        }

        for u in &pf.units {
            if u.unit == "routine" {
                ins_rt
                    .execute(params![
                        u.exact_name,
                        u.title,
                        u.tokens,
                        u.documentation,
                        u.body,
                        u.source_tag,
                        u.display,
                        u.source,
                        u.object,
                        u.path,
                        u.line,
                    ])
                    .map_err(|e| e.to_string())?;
            } else {
                ins_obj
                    .execute(params![
                        u.exact_name,
                        u.title,
                        u.tokens,
                        u.documentation,
                        u.body,
                        u.source_tag,
                        u.display,
                        u.source,
                        u.object,
                        u.path,
                        u.line,
                    ])
                    .map_err(|e| e.to_string())?;
            }
            let rowid = con.last_insert_rowid();
            ins_map
                .execute(params![pf.key, u.unit, rowid])
                .map_err(|e| e.to_string())?;
            *units_written += 1;
        }

        ins_file
            .execute(params![pf.key, pf.mtime, pf.kind])
            .map_err(|e| e.to_string())?;

        for sym in &pf.symbols {
            ins_sym
                .execute(params![
                    pf.key,
                    sym.source,
                    sym.object,
                    sym.module,
                    sym.name,
                    sym.name_low,
                    sym.object_low,
                    sym.start_line,
                    sym.end_line,
                    sym.export,
                    sym.directive,
                    sym.override_mode,
                    sym.override_target,
                    sym.override_target_low,
                ])
                .map_err(|e| e.to_string())?;
            let caller_id = con.last_insert_rowid();
            ins_tri
                .execute(params![caller_id, sym.name, sym.object])
                .map_err(|e| e.to_string())?;
            for c in &sym.calls {
                ins_call
                    .execute(params![
                        caller_id,
                        c.method_low,
                        c.qualifier,
                        c.qualifier_low,
                        c.line,
                    ])
                    .map_err(|e| e.to_string())?;
            }
        }

        if pf.is_new {
            *added += 1;
        } else {
            *updated += 1;
        }
    }

    Ok(())
}

fn write_meta_and_stats(
    con: &Connection,
    meta: &BuildMeta,
    t0: Instant,
    added: usize,
    updated: usize,
    removed: usize,
    units_written: usize,
) -> Result<BuildStats, String> {
    let built_at = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let root_json = serde_json::to_string(&meta.root_str).unwrap_or_else(|_| "\"\"".to_string());
    let mut stamp: Vec<(&str, String)> = vec![
        ("built_at", built_at),
        ("root", root_json),
        ("sources", meta.sources_json.clone()),
        ("heads", meta.heads_json.clone()),
        ("last_scan", meta.scan_label.clone()),
        ("dirty_at_build", meta.dirty_json.clone()),
    ];
    if meta.full_walk {
        let now_f64 = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        stamp.push(("full_walk_at", format!("{}", now_f64)));
    }
    {
        let mut st = con
            .prepare_cached("INSERT OR REPLACE INTO meta(key, value) VALUES(?, ?)")
            .map_err(|e| e.to_string())?;
        for (k, v) in &stamp {
            st.execute(params![k, v]).map_err(|e| e.to_string())?;
        }
    }
    con.execute_batch("COMMIT").map_err(|e| e.to_string())?;

    let total_units: i64 = con
        .query_row("SELECT count(*) FROM unit_map", [], |r| r.get(0))
        .unwrap_or(0);
    let total_files: i64 = con
        .query_row("SELECT count(*) FROM files", [], |r| r.get(0))
        .unwrap_or(0);
    let total_symbols: i64 = con
        .query_row("SELECT count(*) FROM symbols", [], |r| r.get(0))
        .unwrap_or(0);
    let total_calls: i64 = con
        .query_row("SELECT count(*) FROM calls", [], |r| r.get(0))
        .unwrap_or(0);

    let seconds = (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    Ok(BuildStats {
        files_added: added,
        files_updated: updated,
        files_removed: removed,
        units_written,
        total_units,
        total_files,
        total_symbols,
        total_calls,
        seconds,
        scan: meta.scan_label.clone(),
    })
}

/// Full / incremental-by-mtime workspace build (parallel FS walk + parallel BSL/XML parse + batched SQLite).
pub fn build_full(
    db_path: &Path,
    sources: &[IndexSource],
    meta: &BuildMeta,
) -> Result<BuildStats, String> {
    let t0 = Instant::now();
    let con = open_connection(db_path)?;
    ensure_schema(&con)?;

    let known: HashMap<String, f64> = {
        let mut st = con
            .prepare("SELECT path, mtime FROM files")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.flatten().collect()
    };
    let fresh_db = known.is_empty();

    // Parallel discovery across all sources
    let discovered: Vec<(usize, Vec<(PathBuf, f64)>, Vec<(String, PathBuf, PathBuf)>)> = sources
        .par_iter()
        .enumerate()
        .map(|(i, s)| {
            let bsls = walk_bsl_files(s);
            let objs = list_objects(s);
            (i, bsls, objs)
        })
        .collect();

    let mut seen: HashSet<String> = HashSet::with_capacity(known.len() + 2048);
    let mut bsl_todo: Vec<(PathBuf, String, f64, bool)> = Vec::new();
    let mut meta_todo: Vec<(usize, String, PathBuf, String, f64, bool)> = Vec::new();

    for (src_idx, bsls, objs) in discovered {
        for (p, mtime) in bsls {
            let key = p.to_string_lossy().into_owned();
            if !seen.insert(key.clone()) {
                continue;
            }
            match known.get(&key) {
                Some(&km) if km == mtime => continue,
                Some(_) => bsl_todo.push((p, key, mtime, false)),
                None => bsl_todo.push((p, key, mtime, true)),
            }
        }
        for (fqn, meta_path, _obj_dir) in objs {
            let Some(mtime) = path_mtime(&meta_path) else {
                continue;
            };
            let key = meta_path.to_string_lossy().into_owned();
            if !seen.insert(key.clone()) {
                continue;
            }
            match known.get(&key) {
                Some(&km) if km == mtime => continue,
                Some(_) => meta_todo.push((src_idx, fqn, meta_path, key, mtime, false)),
                None => meta_todo.push((src_idx, fqn, meta_path, key, mtime, true)),
            }
        }
    }

    let mut added = 0usize;
    let mut updated = 0usize;
    let mut removed = 0usize;
    let mut units_written = 0usize;
    let mut last_beat = Instant::now();

    con.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| format!("BEGIN IMMEDIATE: {}", e))?;

    let result: Result<BuildStats, String> = (|| {
        if fresh_db && (bsl_todo.len() + meta_todo.len()) > 64 {
            con.execute_batch(DROP_SECONDARY_INDEXES_SQL)
                .map_err(|e| e.to_string())?;
        }

        // Process BSL files in parallel chunks to bound RAM on huge configs (UT/ERP)
        for chunk in bsl_todo.chunks(CHUNK_SIZE) {
            let prepared: Vec<PreparedFile> = chunk
                .par_iter()
                .map(|(p, key, mtime, is_new)| {
                    prepare_bsl_file(sources, p, key.clone(), *mtime, *is_new)
                })
                .collect();
            write_prepared_batch(
                &con,
                &prepared,
                fresh_db,
                &mut added,
                &mut updated,
                &mut units_written,
            )?;
            if last_beat.elapsed().as_secs() >= LOCK_HEARTBEAT_SECS {
                last_beat = Instant::now();
                touch_lock(meta.lock_path.as_deref());
            }
        }

        // Process metadata XML/.mdo files in parallel chunks
        for chunk in meta_todo.chunks(CHUNK_SIZE) {
            let prepared: Vec<PreparedFile> = chunk
                .par_iter()
                .map(|(src_idx, fqn, meta_path, key, mtime, is_new)| {
                    prepare_meta_file(sources, *src_idx, fqn, meta_path, key.clone(), *mtime, *is_new)
                })
                .collect();
            write_prepared_batch(
                &con,
                &prepared,
                fresh_db,
                &mut added,
                &mut updated,
                &mut units_written,
            )?;
            if last_beat.elapsed().as_secs() >= LOCK_HEARTBEAT_SECS {
                last_beat = Instant::now();
                touch_lock(meta.lock_path.as_deref());
            }
        }

        if !fresh_db {
            for gone in known.keys() {
                if !seen.contains(gone) {
                    forget_file(&con, gone)?;
                    removed += 1;
                }
            }
        } else if (bsl_todo.len() + meta_todo.len()) > 64 {
            con.execute_batch(CREATE_SECONDARY_INDEXES_SQL)
                .map_err(|e| e.to_string())?;
        }

        write_meta_and_stats(&con, meta, t0, added, updated, removed, units_written)
    })();

    if result.is_err() {
        let _ = con.execute_batch("ROLLBACK");
    }
    result
}

/// Fast git-delta update: reindex ONLY the explicitly provided `(abs_key, source_idx)` entries.
pub fn build_delta(
    db_path: &Path,
    sources: &[IndexSource],
    delta_entries: &[(String, usize)],
    meta: &BuildMeta,
) -> Result<BuildStats, String> {
    let t0 = Instant::now();
    let con = open_connection(db_path)?;
    ensure_schema(&con)?;

    let known: HashMap<String, f64> = {
        let mut st = con
            .prepare("SELECT path, mtime FROM files")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.flatten().collect()
    };

    let mut to_forget: Vec<String> = Vec::new();
    let mut bsl_todo: Vec<(PathBuf, String, f64, bool)> = Vec::new();
    let mut meta_candidates: Vec<(usize, PathBuf, String, f64, bool)> = Vec::new();

    for (key, src_idx) in delta_entries {
        let path = PathBuf::from(key);
        if !path.is_file() {
            if known.contains_key(key) {
                to_forget.push(key.clone());
            }
            continue;
        }
        let Some(mtime) = path_mtime(&path) else {
            continue;
        };
        if known.get(key) == Some(&mtime) {
            continue;
        }
        let is_new = !known.contains_key(key);
        let is_bsl = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("bsl"));
        if is_bsl {
            bsl_todo.push((path, key.clone(), mtime, is_new));
        } else {
            meta_candidates.push((*src_idx, path, key.clone(), mtime, is_new));
        }
    }

    // Lazily list objects only for sources that actually have non-BSL delta files
    let mut listings: HashMap<usize, HashMap<String, String>> = HashMap::new();
    let mut meta_todo: Vec<(usize, String, PathBuf, String, f64, bool)> = Vec::new();
    for (src_idx, path, key, mtime, is_new) in meta_candidates {
        let map = listings.entry(src_idx).or_insert_with(|| {
            list_objects(&sources[src_idx])
                .into_iter()
                .map(|(fqn, mp, _)| (mp.to_string_lossy().into_owned(), fqn))
                .collect()
        });
        if let Some(fqn) = map.get(&key) {
            meta_todo.push((src_idx, fqn.clone(), path, key, mtime, is_new));
        }
    }

    let mut added = 0usize;
    let mut updated = 0usize;
    let mut removed = 0usize;
    let mut units_written = 0usize;

    con.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| format!("BEGIN IMMEDIATE: {}", e))?;

    let result: Result<BuildStats, String> = (|| {
        for gone in &to_forget {
            forget_file(&con, gone)?;
            removed += 1;
        }

        for chunk in bsl_todo.chunks(CHUNK_SIZE) {
            let prepared: Vec<PreparedFile> = chunk
                .par_iter()
                .map(|(p, key, mtime, is_new)| {
                    prepare_bsl_file(sources, p, key.clone(), *mtime, *is_new)
                })
                .collect();
            write_prepared_batch(
                &con,
                &prepared,
                false,
                &mut added,
                &mut updated,
                &mut units_written,
            )?;
        }

        for chunk in meta_todo.chunks(CHUNK_SIZE) {
            let prepared: Vec<PreparedFile> = chunk
                .par_iter()
                .map(|(src_idx, fqn, meta_path, key, mtime, is_new)| {
                    prepare_meta_file(sources, *src_idx, fqn, meta_path, key.clone(), *mtime, *is_new)
                })
                .collect();
            write_prepared_batch(
                &con,
                &prepared,
                false,
                &mut added,
                &mut updated,
                &mut units_written,
            )?;
        }

        write_meta_and_stats(&con, meta, t0, added, updated, removed, units_written)
    })();

    if result.is_err() {
        let _ = con.execute_batch("ROLLBACK");
    }
    result
}
