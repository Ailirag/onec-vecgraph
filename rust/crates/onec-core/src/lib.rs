//! Pure-Rust core for 1C:Enterprise parsing (BSL, Configurator XML, 1C:EDT `.mdo`)
//! and parallel SQLite FTS5 + call-graph indexing.

pub mod bsl;
pub mod configurator;
pub mod edt;
pub mod indexer;
pub mod model;
pub mod tokens;
pub mod walk;
pub mod xml_dom;
pub mod xml_types;

use rayon::prelude::*;
use sha1::{Digest, Sha1};
use std::path::Path;

use crate::model::MetaObject;

pub fn core_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn fts5_available() -> bool {
    let Ok(con) = rusqlite::Connection::open_in_memory() else {
        return false;
    };
    con.execute("CREATE VIRTUAL TABLE _probe USING fts5(a)", []).is_ok()
}

/// Parallel batch parse of metadata objects (Configurator XML or EDT `.mdo`).
/// Input items: `(fmt, fqn, meta_path, obj_dir, config_id, config_version)`.
/// Output preserves input order: `(Option<MetaObject>, Option<String /* error */>)`.
pub fn parse_objects_batch(
    items: &[(String, String, String, String, String, Option<String>)],
) -> Vec<(Option<MetaObject>, Option<String>)> {
    items
        .par_iter()
        .map(|(fmt, fqn, meta_path, obj_dir, config_id, version)| {
            let p = Path::new(meta_path);
            let dir = if obj_dir.is_empty() {
                None
            } else {
                Some(Path::new(obj_dir))
            };
            let res = if fmt == "edt" {
                edt::parse_object_file(fqn, p, dir, config_id, version.as_deref())
            } else {
                configurator::parse_object_file(Some(fqn), p, dir, config_id, version.as_deref())
            };
            match res {
                Ok(obj) => (obj, None),
                Err(err) => (None, Some(format!("{}: {}", meta_path, err))),
            }
        })
        .collect()
}

/// Parallel SHA-1 hex digests for a list of files (used by EDT `enumerate_objects`).
pub fn sha1_files_batch(paths: &[String]) -> Vec<String> {
    paths
        .par_iter()
        .map(|p| match std::fs::read(p) {
            Ok(bytes) => {
                let hash = Sha1::digest(&bytes);
                let mut hex = String::with_capacity(40);
                for b in hash {
                    use std::fmt::Write;
                    let _ = write!(&mut hex, "{:02x}", b);
                }
                hex
            }
            Err(_) => String::new(),
        })
        .collect()
}

/// Compute the default `onec-lite` DB filename digest (`sha1(root.lower())[:16]`).
pub fn workspace_db_stem(root: &Path) -> String {
    let low = crate::tokens::lower_1c(&root.to_string_lossy());
    let hash = Sha1::digest(low.as_bytes());
    let mut hex = String::with_capacity(16);
    for b in &hash[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_bundled_has_fts5() {
        assert!(fts5_available());
    }
}
