use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use onec_core::indexer::{BuildMeta, BuildStats};
use onec_core::model::{MetaObject, Predefined, RightsMeta, RoleRight, TypeRef};
use onec_core::walk::IndexSource;

type PyCallTuple = (Option<String>, String, usize);
type PyRoutineTuple = (
    String,
    String,
    bool,
    usize,
    usize,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    Vec<PyCallTuple>,
);

#[pyfunction]
fn core_version() -> &'static str {
    onec_core::core_version()
}

#[pyfunction]
fn fts5_available() -> bool {
    onec_core::fts5_available()
}

#[pyfunction]
fn strip_comments_strings(text: &str) -> String {
    onec_core::bsl::strip_comments_strings(text)
}

#[pyfunction]
fn parse_module(py: Python<'_>, text: &str) -> Vec<PyRoutineTuple> {
    let routines = py.allow_threads(|| onec_core::bsl::parse_module(text));
    routines
        .into_iter()
        .map(|rt| {
            let calls = rt
                .calls
                .into_iter()
                .map(|c| (c.qualifier, c.method, c.line))
                .collect();
            (
                rt.name,
                rt.kind,
                rt.export,
                rt.start_line,
                rt.end_line,
                rt.region,
                rt.directive,
                rt.override_mode,
                rt.override_target,
                rt.unterminated,
                calls,
            )
        })
        .collect()
}

#[pyfunction]
fn search_tokens(sources: Vec<Option<String>>) -> String {
    let refs: Vec<Option<&str>> = sources.iter().map(|s| s.as_deref()).collect();
    onec_core::tokens::search_tokens(refs)
}

fn type_ref_to_py<'py>(py: Python<'py>, t: &TypeRef) -> PyResult<PyObject> {
    Ok((&t.raw, &t.category, &t.ref_kind, &t.ref_name)
        .into_pyobject(py)?
        .into_any()
        .unbind())
}

fn role_right_to_py<'py>(py: Python<'py>, rr: &RoleRight) -> PyResult<PyObject> {
    let rights_dict = PyDict::new(py);
    for (k, v) in &rr.rights {
        rights_dict.set_item(k, *v)?;
    }
    let restr_dict = PyDict::new(py);
    for (k, entries) in &rr.restrictions {
        let lst = PyList::empty(py);
        for e in entries {
            let d = PyDict::new(py);
            if let Some(c) = &e.condition {
                d.set_item("condition", c)?;
            }
            if let Some(f) = &e.fields {
                d.set_item("fields", f)?;
            }
            lst.append(d)?;
        }
        restr_dict.set_item(k, lst)?;
    }
    Ok((&rr.object_fqn, rights_dict, restr_dict)
        .into_pyobject(py)?
        .into_any()
        .unbind())
}

fn predefined_to_py<'py>(py: Python<'py>, p: &Predefined) -> PyResult<PyObject> {
    Ok((&p.name, &p.fqn, &p.code, &p.description, p.is_folder, &p.uuid)
        .into_pyobject(py)?
        .into_any()
        .unbind())
}

fn rights_meta_to_py<'py>(py: Python<'py>, rm: &RightsMeta) -> PyResult<PyObject> {
    let d = PyDict::new(py);
    d.set_item("set_for_new_objects", rm.set_for_new_objects)?;
    d.set_item(
        "set_for_attributes_by_default",
        rm.set_for_attributes_by_default,
    )?;
    d.set_item(
        "independent_rights_of_child_objects",
        rm.independent_rights_of_child_objects,
    )?;
    let tpls = PyList::empty(py);
    for (name, cond) in &rm.restriction_templates {
        let td = PyDict::new(py);
        td.set_item("name", name)?;
        td.set_item("condition", cond)?;
        tpls.append(td)?;
    }
    d.set_item("restriction_templates", tpls)?;
    Ok(d.into_any().unbind())
}

fn meta_object_to_py<'py>(py: Python<'py>, obj: &MetaObject) -> PyResult<PyObject> {
    let d = PyDict::new(py);
    d.set_item("kind", &obj.kind)?;
    d.set_item("name", &obj.name)?;
    d.set_item("fqn", &obj.fqn)?;
    d.set_item("config_id", &obj.config_id)?;
    d.set_item("synonym", &obj.synonym)?;
    d.set_item("comment", &obj.comment)?;
    d.set_item("uuid", &obj.uuid)?;
    d.set_item("belonging", &obj.belonging)?;
    d.set_item("config_version", &obj.config_version)?;
    d.set_item("flags", &obj.flags)?;
    d.set_item("details", &obj.details)?;

    let fields = PyList::empty(py);
    for f in &obj.fields {
        let types: Vec<PyObject> = f
            .types
            .iter()
            .map(|t| type_ref_to_py(py, t))
            .collect::<PyResult<_>>()?;
        fields.append((
            &f.name,
            &f.role,
            &f.fqn,
            &f.synonym,
            &f.comment,
            &f.uuid,
            types,
            &f.type_text,
            &f.fill_checking,
        ))?;
    }
    d.set_item("fields", fields)?;

    let tabular = PyList::empty(py);
    for ts in &obj.tabular {
        let tfields = PyList::empty(py);
        for f in &ts.fields {
            let types: Vec<PyObject> = f
                .types
                .iter()
                .map(|t| type_ref_to_py(py, t))
                .collect::<PyResult<_>>()?;
            tfields.append((
                &f.name,
                &f.role,
                &f.fqn,
                &f.synonym,
                &f.comment,
                &f.uuid,
                types,
                &f.type_text,
                &f.fill_checking,
            ))?;
        }
        tabular.append((
            &ts.name,
            &ts.fqn,
            &ts.synonym,
            &ts.comment,
            &ts.uuid,
            &ts.fill_checking,
            tfields,
        ))?;
    }
    d.set_item("tabular", tabular)?;

    let enums = PyList::empty(py);
    for ev in &obj.enum_values {
        enums.append((&ev.name, &ev.fqn, &ev.synonym, &ev.comment, &ev.uuid))?;
    }
    d.set_item("enum_values", enums)?;

    let predef = PyList::empty(py);
    for p in &obj.predefined {
        predef.append(predefined_to_py(py, p)?)?;
    }
    d.set_item("predefined", predef)?;

    let forms = PyList::empty(py);
    for f in &obj.forms {
        forms.append((&f.name, &f.fqn, &f.module_path, &f.form_path))?;
    }
    d.set_item("forms", forms)?;

    let modules = PyList::empty(py);
    for m in &obj.modules {
        modules.append((&m.module_type, &m.fqn, &m.path, m.size))?;
    }
    d.set_item("modules", modules)?;

    let templates = PyList::empty(py);
    for t in &obj.templates {
        templates.append((&t.name, &t.fqn, &t.template_type, &t.path, t.size, &t.synonym))?;
    }
    d.set_item("templates", templates)?;

    let commands = PyList::empty(py);
    for c in &obj.commands {
        commands.append((&c.name, &c.fqn, &c.module_path, &c.synonym))?;
    }
    d.set_item("commands", commands)?;

    d.set_item("owners", &obj.owners)?;
    d.set_item("register_records", &obj.register_records)?;
    d.set_item("content", &obj.content)?;
    d.set_item("child_subsystems", &obj.child_subsystems)?;

    let src_types: Vec<PyObject> = obj
        .source_types
        .iter()
        .map(|t| type_ref_to_py(py, t))
        .collect::<PyResult<_>>()?;
    d.set_item("source_types", src_types)?;
    d.set_item("event", &obj.event)?;
    d.set_item("handler_module_fqn", &obj.handler_module_fqn)?;
    d.set_item("handler_method", &obj.handler_method)?;
    d.set_item("handler_raw", &obj.handler_raw)?;

    let rights = PyList::empty(py);
    for rr in &obj.rights {
        rights.append(role_right_to_py(py, rr)?)?;
    }
    d.set_item("rights", rights)?;

    Ok(d.into_any().unbind())
}

fn stats_to_py<'py>(py: Python<'py>, s: &BuildStats) -> PyResult<PyObject> {
    let d = PyDict::new(py);
    d.set_item("files_added", s.files_added)?;
    d.set_item("files_updated", s.files_updated)?;
    d.set_item("files_removed", s.files_removed)?;
    d.set_item("units_written", s.units_written)?;
    d.set_item("units", s.total_units)?;
    d.set_item("files", s.total_files)?;
    d.set_item("symbols", s.total_symbols)?;
    d.set_item("calls", s.total_calls)?;
    d.set_item("seconds", s.seconds)?;
    d.set_item("scan", &s.scan)?;
    Ok(d.into_any().unbind())
}

#[pyfunction]
#[pyo3(signature = (fmt, fqn, meta_path, obj_dir, config_id, config_version=None))]
fn parse_object_file(
    py: Python<'_>,
    fmt: &str,
    fqn: &str,
    meta_path: &str,
    obj_dir: &str,
    config_id: &str,
    config_version: Option<&str>,
) -> PyResult<Option<PyObject>> {
    let res = py.allow_threads(|| {
        let p = Path::new(meta_path);
        let dir = if obj_dir.is_empty() {
            None
        } else {
            Some(Path::new(obj_dir))
        };
        if fmt == "edt" {
            onec_core::edt::parse_object_file(fqn, p, dir, config_id, config_version)
        } else {
            onec_core::configurator::parse_object_file(Some(fqn), p, dir, config_id, config_version)
        }
    });
    match res {
        Ok(Some(obj)) => Ok(Some(meta_object_to_py(py, &obj)?)),
        Ok(None) => Ok(None),
        Err(e) => Err(pyo3::exceptions::PyValueError::new_err(e)),
    }
}

#[pyfunction]
fn parse_objects_batch(
    py: Python<'_>,
    items: Vec<(String, String, String, String, String, Option<String>)>,
) -> PyResult<(Vec<PyObject>, Vec<String>)> {
    let results = py.allow_threads(|| onec_core::parse_objects_batch(&items));
    let mut objs = Vec::with_capacity(results.len());
    let mut errs = Vec::new();
    for (obj_opt, err_opt) in results {
        if let Some(obj) = obj_opt {
            objs.push(meta_object_to_py(py, &obj)?);
        }
        if let Some(err) = err_opt {
            errs.push(err);
        }
    }
    Ok((objs, errs))
}

#[pyfunction]
fn parse_rights(py: Python<'_>, path: &str) -> PyResult<Vec<PyObject>> {
    let res = py.allow_threads(|| onec_core::configurator::parse_rights(Path::new(path)));
    match res {
        Ok(rows) => rows.iter().map(|rr| role_right_to_py(py, rr)).collect(),
        Err(e) => Err(pyo3::exceptions::PyValueError::new_err(e)),
    }
}

#[pyfunction]
fn parse_rights_meta(py: Python<'_>, path: &str) -> PyResult<PyObject> {
    let rm = py.allow_threads(|| onec_core::configurator::parse_rights_meta(Path::new(path)));
    rights_meta_to_py(py, &rm)
}

#[pyfunction]
fn parse_predefined(py: Python<'_>, path: &str, owner_fqn: &str) -> PyResult<Vec<PyObject>> {
    let res =
        py.allow_threads(|| onec_core::configurator::parse_predefined(Path::new(path), owner_fqn));
    match res {
        Ok(rows) => rows.iter().map(|p| predefined_to_py(py, p)).collect(),
        Err(e) => Err(pyo3::exceptions::PyValueError::new_err(e)),
    }
}

#[pyfunction]
fn parse_dump_info(py: Python<'_>, part_dir: &str) -> BTreeMap<String, String> {
    py.allow_threads(|| onec_core::configurator::parse_dump_info(Path::new(part_dir)))
}

#[pyfunction]
fn parse_form_handlers(py: Python<'_>, path: &str) -> PyResult<Vec<PyObject>> {
    let rows = py.allow_threads(|| {
        let p = Path::new(path);
        if path.ends_with(".form") {
            onec_core::edt::parse_form_handlers(p)
        } else {
            onec_core::configurator::parse_form_handlers(p)
        }
    });
    let mut out = Vec::with_capacity(rows.len());
    for h in rows {
        let d = PyDict::new(py);
        d.set_item("event", h.event)?;
        d.set_item("handler", h.handler)?;
        d.set_item("element", h.element)?;
        out.push(d.into_any().unbind());
    }
    Ok(out)
}

#[pyfunction]
#[pyo3(signature = (path, max_items=60, max_len=2000))]
fn extract_form_text(py: Python<'_>, path: &str, max_items: usize, max_len: usize) -> String {
    py.allow_threads(|| {
        let p = Path::new(path);
        if path.ends_with(".form") {
            onec_core::edt::extract_form_text(p, max_items, max_len)
        } else {
            onec_core::configurator::extract_form_text(p, max_items, max_len)
        }
    })
}

#[pyfunction]
fn sha1_files_batch(py: Python<'_>, paths: Vec<String>) -> Vec<String> {
    py.allow_threads(|| onec_core::sha1_files_batch(&paths))
}

#[pyfunction]
#[pyo3(signature = (db_path, sources, root_str, sources_json, heads_json, dirty_json, lock_path=None))]
fn build_fts_full(
    py: Python<'_>,
    db_path: &str,
    sources: Vec<(String, String, String, String)>, // (name, fmt, root, files_root)
    root_str: String,
    sources_json: String,
    heads_json: String,
    dirty_json: String,
    lock_path: Option<String>,
) -> PyResult<PyObject> {
    let idx_sources: Vec<IndexSource> = sources
        .into_iter()
        .map(|(name, fmt, root, files_root)| IndexSource {
            name,
            fmt,
            root: PathBuf::from(root),
            files_root: PathBuf::from(files_root),
        })
        .collect();
    let meta = BuildMeta {
        root_str,
        sources_json,
        heads_json,
        dirty_json,
        lock_path: lock_path.map(PathBuf::from),
        full_walk: true,
        scan_label: "full".to_string(),
    };
    let res = py.allow_threads(|| onec_core::indexer::build_full(Path::new(db_path), &idx_sources, &meta));
    match res {
        Ok(stats) => stats_to_py(py, &stats),
        Err(e) => Err(pyo3::exceptions::PyRuntimeError::new_err(e)),
    }
}

#[pyfunction]
#[pyo3(signature = (db_path, sources, delta_entries, root_str, sources_json, heads_json, dirty_json, lock_path=None))]
fn build_fts_delta(
    py: Python<'_>,
    db_path: &str,
    sources: Vec<(String, String, String, String)>,
    delta_entries: Vec<(String, usize)>,
    root_str: String,
    sources_json: String,
    heads_json: String,
    dirty_json: String,
    lock_path: Option<String>,
) -> PyResult<PyObject> {
    let idx_sources: Vec<IndexSource> = sources
        .into_iter()
        .map(|(name, fmt, root, files_root)| IndexSource {
            name,
            fmt,
            root: PathBuf::from(root),
            files_root: PathBuf::from(files_root),
        })
        .collect();
    let meta = BuildMeta {
        root_str,
        sources_json,
        heads_json,
        dirty_json,
        lock_path: lock_path.map(PathBuf::from),
        full_walk: false,
        scan_label: "git-delta".to_string(),
    };
    let res = py.allow_threads(|| {
        onec_core::indexer::build_delta(Path::new(db_path), &idx_sources, &delta_entries, &meta)
    });
    match res {
        Ok(stats) => stats_to_py(py, &stats),
        Err(e) => Err(pyo3::exceptions::PyRuntimeError::new_err(e)),
    }
}

#[pymodule]
fn onec_vecgraph_rust(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(core_version, m)?)?;
    m.add_function(wrap_pyfunction!(fts5_available, m)?)?;
    m.add_function(wrap_pyfunction!(strip_comments_strings, m)?)?;
    m.add_function(wrap_pyfunction!(parse_module, m)?)?;
    m.add_function(wrap_pyfunction!(search_tokens, m)?)?;
    m.add_function(wrap_pyfunction!(parse_object_file, m)?)?;
    m.add_function(wrap_pyfunction!(parse_objects_batch, m)?)?;
    m.add_function(wrap_pyfunction!(parse_rights, m)?)?;
    m.add_function(wrap_pyfunction!(parse_rights_meta, m)?)?;
    m.add_function(wrap_pyfunction!(parse_predefined, m)?)?;
    m.add_function(wrap_pyfunction!(parse_dump_info, m)?)?;
    m.add_function(wrap_pyfunction!(parse_form_handlers, m)?)?;
    m.add_function(wrap_pyfunction!(extract_form_text, m)?)?;
    m.add_function(wrap_pyfunction!(sha1_files_batch, m)?)?;
    m.add_function(wrap_pyfunction!(build_fts_full, m)?)?;
    m.add_function(wrap_pyfunction!(build_fts_delta, m)?)?;
    Ok(())
}
