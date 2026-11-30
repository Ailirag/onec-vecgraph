//! Standalone native Rust CLI (`onec-indexer`) for 1C:Enterprise parsing & FTS5 indexing.

use clap::{Parser, Subcommand};
use onec_core::indexer::{build_full, BuildMeta};
use onec_core::tokens::lower_1c;
use onec_core::walk::{discover_workspace_sources, list_objects, walk_bsl_files};
use onec_core::xml_dom::read_text_universal;
use onec_core::{bsl, configurator, edt, workspace_db_stem};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

#[derive(Parser)]
#[command(
    name = "onec-indexer",
    version,
    about = "Native Rust 1C:Enterprise parser & SQLite FTS5/call-graph indexer (schema v9)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Build or incrementally update the SQLite FTS5 + symbols/calls index for a 1C configuration.
    Index {
        /// Root path of Configurator XML dump or 1C:EDT workspace.
        root: PathBuf,
        /// Additional extension roots (repeatable).
        #[arg(long = "ext")]
        ext_roots: Vec<PathBuf>,
        /// Additional BSP roots indexed for FTS only (repeatable).
        #[arg(long = "bsp")]
        bsp_roots: Vec<PathBuf>,
        /// Target SQLite DB path (defaults to ~/.onec-lite/fts/<sha1(root)[:16]>.db).
        #[arg(long)]
        db: Option<PathBuf>,
        /// Print machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Parse a single `.bsl` file and print routines/calls (or summary).
    ParseBsl {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Benchmark full walk, BSL parse, XML/EDT parse, and SQLite FTS5 build into a temp DB.
    Bench {
        root: PathBuf,
        #[arg(long = "ext")]
        ext_roots: Vec<PathBuf>,
    },
}

fn default_db_path(root: &PathBuf) -> PathBuf {
    let fts_dir = std::env::var("ONEC_LITE_FTS_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var("USERPROFILE")
                .or_else(|_| std::env::var("HOME"))
                .unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home).join(".onec-lite").join("fts")
        });
    fts_dir.join(format!("{}.db", workspace_db_stem(root)))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Index {
            root,
            ext_roots,
            bsp_roots,
            db,
            json,
        } => {
            let sources = match discover_workspace_sources(&root, &ext_roots, &bsp_roots) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Error: {}", e);
                    return ExitCode::FAILURE;
                }
            };
            let db_path = db.unwrap_or_else(|| default_db_path(&root));
            let mut fp: Vec<String> = sources
                .iter()
                .map(|s| lower_1c(&s.root.to_string_lossy()))
                .collect();
            fp.sort();
            let meta = BuildMeta {
                root_str: root.to_string_lossy().into_owned(),
                sources_json: serde_json::to_string(&fp).unwrap_or_else(|_| "[]".to_string()),
                heads_json: "{}".to_string(),
                dirty_json: "[]".to_string(),
                lock_path: None,
                full_walk: true,
                scan_label: "full".to_string(),
            };
            match build_full(&db_path, &sources, &meta) {
                Ok(stats) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&stats).unwrap_or_default()
                        );
                    } else {
                        println!(
                            "DB: {}\nSources: {} | +{} ~{} -{} files | units_written={} (total units={}, symbols={}, calls={}) in {:.1}s",
                            db_path.display(),
                            sources.len(),
                            stats.files_added,
                            stats.files_updated,
                            stats.files_removed,
                            stats.units_written,
                            stats.total_units,
                            stats.total_symbols,
                            stats.total_calls,
                            stats.seconds,
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Index error: {}", e);
                    ExitCode::FAILURE
                }
            }
        }
        Cmd::ParseBsl { file, json } => {
            let text = match read_text_universal(&file) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("Error reading {}: {}", file.display(), e);
                    return ExitCode::FAILURE;
                }
            };
            let routines = bsl::parse_module(&text);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&routines).unwrap_or_default()
                );
            } else {
                let calls: usize = routines.iter().map(|r| r.calls.len()).sum();
                println!(
                    "{}: {} routines, {} calls",
                    file.display(),
                    routines.len(),
                    calls
                );
                for rt in routines.iter().take(20) {
                    println!(
                        "  [{}-{}] {} {}{} ({} calls)",
                        rt.start_line,
                        rt.end_line,
                        rt.kind,
                        rt.name,
                        if rt.export { " Экспорт" } else { "" },
                        rt.calls.len()
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Cmd::Bench { root, ext_roots } => {
            let sources = match discover_workspace_sources(&root, &ext_roots, &[]) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Error: {}", e);
                    return ExitCode::FAILURE;
                }
            };
            let t0 = Instant::now();
            let bsls: Vec<_> = sources.iter().flat_map(walk_bsl_files).collect();
            let t_walk = t0.elapsed();

            let t1 = Instant::now();
            let mut routines = 0usize;
            let mut calls = 0usize;
            {
                use rayon::prelude::*;
                let counts: Vec<(usize, usize)> = bsls
                    .par_iter()
                    .map(|(p, _)| {
                        let txt = read_text_universal(p).unwrap_or_default();
                        let rts = bsl::parse_module(&txt);
                        let c: usize = rts.iter().map(|r| r.calls.len()).sum();
                        (rts.len(), c)
                    })
                    .collect();
                for (r, c) in counts {
                    routines += r;
                    calls += c;
                }
            }
            let t_bsl = t1.elapsed();

            let t2 = Instant::now();
            let mut obj_count = 0usize;
            {
                use rayon::prelude::*;
                for s in &sources {
                    let refs = list_objects(s);
                    let parsed: usize = refs
                        .par_iter()
                        .filter(|(fqn, mp, _)| {
                            if s.fmt == "edt" {
                                edt::parse_slim_object_card(fqn, mp).ok().flatten().is_some()
                            } else {
                                configurator::parse_slim_object_card(mp).ok().flatten().is_some()
                            }
                        })
                        .count();
                    obj_count += parsed;
                }
            }
            let t_xml = t2.elapsed();

            let tmp_db = std::env::temp_dir().join(format!(
                "onec_bench_{}.db",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&tmp_db);
            let mut fp: Vec<String> = sources
                .iter()
                .map(|s| lower_1c(&s.root.to_string_lossy()))
                .collect();
            fp.sort();
            let meta = BuildMeta {
                root_str: root.to_string_lossy().into_owned(),
                sources_json: serde_json::to_string(&fp).unwrap_or_else(|_| "[]".to_string()),
                heads_json: "{}".to_string(),
                dirty_json: "[]".to_string(),
                lock_path: None,
                full_walk: true,
                scan_label: "full".to_string(),
            };
            let t3 = Instant::now();
            let stats = match build_full(&tmp_db, &sources, &meta) {
                Ok(st) => st,
                Err(e) => {
                    eprintln!("Bench FTS failed: {}", e);
                    let _ = std::fs::remove_file(&tmp_db);
                    return ExitCode::FAILURE;
                }
            };
            let t_fts = t3.elapsed();
            let _ = std::fs::remove_file(&tmp_db);
            let _ = std::fs::remove_file(format!("{}-wal", tmp_db.display()));
            let _ = std::fs::remove_file(format!("{}-shm", tmp_db.display()));

            println!("Root: {} ({} sources)", root.display(), sources.len());
            println!(
                "BSL files: {}, routines: {}, calls: {}, objects: {}",
                bsls.len(),
                routines,
                calls,
                obj_count
            );
            println!("  Walk BSL:         {:.3}s", t_walk.as_secs_f64());
            println!("  Parse BSL (par):  {:.3}s", t_bsl.as_secs_f64());
            println!("  Parse XML (par):  {:.3}s", t_xml.as_secs_f64());
            println!(
                "  Full FTS5 build:  {:.3}s  (units={}, symbols={}, calls={})",
                t_fts.as_secs_f64(),
                stats.total_units,
                stats.total_symbols,
                stats.total_calls
            );
            ExitCode::SUCCESS
        }
    }
}
