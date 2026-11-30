//! 1C Configurator XML dump parser (1:1 parity with `parsing/dump.py`, `parsing/objects.py`,
//! `parsing/dumpinfo.py`, and `parsing/forms.py`).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::model::{
    template_type_for, CommandRef, ConfigPart, EnumValue, Field, FormHandler, FormRef, MetaObject,
    ModuleRef, Predefined, RightsMeta, RlsEntry, RoleRight, SlimObjectCard, TabularSection,
    TemplateRef, TypeRef, TYPE_FOLDERS,
};
use crate::xml_dom::{
    XmlDoc, NS_DUMPINFO, NS_LOGFORM, NS_MD, NS_PREDEF, NS_ROLES, NS_V8, NS_XR,
};
use crate::xml_types::{render_type_refs, resolve_configurator_type};

const RAW_MAX_CHARS: usize = 2000;

const COMMON_MODULE_FLAGS: &[&str] = &[
    "Global",
    "Server",
    "ServerCall",
    "ClientManagedApplication",
    "ClientOrdinaryApplication",
    "ExternalConnection",
    "Privileged",
];

fn synonym_ru(doc: &XmlDoc, props: Option<usize>) -> String {
    let Some(p) = props else {
        return String::new();
    };
    let Some(syn) = doc.find_child_ns(p, NS_MD, "Synonym") else {
        return String::new();
    };
    let mut fallback = String::new();
    for item in doc.find_children_ns(syn, NS_V8, "item") {
        let Some(content) = doc.find_child_ns(item, NS_V8, "content") else {
            continue;
        };
        let value = doc.node(content).text.trim();
        if value.is_empty() && doc.node(content).text.is_empty() {
            // Note: in Python `if content is None or content.text is None: continue`,
            // empty text yields "" which only wins if lang == "ru".
            // Match Python: if `content` element exists with no text, skip.
            continue;
        }
        let item_lang = doc
            .find_child_ns(item, NS_V8, "lang")
            .map(|l| doc.node(l).text.trim())
            .unwrap_or("");
        if item_lang == "ru" {
            return value.to_string();
        }
        if fallback.is_empty() && !value.is_empty() {
            fallback = value.to_string();
        }
    }
    fallback
}

fn flatten_properties(doc: &XmlDoc, props: Option<usize>) -> BTreeMap<String, String> {
    let mut details = BTreeMap::new();
    let Some(p) = props else {
        return details;
    };
    for &child in &doc.node(p).children {
        let cn = doc.node(child);
        if cn.children.is_empty() {
            let val = cn.text.trim();
            if !val.is_empty() {
                details.insert(cn.local.clone(), val.to_string());
            }
        } else {
            let inner = doc.raw_inner(child).trim();
            if !inner.is_empty() {
                let val = truncate_chars(inner, RAW_MAX_CHARS);
                details.insert(cn.local.clone(), val);
            }
        }
    }
    details
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.char_indices();
    match iter.nth(max_chars) {
        None => s.to_string(),
        Some((byte_idx, _)) => {
            let mut out = String::with_capacity(byte_idx + 16);
            out.push_str(&s[..byte_idx]);
            out.push_str("…(truncated)");
            out
        }
    }
}

fn parse_type_block(doc: &XmlDoc, block: Option<usize>) -> Vec<TypeRef> {
    let mut refs = Vec::new();
    let Some(b) = block else {
        return refs;
    };
    for entry in doc.find_children_ns(b, NS_V8, "Type") {
        let n = doc.node(entry);
        if !n.text.is_empty() {
            refs.push(resolve_configurator_type(&n.text, n.text_prefix_is_cfg, false));
        }
    }
    for entry in doc.find_children_ns(b, NS_V8, "TypeSet") {
        let n = doc.node(entry);
        if !n.text.is_empty() {
            refs.push(resolve_configurator_type(&n.text, n.text_prefix_is_cfg, true));
        }
    }
    refs
}

fn mdref_items(doc: &XmlDoc, container: Option<usize>) -> Vec<String> {
    let Some(c) = container else {
        return Vec::new();
    };
    doc.find_children_ns(c, NS_XR, "Item")
        .filter_map(|i| {
            let t = doc.node(i).text.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        })
        .collect()
}

fn parse_field(doc: &XmlDoc, el: usize, role: &str, owner_fqn: &str) -> Field {
    let props = doc.find_child_ns(el, NS_MD, "Properties");
    let name = doc.text_ns(props, NS_MD, "Name");
    let type_el = props.and_then(|p| doc.find_child_ns(p, NS_MD, "Type"));
    let types = parse_type_block(doc, type_el);
    let type_text = render_type_refs(&types);
    Field {
        fqn: format!("{}.{}.{}", owner_fqn, role, name),
        name,
        role: role.to_string(),
        synonym: synonym_ru(doc, props),
        comment: doc.text_ns(props, NS_MD, "Comment"),
        uuid: doc.attr(el, "uuid"),
        types,
        type_text,
        fill_checking: doc.text_ns(props, NS_MD, "FillChecking"),
    }
}

fn parse_tabular(doc: &XmlDoc, el: usize, owner_fqn: &str) -> TabularSection {
    let props = doc.find_child_ns(el, NS_MD, "Properties");
    let name = doc.text_ns(props, NS_MD, "Name");
    let fqn = format!("{}.TabularSection.{}", owner_fqn, name);
    let mut fields = Vec::new();
    if let Some(children) = doc.find_child_ns(el, NS_MD, "ChildObjects") {
        for attr in doc.find_children_ns(children, NS_MD, "Attribute") {
            fields.push(parse_field(doc, attr, "Attribute", &fqn));
        }
    }
    TabularSection {
        name,
        fqn,
        synonym: synonym_ru(doc, props),
        comment: doc.text_ns(props, NS_MD, "Comment"),
        uuid: doc.attr(el, "uuid"),
        fill_checking: doc.text_ns(props, NS_MD, "FillChecking"),
        fields,
    }
}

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

fn scan_modules(object_dir: Option<&Path>, obj_fqn: &str) -> Vec<ModuleRef> {
    let Some(dir) = object_dir else {
        return Vec::new();
    };
    let ext = dir.join("Ext");
    if !ext.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for p in sorted_dir_entries(&ext) {
        if p.extension().is_some_and(|e| e == "bsl") && p.is_file() {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
            let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            out.push(ModuleRef {
                fqn: format!("{}.Module.{}", obj_fqn, stem),
                module_type: stem,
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
        let ext_dir = tpl_dir.join("Ext");
        if !ext_dir.is_dir() {
            continue;
        }
        let content = sorted_dir_entries(&ext_dir).into_iter().find(|f| {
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
        let descriptor = root.join(format!("{}.xml", tpl_name));
        let syn = if descriptor.is_file() {
            XmlDoc::parse_file(&descriptor)
                .ok()
                .and_then(|d| d.root.map(|r| synonym_ru(&d, Some(r))))
                .unwrap_or_default()
        } else {
            String::new()
        };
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
            synonym: syn,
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
        let module = cmd_dir.join("Ext").join("CommandModule.bsl");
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

fn form_module_path(form_dir: Option<&Path>) -> Option<String> {
    let cand = form_dir?.join("Ext").join("Form").join("Module.bsl");
    if cand.is_file() {
        Some(cand.to_string_lossy().into_owned())
    } else {
        None
    }
}

fn form_xml_path(form_dir: Option<&Path>) -> Option<String> {
    let cand = form_dir?.join("Ext").join("Form.xml");
    if cand.is_file() {
        Some(cand.to_string_lossy().into_owned())
    } else {
        None
    }
}

/// Parse a Configurator metadata XML file into a full `MetaObject` (including Rights / Predefined).
pub fn parse_object_file(
    fqn_hint: Option<&str>,
    xml_path: &Path,
    object_dir: Option<&Path>,
    config_id: &str,
    config_version: Option<&str>,
) -> Result<Option<MetaObject>, String> {
    let doc = XmlDoc::parse_file(xml_path)?;
    let Some(root) = doc.root else {
        return Ok(None);
    };
    let Some(obj_el) = doc.first_child(root) else {
        return Ok(None);
    };
    let mut obj = parse_object_node(&doc, obj_el, config_id, object_dir, fqn_hint);
    obj.config_version = config_version.map(str::to_string);
    if let Some(dir) = object_dir {
        if obj.kind == "Role" {
            let rights_file = dir.join("Ext").join("Rights.xml");
            if rights_file.is_file() {
                obj.rights = parse_rights(&rights_file)?;
            }
        }
        let predef_file = dir.join("Ext").join("Predefined.xml");
        if predef_file.is_file() {
            obj.predefined = parse_predefined(&predef_file, &obj.fqn)?;
        }
    }
    Ok(Some(obj))
}

pub fn parse_object_node(
    doc: &XmlDoc,
    obj_el: usize,
    config_id: &str,
    object_dir: Option<&Path>,
    fqn_hint: Option<&str>,
) -> MetaObject {
    let kind = doc.node(obj_el).local.clone();
    let props = doc.find_child_ns(obj_el, NS_MD, "Properties");
    let name = doc.text_ns(props, NS_MD, "Name");
    let fqn = fqn_hint
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}.{}", kind, name));
    let belonging_raw = doc.text_ns(props, NS_MD, "ObjectBelonging");
    let belonging = if belonging_raw.is_empty() {
        "Own".to_string()
    } else {
        belonging_raw
    };

    let mut obj = MetaObject {
        kind: kind.clone(),
        name: name.clone(),
        fqn: fqn.clone(),
        config_id: config_id.to_string(),
        synonym: synonym_ru(doc, props),
        comment: doc.text_ns(props, NS_MD, "Comment"),
        uuid: doc.attr(obj_el, "uuid"),
        belonging,
        details: flatten_properties(doc, props),
        ..MetaObject::default()
    };

    if kind == "CommonModule" {
        if let Some(p) = props {
            for &flag in COMMON_MODULE_FLAGS {
                obj.flags.insert(flag.to_string(), doc.text_ns(Some(p), NS_MD, flag));
            }
        }
    }

    if kind == "Catalog" {
        if let Some(p) = props {
            obj.owners = mdref_items(doc, doc.find_child_ns(p, NS_MD, "Owners"));
        }
    }

    if kind == "Document" {
        if let Some(p) = props {
            obj.register_records = mdref_items(doc, doc.find_child_ns(p, NS_MD, "RegisterRecords"));
        }
    }

    if kind == "Subsystem" {
        if let Some(p) = props {
            obj.content = mdref_items(doc, doc.find_child_ns(p, NS_MD, "Content"));
        }
        if let Some(children) = doc.find_child_ns(obj_el, NS_MD, "ChildObjects") {
            for sub in doc.find_children_ns(children, NS_MD, "Subsystem") {
                let t = doc.node(sub).text.trim();
                if !t.is_empty() {
                    obj.child_subsystems.push(format!("{}.Subsystem.{}", fqn, t));
                }
            }
        }
    }

    if kind == "EventSubscription" {
        if let Some(p) = props {
            obj.source_types = parse_type_block(doc, doc.find_child_ns(p, NS_MD, "Source"));
            let ev = doc.text_ns(Some(p), NS_MD, "Event");
            obj.event = if ev.is_empty() { None } else { Some(ev) };
            let handler = doc.text_ns(Some(p), NS_MD, "Handler");
            if !handler.is_empty() {
                let parts: Vec<&str> = handler.split('.').collect();
                if parts.len() >= 3 && parts[0] == "CommonModule" {
                    obj.handler_module_fqn = Some(format!("CommonModule.{}", parts[1]));
                    obj.handler_method = Some(parts[2..].join("."));
                }
                obj.handler_raw = Some(handler);
            }
        }
    }

    if let Some(children) = doc.find_child_ns(obj_el, NS_MD, "ChildObjects") {
        for &el in &doc.node(children).children {
            let tag = doc.node(el).local.as_str();
            match tag {
                "Attribute" => obj.fields.push(parse_field(doc, el, "Attribute", &fqn)),
                "Dimension" => obj.fields.push(parse_field(doc, el, "Dimension", &fqn)),
                "Resource" => obj.fields.push(parse_field(doc, el, "Resource", &fqn)),
                "TabularSection" => obj.tabular.push(parse_tabular(doc, el, &fqn)),
                "EnumValue" => {
                    let ep = doc.find_child_ns(el, NS_MD, "Properties");
                    let ev_name = doc.text_ns(ep, NS_MD, "Name");
                    obj.enum_values.push(EnumValue {
                        fqn: format!("{}.EnumValue.{}", fqn, ev_name),
                        name: ev_name,
                        synonym: synonym_ru(doc, ep),
                        comment: doc.text_ns(ep, NS_MD, "Comment"),
                        uuid: doc.attr(el, "uuid"),
                    });
                }
                "Form" => {
                    let form_name = doc.node(el).text.trim();
                    if !form_name.is_empty() {
                        let form_dir = object_dir.map(|d| d.join("Forms").join(form_name));
                        obj.forms.push(FormRef {
                            fqn: format!("{}.Form.{}", fqn, form_name),
                            name: form_name.to_string(),
                            module_path: form_module_path(form_dir.as_deref()),
                            form_path: form_xml_path(form_dir.as_deref()),
                        });
                    }
                }
                _ => {}
            }
        }
    }

    obj.templates = scan_templates(object_dir, &fqn);
    obj.commands = scan_commands(object_dir, &fqn);

    if kind == "CommonForm" {
        if let Some(dir) = object_dir {
            let fp = form_xml_path(Some(dir));
            let mp = form_module_path(Some(dir));
            if fp.is_some() || mp.is_some() {
                obj.forms.push(FormRef {
                    name: name.clone(),
                    fqn: format!("{}.Form", fqn),
                    module_path: mp,
                    form_path: fp,
                });
            }
        }
    }

    obj.modules = scan_modules(object_dir, &fqn);
    obj
}

/// Fast slim extraction strictly for FTS5 object cards (skips directory scans, details, rights, types).
pub fn parse_slim_object_card(xml_path: &Path) -> Result<Option<SlimObjectCard>, String> {
    let doc = XmlDoc::parse_file(xml_path)?;
    let Some(root) = doc.root else {
        return Ok(None);
    };
    let Some(obj_el) = doc.first_child(root) else {
        return Ok(None);
    };
    let props = doc.find_child_ns(obj_el, NS_MD, "Properties");
    let mut card = SlimObjectCard {
        kind: doc.node(obj_el).local.clone(),
        name: doc.text_ns(props, NS_MD, "Name"),
        synonym: synonym_ru(&doc, props),
        ..SlimObjectCard::default()
    };
    if let Some(children) = doc.find_child_ns(obj_el, NS_MD, "ChildObjects") {
        for &el in &doc.node(children).children {
            match doc.node(el).local.as_str() {
                "Attribute" | "Dimension" | "Resource" => {
                    let fp = doc.find_child_ns(el, NS_MD, "Properties");
                    card.fields
                        .push((doc.text_ns(fp, NS_MD, "Name"), synonym_ru(&doc, fp)));
                }
                "TabularSection" => {
                    let tp = doc.find_child_ns(el, NS_MD, "Properties");
                    let tname = doc.text_ns(tp, NS_MD, "Name");
                    let tsyn = synonym_ru(&doc, tp);
                    let mut fnames = Vec::new();
                    if let Some(tc) = doc.find_child_ns(el, NS_MD, "ChildObjects") {
                        for attr in doc.find_children_ns(tc, NS_MD, "Attribute") {
                            let ap = doc.find_child_ns(attr, NS_MD, "Properties");
                            fnames.push(doc.text_ns(ap, NS_MD, "Name"));
                        }
                    }
                    card.tabular.push((tname, tsyn, fnames));
                }
                "EnumValue" => {
                    let ep = doc.find_child_ns(el, NS_MD, "Properties");
                    card.enum_values
                        .push((doc.text_ns(ep, NS_MD, "Name"), synonym_ru(&doc, ep)));
                }
                _ => {}
            }
        }
    }
    Ok(Some(card))
}

/// Parse `Roles/<Role>/Ext/Rights.xml` (or EDT `Rights.rights`) -> per-object rights + RLS.
pub fn parse_rights(path: &Path) -> Result<Vec<RoleRight>, String> {
    let doc = XmlDoc::parse_file(path)?;
    let Some(root) = doc.root else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for obj in doc.find_children_ns(root, NS_ROLES, "object") {
        let obj_name = doc.text_ns(Some(obj), NS_ROLES, "name");
        let mut rights = BTreeMap::new();
        let mut restrictions = BTreeMap::new();
        for r in doc.find_children_ns(obj, NS_ROLES, "right") {
            let rname = doc.text_ns(Some(r), NS_ROLES, "name");
            let rval = doc
                .text_ns(Some(r), NS_ROLES, "value")
                .eq_ignore_ascii_case("true");
            if !rname.is_empty() {
                rights.insert(rname.clone(), rval);
                let mut rls_entries = Vec::new();
                for rbc in doc.find_children_ns(r, NS_ROLES, "restrictionByCondition") {
                    let cond = doc.text_ns(Some(rbc), NS_ROLES, "condition");
                    let fields_vec: Vec<&str> = doc
                        .find_children_ns(rbc, NS_ROLES, "field")
                        .map(|f| doc.node(f).text.trim())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !cond.is_empty() || !fields_vec.is_empty() {
                        rls_entries.push(RlsEntry {
                            condition: if cond.is_empty() { None } else { Some(cond) },
                            fields: if fields_vec.is_empty() {
                                None
                            } else {
                                Some(fields_vec.join(", "))
                            },
                        });
                    }
                }
                if !rls_entries.is_empty() {
                    restrictions.insert(rname, rls_entries);
                }
            }
        }
        if !obj_name.is_empty() {
            out.push(RoleRight {
                object_fqn: obj_name,
                rights,
                restrictions,
            });
        }
    }
    Ok(out)
}

/// Parse top-level role flags and RLS restriction templates from `Rights.xml` / `Rights.rights`.
pub fn parse_rights_meta(path: &Path) -> RightsMeta {
    let Ok(doc) = XmlDoc::parse_file(path) else {
        return RightsMeta::default();
    };
    let Some(root) = doc.root else {
        return RightsMeta::default();
    };
    let mut templates = Vec::new();
    for tpl in doc.find_children_ns(root, NS_ROLES, "restrictionTemplate") {
        let tname = doc.text_ns(Some(tpl), NS_ROLES, "name");
        let tcond = doc.text_ns(Some(tpl), NS_ROLES, "condition");
        if !tname.is_empty() || !tcond.is_empty() {
            templates.push((tname, tcond));
        }
    }
    RightsMeta {
        set_for_new_objects: doc
            .text_ns(Some(root), NS_ROLES, "setForNewObjects")
            .eq_ignore_ascii_case("true"),
        set_for_attributes_by_default: doc
            .text_ns(Some(root), NS_ROLES, "setForAttributesByDefault")
            .eq_ignore_ascii_case("true"),
        independent_rights_of_child_objects: doc
            .text_ns(Some(root), NS_ROLES, "independentRightsOfChildObjects")
            .eq_ignore_ascii_case("true"),
        restriction_templates: templates,
    }
}

/// Parse `<Object>/Ext/Predefined.xml` -> predefined items.
pub fn parse_predefined(path: &Path, owner_fqn: &str) -> Result<Vec<Predefined>, String> {
    let doc = XmlDoc::parse_file(path)?;
    let Some(root) = doc.root else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for item in doc.find_children_ns(root, NS_PREDEF, "Item") {
        let name = doc.text_ns(Some(item), NS_PREDEF, "Name");
        if name.is_empty() {
            continue;
        }
        out.push(Predefined {
            fqn: format!("{}.Predefined.{}", owner_fqn, name),
            name,
            code: doc.text_ns(Some(item), NS_PREDEF, "Code"),
            description: doc.text_ns(Some(item), NS_PREDEF, "Description"),
            is_folder: doc
                .text_ns(Some(item), NS_PREDEF, "IsFolder")
                .eq_ignore_ascii_case("true"),
            uuid: doc.attr(item, "id"),
        });
    }
    Ok(out)
}

/// Parse `ConfigDumpInfo.xml` -> `{object_fqn: configVersion}`.
pub fn parse_dump_info(part_dir: &Path) -> BTreeMap<String, String> {
    let path = part_dir.join("ConfigDumpInfo.xml");
    if !path.is_file() {
        return BTreeMap::new();
    }
    let Ok(doc) = XmlDoc::parse_file(&path) else {
        return BTreeMap::new();
    };
    let Some(root) = doc.root else {
        return BTreeMap::new();
    };
    let Some(versions) = doc.find_child_ns(root, NS_DUMPINFO, "ConfigVersions") else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for md in doc.find_children_ns(versions, NS_DUMPINFO, "Metadata") {
        if let (Some(name), Some(ver)) = (doc.attr(md, "name"), doc.attr(md, "configVersion")) {
            if !name.is_empty() && !ver.is_empty() {
                out.insert(name, ver);
            }
        }
    }
    out
}

/// Parse Configurator managed form (`Ext/Form.xml`) event handlers.
pub fn parse_form_handlers(path: &Path) -> Vec<FormHandler> {
    let Ok(doc) = XmlDoc::parse_file(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, n) in doc.nodes.iter().enumerate() {
        if n.ns == NS_LOGFORM && n.local == "Event" {
            let handler = n.text.trim();
            if handler.is_empty() {
                continue;
            }
            let item_el = n.parent.and_then(|ev_parent| doc.node(ev_parent).parent);
            out.push(FormHandler {
                event: doc.attr(idx, "name"),
                handler: handler.to_string(),
                element: item_el.and_then(|el| doc.attr(el, "name")),
            });
        }
    }
    out
}

/// Extract human-readable `<v8:content>` texts from a Configurator `Ext/Form.xml`.
pub fn extract_form_text(path: &Path, max_items: usize, max_len: usize) -> String {
    let Ok(doc) = XmlDoc::parse_file(path) else {
        return String::new();
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut parts: Vec<String> = Vec::new();
    for n in &doc.nodes {
        if n.ns == NS_V8 && n.local == "content" {
            let t = n.text.trim();
            if !t.is_empty() && seen.insert(t.to_string()) {
                parts.push(t.to_string());
                if parts.len() >= max_items {
                    break;
                }
            }
        }
    }
    let joined = parts.join(" · ");
    joined.chars().take(max_len).collect()
}

/// Discover Configurator dump parts (base + extensions) in `root`.
pub fn discover_parts(root: &Path) -> Result<Vec<ConfigPart>, String> {
    let mut candidates = Vec::new();
    if root.join("Configuration.xml").is_file() {
        candidates.push(root.to_path_buf());
    }
    for child in sorted_dir_entries(root) {
        if child.is_dir() && child.join("Configuration.xml").is_file() {
            candidates.push(child);
        }
    }
    let mut parts = Vec::with_capacity(candidates.len());
    for dir in candidates {
        parts.push(read_part(&dir)?);
    }
    parts.sort_by(|a, b| a.is_extension.cmp(&b.is_extension).then(a.name.cmp(&b.name)));
    Ok(parts)
}

fn read_part(part_dir: &Path) -> Result<ConfigPart, String> {
    let doc = XmlDoc::parse_file(&part_dir.join("Configuration.xml"))?;
    let cfg = doc.root.and_then(|r| doc.first_child(r));
    let props = cfg.and_then(|c| doc.find_child_ns(c, NS_MD, "Properties"));
    let name = doc.text_ns(props, NS_MD, "Name");
    let purpose_raw = doc.text_ns(props, NS_MD, "ConfigurationExtensionPurpose");
    let purpose = if purpose_raw.is_empty() {
        None
    } else {
        Some(purpose_raw)
    };
    let is_ext = purpose.is_some()
        || props
            .and_then(|p| doc.find_child_ns(p, NS_MD, "ObjectBelonging"))
            .is_some();
    Ok(ConfigPart {
        config_id: if is_ext {
            format!("ext:{}", name)
        } else {
            "base".to_string()
        },
        name,
        root_dir: part_dir.to_string_lossy().into_owned(),
        is_extension: is_ext,
        purpose,
        name_prefix: doc.text_ns(props, NS_MD, "NamePrefix"),
        uuid: cfg.and_then(|c| doc.attr(c, "uuid")),
        synonym: synonym_ru(&doc, props),
        fmt: "configurator".to_string(),
    })
}

fn iter_subsystems(folder: &Path, parent_fqn: &str, acc: &mut Vec<(String, PathBuf, PathBuf)>) {
    for p in sorted_dir_entries(folder) {
        if p.extension().is_some_and(|e| e == "xml") && p.is_file() {
            let name = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let fqn = if parent_fqn.is_empty() {
                format!("Subsystem.{}", name)
            } else {
                format!("{}.Subsystem.{}", parent_fqn, name)
            };
            let obj_dir = folder.join(name);
            acc.push((fqn.clone(), p, obj_dir.clone()));
            let nested = obj_dir.join("Subsystems");
            if nested.is_dir() {
                iter_subsystems(&nested, &fqn, acc);
            }
        }
    }
}

/// List `(fqn, xml_path, object_dir)` for every metadata object file in a Configurator part.
pub fn iter_object_files(part_dir: &Path) -> Vec<(String, PathBuf, PathBuf)> {
    let mut files = Vec::new();
    for &(folder_name, kind) in TYPE_FOLDERS {
        let folder = part_dir.join(folder_name);
        if !folder.is_dir() {
            continue;
        }
        if folder_name == "Subsystems" {
            iter_subsystems(&folder, "", &mut files);
        } else {
            for p in sorted_dir_entries(&folder) {
                if p.extension().is_some_and(|e| e == "xml") && p.is_file() {
                    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
                    let obj_dir = folder.join(&stem);
                    files.push((format!("{}.{}", kind, stem), p, obj_dir));
                }
            }
        }
    }
    files
}
