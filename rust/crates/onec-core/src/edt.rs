//! 1C:EDT `.mdo` / `.form` project parser (1:1 parity with `parsing/edt/reader.py`,
//! `parsing/edt/objects.py`, and `parsing/edt/forms.py`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::configurator::parse_rights;
use crate::model::{
    template_type_for, CommandRef, ConfigPart, EnumValue, Field, FormHandler, FormRef, MetaObject,
    ModuleRef, Predefined, SlimObjectCard, TabularSection, TemplateRef, TypeRef, TYPE_FOLDERS,
};
use crate::xml_dom::XmlDoc;
use crate::xml_types::{render_type_refs, resolve_edt_type};

const DETAIL_SKIP: &[&str] = &[
    "name",
    "synonym",
    "comment",
    "objectBelonging",
    "uuid",
    "attributes",
    "dimensions",
    "resources",
    "tabularSections",
    "enumValues",
    "forms",
    "templates",
    "commands",
    "commandGroups",
    "owners",
    "registerRecords",
    "content",
    "subsystems",
    "producedTypes",
    "standardAttributes",
    "internalInfo",
    "source",
];

const COMMON_MODULE_FLAGS: &[(&str, &str)] = &[
    ("global", "Global"),
    ("server", "Server"),
    ("serverCall", "ServerCall"),
    ("clientManagedApplication", "ClientManagedApplication"),
    ("clientOrdinaryApplication", "ClientOrdinaryApplication"),
    ("externalConnection", "ExternalConnection"),
    ("privileged", "Privileged"),
];

const MODULE_STEMS: &[&str] = &[
    "ObjectModule",
    "ManagerModule",
    "RecordSetModule",
    "ValueManagerModule",
    "CommandModule",
    "Module",
    "RecordManagerModule",
];

fn sorted_dir_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    if cfg!(windows) {
        paths.sort_by_cached_key(|p| p.to_string_lossy().to_lowercase());
    } else {
        paths.sort();
    }
    paths
}

fn synonym_ru(doc: &XmlDoc, el: usize) -> String {
    let mut fallback = String::new();
    for syn in doc.find_children_local(el, "synonym") {
        let val = doc.text_local(Some(syn), "value");
        if val.is_empty() {
            continue;
        }
        if doc.text_local(Some(syn), "key") == "ru" {
            return val;
        }
        if fallback.is_empty() {
            fallback = val;
        }
    }
    fallback
}

fn child_texts(doc: &XmlDoc, el: usize, name: &str) -> Vec<String> {
    doc.find_children_local(el, name)
        .filter_map(|c| {
            let t = doc.node(c).text.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        })
        .collect()
}

fn parse_edt_type(doc: &XmlDoc, type_el: Option<usize>) -> Vec<TypeRef> {
    let mut refs = Vec::new();
    let Some(t) = type_el else {
        return refs;
    };
    for entry in doc.find_children_local(t, "types") {
        let txt = doc.node(entry).text.trim();
        if !txt.is_empty() {
            refs.push(resolve_edt_type(txt, false));
        }
    }
    for entry in doc.find_children_local(t, "typeSet") {
        let txt = doc.node(entry).text.trim();
        if !txt.is_empty() {
            refs.push(resolve_edt_type(txt, true));
        }
    }
    refs
}

fn parse_predefined_rec(doc: &XmlDoc, parent: usize, owner_fqn: &str, out: &mut Vec<Predefined>) {
    let mut children: Vec<usize> = doc.find_children_local(parent, "items").collect();
    children.extend(doc.find_children_local(parent, "content"));
    for el in children {
        let name = doc.text_local(Some(el), "name");
        if !name.is_empty() {
            out.push(Predefined {
                fqn: format!("{}.Predefined.{}", owner_fqn, name),
                name,
                code: doc.text_local(Some(el), "code"),
                description: doc.text_local(Some(el), "description"),
                is_folder: doc
                    .text_local(Some(el), "isFolder")
                    .eq_ignore_ascii_case("true"),
                uuid: doc.attr(el, "id"),
            });
        }
        parse_predefined_rec(doc, el, owner_fqn, out);
    }
}

fn parse_field(doc: &XmlDoc, el: usize, role: &str, owner_fqn: &str) -> Field {
    let name = doc.text_local(Some(el), "name");
    let types = parse_edt_type(doc, doc.find_child_local(el, "type"));
    let type_text = render_type_refs(&types);
    Field {
        fqn: format!("{}.{}.{}", owner_fqn, role, name),
        name,
        role: role.to_string(),
        synonym: synonym_ru(doc, el),
        comment: doc.text_local(Some(el), "comment"),
        uuid: doc.attr(el, "uuid"),
        types,
        type_text,
        fill_checking: doc.text_local(Some(el), "fillChecking"),
    }
}

fn parse_tabular(doc: &XmlDoc, el: usize, owner_fqn: &str) -> TabularSection {
    let name = doc.text_local(Some(el), "name");
    let fqn = format!("{}.TabularSection.{}", owner_fqn, name);
    let fields = doc
        .find_children_local(el, "attributes")
        .map(|attr| parse_field(doc, attr, "Attribute", &fqn))
        .collect();
    TabularSection {
        name,
        fqn,
        synonym: synonym_ru(doc, el),
        comment: doc.text_local(Some(el), "comment"),
        uuid: doc.attr(el, "uuid"),
        fill_checking: doc.text_local(Some(el), "fillChecking"),
        fields,
    }
}

fn scan_modules(object_dir: Option<&Path>, obj_fqn: &str) -> Vec<ModuleRef> {
    let Some(dir) = object_dir else {
        return Vec::new();
    };
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for p in sorted_dir_entries(dir) {
        if p.extension().is_some_and(|e| e == "bsl") && p.is_file() {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if !MODULE_STEMS.contains(&stem) {
                continue;
            }
            let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            out.push(ModuleRef {
                fqn: format!("{}.Module.{}", obj_fqn, stem),
                module_type: stem.to_string(),
                path: p.to_string_lossy().into_owned(),
                size,
            });
        }
    }
    out
}

fn scan_templates(object_dir: Option<&Path>, obj_fqn: &str) -> Vec<TemplateRef> {
    let Some(dir) = object_dir else {
        return Vec::new();
    };
    let root = dir.join("Templates");
    if !root.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for tpl_dir in sorted_dir_entries(&root) {
        if !tpl_dir.is_dir() {
            continue;
        }
        let content = sorted_dir_entries(&tpl_dir).into_iter().find(|f| {
            f.is_file()
                && f.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("Template."))
        });
        let Some(content) = content else {
            continue;
        };
        let tpl_name = tpl_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let suffix = content
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e))
            .unwrap_or_default();
        let size = std::fs::metadata(&content).map(|m| m.len()).unwrap_or(0);
        out.push(TemplateRef {
            fqn: format!("{}.Template.{}", obj_fqn, tpl_name),
            name: tpl_name,
            template_type: template_type_for(&suffix).to_string(),
            path: content.to_string_lossy().into_owned(),
            size,
            synonym: String::new(),
        });
    }
    out
}

fn scan_commands(object_dir: Option<&Path>, obj_fqn: &str) -> Vec<CommandRef> {
    let Some(dir) = object_dir else {
        return Vec::new();
    };
    let root = dir.join("Commands");
    if !root.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for cmd_dir in sorted_dir_entries(&root) {
        if !cmd_dir.is_dir() {
            continue;
        }
        let cmd_name = cmd_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let module = cmd_dir.join("CommandModule.bsl");
        out.push(CommandRef {
            fqn: format!("{}.Command.{}", obj_fqn, cmd_name),
            name: cmd_name,
            module_path: if module.is_file() {
                Some(module.to_string_lossy().into_owned())
            } else {
                None
            },
            synonym: String::new(),
        });
    }
    out
}

fn form_paths(object_dir: Option<&Path>, form_name: &str) -> (Option<String>, Option<String>) {
    let Some(dir) = object_dir else {
        return (None, None);
    };
    let base = dir.join("Forms").join(form_name);
    let m = base.join("Module.bsl");
    let f = base.join("Form.form");
    (
        if m.is_file() {
            Some(m.to_string_lossy().into_owned())
        } else {
            None
        },
        if f.is_file() {
            Some(f.to_string_lossy().into_owned())
        } else {
            None
        },
    )
}

/// Parse an EDT `.mdo` file into a full `MetaObject` (including `Rights.rights` for roles).
pub fn parse_object_file(
    fqn: &str,
    mdo_path: &Path,
    object_dir: Option<&Path>,
    config_id: &str,
    config_version: Option<&str>,
) -> Result<Option<MetaObject>, String> {
    let doc = XmlDoc::parse_file(mdo_path)?;
    let Some(obj_el) = doc.root else {
        return Ok(None);
    };
    let kind = fqn.split('.').next().unwrap_or("").to_string();
    let name_raw = doc.text_local(Some(obj_el), "name");
    let name = if name_raw.is_empty() {
        fqn.split_once('.').map(|(_, r)| r).unwrap_or("").to_string()
    } else {
        name_raw
    };
    let belonging_raw = doc.text_local(Some(obj_el), "objectBelonging");
    let belonging = if belonging_raw.is_empty() {
        "Own".to_string()
    } else {
        belonging_raw
    };

    let mut obj = MetaObject {
        kind: kind.clone(),
        name,
        fqn: fqn.to_string(),
        config_id: config_id.to_string(),
        synonym: synonym_ru(&doc, obj_el),
        comment: doc.text_local(Some(obj_el), "comment"),
        uuid: doc.attr(obj_el, "uuid"),
        belonging,
        config_version: config_version.map(str::to_string),
        ..MetaObject::default()
    };

    // Flatten leaf scalar details excluding DETAIL_SKIP
    for &c in &doc.node(obj_el).children {
        let cn = doc.node(c);
        if !cn.children.is_empty() || DETAIL_SKIP.contains(&cn.local.as_str()) {
            continue;
        }
        let val = cn.text.trim();
        if !val.is_empty() {
            obj.details.insert(cn.local.clone(), val.to_string());
        }
    }

    if kind == "CommonModule" {
        for &(edt_name, flag) in COMMON_MODULE_FLAGS {
            let val = doc.text_local(Some(obj_el), edt_name);
            if !val.is_empty() {
                obj.flags.insert(flag.to_string(), val);
            }
        }
    }

    for attr in doc.find_children_local(obj_el, "attributes") {
        obj.fields.push(parse_field(&doc, attr, "Attribute", fqn));
    }
    for dim in doc.find_children_local(obj_el, "dimensions") {
        obj.fields.push(parse_field(&doc, dim, "Dimension", fqn));
    }
    for res in doc.find_children_local(obj_el, "resources") {
        obj.fields.push(parse_field(&doc, res, "Resource", fqn));
    }
    for ts in doc.find_children_local(obj_el, "tabularSections") {
        obj.tabular.push(parse_tabular(&doc, ts, fqn));
    }
    for ev in doc.find_children_local(obj_el, "enumValues") {
        let ev_name = doc.text_local(Some(ev), "name");
        obj.enum_values.push(EnumValue {
            fqn: format!("{}.EnumValue.{}", fqn, ev_name),
            name: ev_name,
            synonym: synonym_ru(&doc, ev),
            comment: doc.text_local(Some(ev), "comment"),
            uuid: doc.attr(ev, "uuid"),
        });
    }
    for fm in doc.find_children_local(obj_el, "forms") {
        let form_name = doc.text_local(Some(fm), "name");
        if form_name.is_empty() {
            continue;
        }
        let (mp, fp) = form_paths(object_dir, &form_name);
        obj.forms.push(FormRef {
            fqn: format!("{}.Form.{}", fqn, form_name),
            name: form_name,
            module_path: mp,
            form_path: fp,
        });
    }

    obj.templates = scan_templates(object_dir, fqn);
    obj.commands = scan_commands(object_dir, fqn);
    obj.owners = child_texts(&doc, obj_el, "owners");
    obj.register_records = child_texts(&doc, obj_el, "registerRecords");
    obj.content = child_texts(&doc, obj_el, "content");
    for child in child_texts(&doc, obj_el, "subsystems") {
        obj.child_subsystems.push(format!("{}.Subsystem.{}", fqn, child));
    }

    if let Some(src) = doc.find_child_local(obj_el, "source") {
        obj.source_types = parse_edt_type(&doc, Some(src));
    }
    let ev = doc.text_local(Some(obj_el), "event");
    obj.event = if ev.is_empty() { None } else { Some(ev) };
    let handler = doc.text_local(Some(obj_el), "handler");
    if !handler.is_empty() {
        let parts: Vec<&str> = handler.split('.').collect();
        if parts.len() >= 3 && parts[0] == "CommonModule" {
            obj.handler_module_fqn = Some(format!("CommonModule.{}", parts[1]));
            obj.handler_method = Some(parts[2..].join("."));
        }
        obj.handler_raw = Some(handler);
    }

    if let Some(pre) = doc.find_child_local(obj_el, "predefined") {
        parse_predefined_rec(&doc, pre, fqn, &mut obj.predefined);
    }
    obj.modules = scan_modules(object_dir, fqn);

    if kind == "Role" {
        if let Some(dir) = object_dir {
            let rights_file = dir.join("Rights.rights");
            if rights_file.is_file() {
                obj.rights = parse_rights(&rights_file)?;
            }
        }
    }

    Ok(Some(obj))
}

/// Fast slim extraction strictly for FTS5 object cards on EDT `.mdo` files.
pub fn parse_slim_object_card(fqn: &str, mdo_path: &Path) -> Result<Option<SlimObjectCard>, String> {
    let doc = XmlDoc::parse_file(mdo_path)?;
    let Some(obj_el) = doc.root else {
        return Ok(None);
    };
    let kind = fqn.split('.').next().unwrap_or("").to_string();
    let name_raw = doc.text_local(Some(obj_el), "name");
    let name = if name_raw.is_empty() {
        fqn.split_once('.').map(|(_, r)| r).unwrap_or("").to_string()
    } else {
        name_raw
    };
    let mut card = SlimObjectCard {
        kind,
        name,
        synonym: synonym_ru(&doc, obj_el),
        ..SlimObjectCard::default()
    };
    for tag in ["attributes", "dimensions", "resources"] {
        for el in doc.find_children_local(obj_el, tag) {
            card.fields
                .push((doc.text_local(Some(el), "name"), synonym_ru(&doc, el)));
        }
    }
    for ts in doc.find_children_local(obj_el, "tabularSections") {
        let tname = doc.text_local(Some(ts), "name");
        let tsyn = synonym_ru(&doc, ts);
        let fnames = doc
            .find_children_local(ts, "attributes")
            .map(|a| doc.text_local(Some(a), "name"))
            .collect();
        card.tabular.push((tname, tsyn, fnames));
    }
    for ev in doc.find_children_local(obj_el, "enumValues") {
        card.enum_values
            .push((doc.text_local(Some(ev), "name"), synonym_ru(&doc, ev)));
    }
    Ok(Some(card))
}

/// Parse EDT managed form (`.form`) event handlers.
pub fn parse_form_handlers(path: &Path) -> Vec<FormHandler> {
    let Ok(doc) = XmlDoc::parse_file(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, n) in doc.nodes.iter().enumerate() {
        if n.ns == crate::xml_dom::NS_NONE && n.local == "handlers" {
            let event = doc.text_local(Some(idx), "event");
            let handler = doc.text_local(Some(idx), "name");
            if event.is_empty() || handler.is_empty() {
                continue;
            }
            let element = n.parent.and_then(|p| {
                let nm = doc.text_local(Some(p), "name");
                if nm.is_empty() {
                    None
                } else {
                    Some(nm)
                }
            });
            out.push(FormHandler {
                event: Some(event),
                handler,
                element,
            });
        }
    }
    out
}

/// Extract human-readable captions (`<title>` and `<toolTip>`) from an EDT `.form` file.
pub fn extract_form_text(path: &Path, max_items: usize, max_len: usize) -> String {
    let Ok(doc) = XmlDoc::parse_file(path) else {
        return String::new();
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut parts: Vec<String> = Vec::new();
    for caption_tag in ["title", "toolTip"] {
        for (idx, n) in doc.nodes.iter().enumerate() {
            if n.ns == crate::xml_dom::NS_NONE && n.local == caption_tag {
                let val = doc.text_local(Some(idx), "value");
                if !val.is_empty() && seen.insert(val.clone()) {
                    parts.push(val);
                    if parts.len() >= max_items {
                        let joined = parts.join(" · ");
                        return joined.chars().take(max_len).collect();
                    }
                }
            }
        }
    }
    let joined = parts.join(" · ");
    joined.chars().take(max_len).collect()
}

pub fn is_edt_project(dir: &Path) -> bool {
    dir.join("src")
        .join("Configuration")
        .join("Configuration.mdo")
        .is_file()
}

pub fn discover_parts(root: &Path) -> Result<Vec<ConfigPart>, String> {
    let mut candidates = Vec::new();
    if is_edt_project(root) {
        candidates.push(root.to_path_buf());
    } else {
        for child in sorted_dir_entries(root) {
            if child.is_dir() && is_edt_project(&child) {
                candidates.push(child);
            }
        }
    }
    let mut parts = Vec::with_capacity(candidates.len());
    for dir in candidates {
        parts.push(read_project(&dir)?);
    }
    parts.sort_by(|a, b| a.is_extension.cmp(&b.is_extension).then(a.name.cmp(&b.name)));
    Ok(parts)
}

fn read_project(proj_dir: &Path) -> Result<ConfigPart, String> {
    let mdo = proj_dir
        .join("src")
        .join("Configuration")
        .join("Configuration.mdo");
    let doc = XmlDoc::parse_file(&mdo)?;
    let root = doc.root.ok_or_else(|| format!("Empty .mdo: {}", mdo.display()))?;
    let name = doc.text_local(Some(root), "name");
    let purpose_raw = doc.text_local(Some(root), "configurationExtensionPurpose");
    let purpose = if purpose_raw.is_empty() {
        None
    } else {
        Some(purpose_raw)
    };
    let is_ext = purpose.is_some();
    Ok(ConfigPart {
        config_id: if is_ext {
            format!("ext:{}", name)
        } else {
            "base".to_string()
        },
        name,
        root_dir: proj_dir.to_string_lossy().into_owned(),
        is_extension: is_ext,
        purpose,
        name_prefix: doc.text_local(Some(root), "namePrefix"),
        uuid: doc.attr(root, "uuid"),
        synonym: synonym_ru(&doc, root),
        fmt: "edt".to_string(),
    })
}

fn iter_subsystems(folder: &Path, parent_fqn: &str, acc: &mut Vec<(String, PathBuf, PathBuf)>) {
    for sub_dir in sorted_dir_entries(folder) {
        if !sub_dir.is_dir() {
            continue;
        }
        let name = sub_dir.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let mdo = sub_dir.join(format!("{}.mdo", name));
        if !mdo.is_file() {
            continue;
        }
        let fqn = if parent_fqn.is_empty() {
            format!("Subsystem.{}", name)
        } else {
            format!("{}.Subsystem.{}", parent_fqn, name)
        };
        acc.push((fqn.clone(), mdo, sub_dir.clone()));
        let nested = sub_dir.join("Subsystems");
        if nested.is_dir() {
            iter_subsystems(&nested, &fqn, acc);
        }
    }
}

/// List `(fqn, mdo_path, object_dir)` for every EDT metadata object in a project's `src/`.
pub fn iter_object_files(src_dir: &Path) -> Vec<(String, PathBuf, PathBuf)> {
    let mut files = Vec::new();
    for &(folder_name, kind) in TYPE_FOLDERS {
        let folder = src_dir.join(folder_name);
        if !folder.is_dir() {
            continue;
        }
        if folder_name == "Subsystems" {
            iter_subsystems(&folder, "", &mut files);
        } else {
            for obj_dir in sorted_dir_entries(&folder) {
                if !obj_dir.is_dir() {
                    continue;
                }
                let name = obj_dir.file_name().and_then(|s| s.to_str()).unwrap_or("");
                let mdo = obj_dir.join(format!("{}.mdo", name));
                if mdo.is_file() {
                    files.push((format!("{}.{}", kind, name), mdo, obj_dir));
                }
            }
        }
    }
    files
}
