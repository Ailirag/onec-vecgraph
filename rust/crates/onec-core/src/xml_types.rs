//! 1C type reference parsing (`cfg:CatalogRef.X`, `CatalogRef.X`, `xs:string`, etc.).

use crate::model::TypeRef;

/// Category suffixes of generated 1C types, longest first so e.g. `RecordKey` matches before `Record`.
const CATEGORIES: &[&str] = &[
    "RecordKey",
    "RecordManager",
    "RecordSet",
    "TabularSectionRow",
    "TabularSection",
    "Selection",
    "Manager",
    "Object",
    "Record",
    "List",
    "Ref",
];

#[inline]
fn alias_kind(root: &str) -> &str {
    if root == "ConstantValue" {
        "Constant"
    } else {
        root
    }
}

/// Match `^(?P<root>.+?)(?P<cat>RecordKey|...|Ref)\.(?P<name>.+)$`
pub fn split_ref_local(local: &str) -> Option<(&str, &str)> {
    let dot = local.find('.')?;
    let lhs = &local[..dot];
    let name = &local[dot + 1..];
    if lhs.is_empty() || name.is_empty() {
        return None;
    }
    for cat in CATEGORIES {
        if let Some(root) = lhs.strip_suffix(cat) {
            if !root.is_empty() {
                return Some((alias_kind(root), name));
            }
        }
    }
    None
}

/// Resolve a Configurator XML `<v8:Type>` / `<v8:TypeSet>` entry where `is_cfg_ns` indicates
/// that the QName prefix resolved to `http://v8.1c.ru/8.1/data/enterprise/current-config`.
pub fn resolve_configurator_type(raw_value: &str, is_cfg_ns: bool, is_typeset: bool) -> TypeRef {
    let value = raw_value.trim();
    let mut tr = if let Some((_prefix, local)) = value.split_once(':') {
        if !local.is_empty() && is_cfg_ns {
            if let Some((root, name)) = split_ref_local(local) {
                TypeRef {
                    raw: value.to_string(),
                    category: "reference".to_string(),
                    ref_kind: Some(root.to_string()),
                    ref_name: Some(name.to_string()),
                }
            } else if let Some((root, name)) = local.split_once('.') {
                if !name.is_empty() {
                    TypeRef {
                        raw: value.to_string(),
                        category: "reference".to_string(),
                        ref_kind: Some(alias_kind(root).to_string()),
                        ref_name: Some(name.to_string()),
                    }
                } else {
                    TypeRef {
                        raw: value.to_string(),
                        category: "reference".to_string(),
                        ref_kind: None,
                        ref_name: None,
                    }
                }
            } else {
                TypeRef {
                    raw: value.to_string(),
                    category: "reference".to_string(),
                    ref_kind: None,
                    ref_name: None,
                }
            }
        } else {
            TypeRef {
                raw: value.to_string(),
                category: "primitive".to_string(),
                ref_kind: None,
                ref_name: None,
            }
        }
    } else {
        TypeRef {
            raw: value.to_string(),
            category: "primitive".to_string(),
            ref_kind: None,
            ref_name: None,
        }
    };
    if is_typeset {
        tr.category = "typeset".to_string();
    }
    tr
}

/// Resolve an EDT `<types>` / `<typeSet>` entry (no `cfg:` prefix, e.g. `CatalogRef.Пользователи`).
pub fn resolve_edt_type(raw_value: &str, is_typeset: bool) -> TypeRef {
    let value = raw_value.trim();
    let mut tr = if let Some((root, name)) = split_ref_local(value) {
        TypeRef {
            raw: value.to_string(),
            category: "reference".to_string(),
            ref_kind: Some(root.to_string()),
            ref_name: Some(name.to_string()),
        }
    } else {
        TypeRef {
            raw: value.to_string(),
            category: "primitive".to_string(),
            ref_kind: None,
            ref_name: None,
        }
    };
    if is_typeset {
        tr.category = "typeset".to_string();
    }
    tr
}

pub fn render_type_refs(refs: &[TypeRef]) -> String {
    let mut out = String::new();
    for (i, r) in refs.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&r.raw);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_refs_and_primitives() {
        let r1 = resolve_configurator_type("cfg:CatalogRef.AI_Провайдеры", true, false);
        assert_eq!(r1.category, "reference");
        assert_eq!(r1.ref_kind.as_deref(), Some("Catalog"));
        assert_eq!(r1.ref_name.as_deref(), Some("AI_Провайдеры"));

        let r2 = resolve_configurator_type("xs:string", false, false);
        assert_eq!(r2.category, "primitive");

        let r3 = resolve_edt_type("ConstantValueManager.ВалютаУчета", false);
        assert_eq!(r3.ref_kind.as_deref(), Some("Constant"));
        assert_eq!(r3.ref_name.as_deref(), Some("ВалютаУчета"));
    }
}
