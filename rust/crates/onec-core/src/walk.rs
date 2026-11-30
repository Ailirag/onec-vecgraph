//! Fast workspace discovery, BSL file walking with exact Python-compatible mtimes,
//! and path-to-metadata mapping (`describe_bsl_path`, `source_of_path`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use crate::configurator;
use crate::edt;
use crate::model::{kind_for_code_folder, CODE_FOLDERS};
use crate::tokens::lower_1c;

#[derive(Debug, Clone)]
pub struct IndexSource {
    pub name: String,
    pub fmt: String, // "configurator" | "edt"
    pub root: PathBuf,
    pub files_root: PathBuf,
}

/// Extract file mtime as f64 seconds since UNIX epoch, matching CPython's `os.stat().st_mtime`.
pub fn metadata_mtime(meta: &std::fs::Metadata) -> f64 {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // CPython computes: ns = (ft - 116444736000000000) * 100; sec = ns / 1e9 (via _PyTime_AsSecondsDouble)
        let ft = meta.last_write_time() as i64;
        let ticks = ft - 116_444_736_000_000_000i64;
        let secs = ticks.div_euclid(10_000_000);
        let rem_ticks = ticks.rem_euclid(10_000_000);
        let nsec = rem_ticks * 100;
        (secs as f64) + (nsec as f64) / 1_000_000_000.0
    }
    #[cfg(not(windows))]
    {
        use std::time::UNIX_EPOCH;
        match meta.modified() {
            Ok(st) => match st.duration_since(UNIX_EPOCH) {
                Ok(d) => (d.as_secs() as f64) + (d.subsec_nanos() as f64) / 1_000_000_000.0,
                Err(e) => {
                    let d = e.duration();
                    -((d.as_secs() as f64) + (d.subsec_nanos() as f64) / 1_000_000_000.0)
                }
            },
            Err(_) => 0.0,
        }
    }
}

pub fn path_mtime(path: &Path) -> Option<f64> {
    std::fs::metadata(path).ok().map(|m| metadata_mtime(&m))
}

/// Map an absolute path back to `(source_name, rel_path_forward_slashes)` using the same
/// longest-prefix rule as Python `Workspace.source_of_path`.
pub fn source_of_path(sources: &[IndexSource], abs_path: &Path) -> (String, String) {
    let ap = abs_path.to_string_lossy();
    let mut best: Option<(usize, &IndexSource)> = None;
    for s in sources {
        let root = s.files_root.to_string_lossy();
        if ap.starts_with(root.as_ref()) && best.is_none_or(|(len, _)| root.len() > len) {
            best = Some((root.len(), s));
        }
    }
    let Some((prefix_len, src)) = best else {
        return (String::new(), ap.replace('\\', "/"));
    };
    let rel = ap[prefix_len..]
        .trim_start_matches(['\\', '/'])
        .replace('\\', "/");
    (src.name.clone(), rel)
}

/// Exact port of `onec_vecgraph.lite.code_intel.describe_bsl_path`.
/// Returns `(kind, object_fqn, module)`.
pub fn describe_bsl_path(rel: &str) -> (String, String, String) {
    let norm = rel.replace('\\', "/");
    let parts: Vec<&str> = norm.split('/').collect();
    let p0 = parts.first().copied().unwrap_or("");
    let kind = kind_for_code_folder(p0).unwrap_or(p0);
    let last_stem = parts
        .last()
        .and_then(|s| Path::new(s).file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();

    if p0 == "Configuration" {
        return (
            "Configuration".to_string(),
            "Configuration".to_string(),
            last_stem,
        );
    }

    let name = if p0 == "Subsystems" && parts.len() > 2 {
        parts[1..parts.len() - 1]
            .iter()
            .copied()
            .filter(|&p| p != "Subsystems" && p != "Ext")
            .collect::<Vec<_>>()
            .join(".")
    } else {
        parts.get(1).copied().unwrap_or("").to_string()
    };

    let mut module = last_stem;
    if let Some(fi) = parts.iter().position(|&p| p == "Forms") {
        if let Some(&form) = parts.get(fi + 1) {
            module = format!("Form:{}", form);
        }
    } else if kind == "CommonForm" && module == "Module" {
        module = "Form".to_string();
    }

    (kind.to_string(), format!("{}.{}", kind, name), module)
}

/// Walk all `.bsl` files under `CODE_FOLDERS` of a source, returning `(path, mtime)` sorted by path.
pub fn walk_bsl_files(src: &IndexSource) -> Vec<(PathBuf, f64)> {
    let mut folders: Vec<&str> = CODE_FOLDERS.iter().map(|(f, _)| *f).collect();
    folders.sort_unstable();

    let mut out: Vec<(PathBuf, f64)> = Vec::new();
    for folder in folders {
        let kdir = src.files_root.join(folder);
        if !kdir.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&kdir).follow_links(false).into_iter().flatten() {
            if entry.file_type().is_file() {
                if let Some(name) = entry.file_name().to_str() {
                    if name.ends_with(".bsl") {
                        if let Ok(meta) = entry.metadata() {
                            out.push((entry.into_path(), metadata_mtime(&meta)));
                        }
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| a.0.to_string_lossy().cmp(&b.0.to_string_lossy()));
    out
}

/// List `(fqn, meta_path, obj_dir)` for all metadata objects of a source.
pub fn list_objects(src: &IndexSource) -> Vec<(String, PathBuf, PathBuf)> {
    if src.fmt == "edt" {
        edt::iter_object_files(&src.files_root)
    } else {
        configurator::iter_object_files(&src.files_root)
    }
}

/// Detect format (`configurator` or `edt`) of a root directory (mirrors `parsing/detect.py`).
pub fn detect_format(root: &Path) -> Result<&'static str, String> {
    if root.join("Configuration.xml").is_file() {
        return Ok("configurator");
    }
    if edt::is_edt_project(root) {
        return Ok("edt");
    }
    let children: Vec<PathBuf> = std::fs::read_dir(root)
        .map_err(|e| format!("Cannot read {}: {}", root.display(), e))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    if children.iter().any(|c| c.join("Configuration.xml").is_file()) {
        return Ok("configurator");
    }
    if children.iter().any(|c| edt::is_edt_project(c)) {
        return Ok("edt");
    }
    Err(format!(
        "Не удалось определить формат выгрузки (нет Configuration.xml и EDT-проекта): {}",
        root.display()
    ))
}

fn discover_root(root: &Path) -> Result<Vec<(String, String, bool, PathBuf, PathBuf)>, String> {
    let fmt = detect_format(root)?;
    let parts = if fmt == "edt" {
        edt::discover_parts(root)?
    } else {
        configurator::discover_parts(root)?
    };
    Ok(parts
        .into_iter()
        .map(|p| {
            let p_root = PathBuf::from(&p.root_dir);
            let name = if p.name.is_empty() {
                p_root
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string()
            } else {
                p.name
            };
            let files_root = if fmt == "edt" {
                p_root.join("src")
            } else {
                p_root.clone()
            };
            (name, fmt.to_string(), p.is_extension, p_root, files_root)
        })
        .collect())
}

/// Discover all `fts_sources` (project base + extensions + optional BSP corpora), matching `Workspace.__init__`.
pub fn discover_workspace_sources(
    root: &Path,
    ext_roots: &[PathBuf],
    bsp_roots: &[PathBuf],
) -> Result<Vec<IndexSource>, String> {
    let mut found = discover_root(root)?;
    for ext in ext_roots {
        found.extend(discover_root(ext)?);
    }
    found.sort_by(|a, b| (!a.2).cmp(&(!b.2)).then_with(|| lower_1c(&a.0).cmp(&lower_1c(&b.0))));

    let mut sources: Vec<IndexSource> = Vec::new();
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut used: HashSet<String> = HashSet::new();
    for (name, fmt, _is_ext, p_root, files_root) in found {
        let low = lower_1c(&name);
        let n = *seen.get(&low).unwrap_or(&0);
        seen.insert(low, n + 1);
        let final_name = if n == 0 {
            name
        } else {
            format!("{}#{}", name, n + 1)
        };
        used.insert(lower_1c(&final_name));
        sources.push(IndexSource {
            name: final_name,
            fmt,
            root: p_root,
            files_root,
        });
    }

    let mut bsp_found = Vec::new();
    for bsp in bsp_roots {
        bsp_found.extend(discover_root(bsp)?);
    }
    bsp_found.sort_by(|a, b| lower_1c(&a.0).cmp(&lower_1c(&b.0)));
    for (name, fmt, _is_ext, p_root, files_root) in bsp_found {
        let base = format!("БСП:{}", name);
        let mut final_name = base.clone();
        let mut suffix = 2usize;
        while used.contains(&lower_1c(&final_name)) {
            final_name = format!("{}#{}", base, suffix);
            suffix += 1;
        }
        used.insert(lower_1c(&final_name));
        sources.push(IndexSource {
            name: final_name,
            fmt,
            root: p_root,
            files_root,
        });
    }

    Ok(sources)
}
