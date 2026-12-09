"""Parse a single MetaDataObject XML file into a MetaObject, plus Rights/Predefined."""

from __future__ import annotations

from pathlib import Path

from lxml import etree

from .._native import native as _native
from ._rust_bridge import predefined_from_tuple, role_right_from_tuple
from .model import (
    CommandRef,
    EnumValue,
    Field,
    FormRef,
    MetaObject,
    ModuleRef,
    Predefined,
    RoleRight,
    TabularSection,
    TemplateRef,
    template_type_for,
)
from .ns import MD, PREDEF, ROLES, XR, ln, q, synonym, text
from .types import parse_type

# Object-module files that may sit next to an object as <ObjectDir>/Ext/*.bsl
_FORM_MODULE = ("Ext", "Form", "Module.bsl")

_COMMON_MODULE_FLAGS = (
    "Global",
    "Server",
    "ServerCall",
    "ClientManagedApplication",
    "ClientOrdinaryApplication",
    "ExternalConnection",
    "Privileged",
)


_RAW_MAX = 2000  # cap per structured property value (raw-XML fallback)


def _props(obj_el: etree._Element) -> etree._Element | None:
    return obj_el.find(q(MD, "Properties"))


def _flatten_properties(props_el: etree._Element | None) -> dict[str, str]:
    """Flatten an object's <Properties> into name->value for the detail layer.

    Leaf (scalar) properties keep their text value (Hierarchical, CodeLength, Posting,
    Periodicity, NumberLength, FullTextSearch, DataLockControlMode, ...). Structured
    properties (with child elements: StandardAttributes, InputByString, Characteristics, ...)
    keep a raw inner-XML snippet as a faithful fallback. Nothing semantic is dropped; the
    result is stored on a sidecar :Detail node and is NOT vectorized.
    """
    details: dict[str, str] = {}
    if props_el is None:
        return details
    for child in props_el:
        if not isinstance(child.tag, str):  # comments / processing instructions
            continue
        key = ln(child.tag)
        if len(child) == 0:
            value = (child.text or "").strip()
            if value:
                details[key] = value
        else:
            inner = "".join(etree.tostring(sub, encoding="unicode") for sub in child).strip()
            if inner:
                details[key] = inner if len(inner) <= _RAW_MAX else inner[:_RAW_MAX] + "…(truncated)"
    return details


def _children(obj_el: etree._Element) -> etree._Element | None:
    return obj_el.find(q(MD, "ChildObjects"))


def _parse_field(el: etree._Element, role: str, owner_fqn: str) -> Field:
    props = _props(el)
    name = text(props, q(MD, "Name"))
    type_desc = parse_type(props.find(q(MD, "Type")) if props is not None else None)
    return Field(
        name=name,
        role=role,
        fqn=f"{owner_fqn}.{role}.{name}",
        synonym=synonym(props),
        comment=text(props, q(MD, "Comment")),
        uuid=el.get("uuid"),
        types=type_desc.refs,
        type_text=type_desc.render(),
        fill_checking=text(props, q(MD, "FillChecking")),
    )


def _parse_tabular(el: etree._Element, owner_fqn: str) -> TabularSection:
    props = _props(el)
    name = text(props, q(MD, "Name"))
    fqn = f"{owner_fqn}.TabularSection.{name}"
    ts = TabularSection(
        name=name,
        fqn=fqn,
        synonym=synonym(props),
        comment=text(props, q(MD, "Comment")),
        uuid=el.get("uuid"),
        fill_checking=text(props, q(MD, "FillChecking")),
    )
    children = _children(el)
    if children is not None:
        for attr in children.findall(q(MD, "Attribute")):
            ts.fields.append(_parse_field(attr, "Attribute", fqn))
    return ts


def _scan_modules(object_dir: Path | None, obj_fqn: str) -> list[ModuleRef]:
    if object_dir is None or not object_dir.is_dir():
        return []
    modules: list[ModuleRef] = []
    ext = object_dir / "Ext"
    if ext.is_dir():
        for bsl in sorted(ext.glob("*.bsl")):
            modules.append(
                ModuleRef(
                    module_type=bsl.stem,
                    fqn=f"{obj_fqn}.Module.{bsl.stem}",
                    path=str(bsl),
                    size=bsl.stat().st_size,
                )
            )
    return modules



def _scan_templates(object_dir: Path | None, obj_fqn: str) -> list[TemplateRef]:
    """Выгрузка Конфигуратора: <объект>/Templates/<Имя>.xml (дескриптор, отдаёт синоним) плюс
    <объект>/Templates/<Имя>/Ext/Template.<расш> (содержимое). Читать надо содержимое, поэтому
    в path кладём именно его."""
    if object_dir is None:
        return []
    root = object_dir / "Templates"
    if not root.is_dir():
        return []
    out: list[TemplateRef] = []
    for tpl_dir in sorted(p for p in root.iterdir() if p.is_dir()):
        ext_dir = tpl_dir / "Ext"
        content = next((f for f in sorted(ext_dir.glob("Template.*")) if f.is_file()), None)             if ext_dir.is_dir() else None
        if content is None:
            continue
        syn = ""
        descriptor = root / f"{tpl_dir.name}.xml"
        if descriptor.is_file():
            try:
                syn = synonym(etree.parse(str(descriptor)).getroot())
            except Exception:  # noqa: BLE001 — битый дескриптор не должен прятать сам макет
                syn = ""
        out.append(TemplateRef(
            name=tpl_dir.name, fqn=f"{obj_fqn}.Template.{tpl_dir.name}",
            template_type=template_type_for(content.suffix),
            path=str(content), size=content.stat().st_size, synonym=syn,
        ))
    return out


def _scan_commands(object_dir: Path | None, obj_fqn: str) -> list[CommandRef]:
    """Выгрузка Конфигуратора: <объект>/Commands/<Имя>/Ext/CommandModule.bsl."""
    if object_dir is None:
        return []
    root = object_dir / "Commands"
    if not root.is_dir():
        return []
    out: list[CommandRef] = []
    for cmd_dir in sorted(p for p in root.iterdir() if p.is_dir()):
        module = cmd_dir / "Ext" / "CommandModule.bsl"
        out.append(CommandRef(name=cmd_dir.name, fqn=f"{obj_fqn}.Command.{cmd_dir.name}",
                              module_path=str(module) if module.is_file() else None))
    return out

def _form_module_path(form_dir: Path | None) -> str | None:
    """Managed-form module path for a form directory (<form_dir>/Ext/Form/Module.bsl)."""
    if form_dir is None:
        return None
    candidate = form_dir / Path(*_FORM_MODULE)
    return str(candidate) if candidate.is_file() else None


def _form_xml_path(form_dir: Path | None) -> str | None:
    """Managed-form layout path for a form directory (<form_dir>/Ext/Form.xml)."""
    if form_dir is None:
        return None
    candidate = form_dir / "Ext" / "Form.xml"
    return str(candidate) if candidate.is_file() else None


def _mdref_items(container: etree._Element | None) -> list[str]:
    """Read a list of <xr:Item ...>Kind.Name</xr:Item> references."""
    if container is None:
        return []
    out = []
    for item in container.findall(q(XR, "Item")):
        if item.text:
            out.append(item.text.strip())
    return out


def parse_object(
    obj_el: etree._Element, config_id: str, object_dir: Path | None, fqn: str | None = None
) -> MetaObject:
    kind = ln(obj_el.tag)
    props = _props(obj_el)
    name = text(props, q(MD, "Name"))
    fqn = fqn or f"{kind}.{name}"
    obj = MetaObject(
        kind=kind,
        name=name,
        fqn=fqn,
        config_id=config_id,
        synonym=synonym(props),
        comment=text(props, q(MD, "Comment")),
        uuid=obj_el.get("uuid"),
        belonging=text(props, q(MD, "ObjectBelonging"), "Own") or "Own",
    )
    obj.details = _flatten_properties(props)

    if kind == "CommonModule" and props is not None:
        for flag in _COMMON_MODULE_FLAGS:
            obj.flags[flag] = text(props, q(MD, flag))

    if kind == "Catalog" and props is not None:
        obj.owners = _mdref_items(props.find(q(MD, "Owners")))

    if kind == "Document" and props is not None:
        obj.register_records = _mdref_items(props.find(q(MD, "RegisterRecords")))

    if kind == "Subsystem" and props is not None:
        obj.content = _mdref_items(props.find(q(MD, "Content")))
        children = _children(obj_el)
        if children is not None:
            for sub in children.findall(q(MD, "Subsystem")):
                if sub.text:
                    obj.child_subsystems.append(f"{fqn}.Subsystem.{sub.text.strip()}")

    if kind == "EventSubscription" and props is not None:
        obj.source_types = parse_type(props.find(q(MD, "Source"))).refs
        obj.event = text(props, q(MD, "Event")) or None
        handler = text(props, q(MD, "Handler")) or None
        obj.handler_raw = handler
        if handler:
            parts = handler.split(".")
            if len(parts) >= 3 and parts[0] == "CommonModule":
                obj.handler_module_fqn = f"CommonModule.{parts[1]}"
                obj.handler_method = ".".join(parts[2:])

    children = _children(obj_el)
    if children is not None:
        for el in children:
            tag = ln(el.tag)
            if tag == "Attribute":
                obj.fields.append(_parse_field(el, "Attribute", fqn))
            elif tag == "Dimension":
                obj.fields.append(_parse_field(el, "Dimension", fqn))
            elif tag == "Resource":
                obj.fields.append(_parse_field(el, "Resource", fqn))
            elif tag == "TabularSection":
                obj.tabular.append(_parse_tabular(el, fqn))
            elif tag == "EnumValue":
                ep = _props(el)
                ev_name = text(ep, q(MD, "Name"))
                obj.enum_values.append(
                    EnumValue(
                        name=ev_name,
                        fqn=f"{fqn}.EnumValue.{ev_name}",
                        synonym=synonym(ep),
                        comment=text(ep, q(MD, "Comment")),
                        uuid=el.get("uuid"),
                    )
                )
            elif tag == "Form" and el.text:
                form_name = el.text.strip()
                form_dir = object_dir / "Forms" / form_name if object_dir is not None else None
                obj.forms.append(
                    FormRef(
                        name=form_name,
                        fqn=f"{fqn}.Form.{form_name}",
                        module_path=_form_module_path(form_dir),
                        form_path=_form_xml_path(form_dir),
                    )
                )

    obj.templates = _scan_templates(object_dir, fqn)
    obj.commands = _scan_commands(object_dir, fqn)

    # A CommonForm IS a managed form (it has no owning object and no <Form> child): its
    # layout/module live directly in the object's own dir (CommonForms/<Name>/Ext/...).
    # Synthesize a self-form so the form pipeline (text/handlers/code chunks/callgraph/
    # HANDLES) treats it like any object-owned form.
    if kind == "CommonForm" and object_dir is not None:
        form_path = _form_xml_path(object_dir)
        module_path = _form_module_path(object_dir)
        if form_path or module_path:
            obj.forms.append(
                FormRef(
                    name=name,
                    fqn=f"{fqn}.Form",
                    module_path=module_path,
                    form_path=form_path,
                )
            )

    obj.modules = _scan_modules(object_dir, fqn)
    return obj


def parse_rights(path: Path) -> list[RoleRight]:
    """Parse Roles/<Role>/Ext/Rights.xml (or EDT Rights.rights) -> per-object rights + RLS."""
    if (mod := _native()) is not None:
        return [role_right_from_tuple(t) for t in mod.parse_rights(str(path))]
    tree = etree.parse(str(path))
    root = tree.getroot()
    out: list[RoleRight] = []
    for obj in root.findall(q(ROLES, "object")):
        obj_name = text(obj, q(ROLES, "name"))
        rights: dict[str, bool] = {}
        restrictions: dict[str, list[dict[str, str]]] = {}
        for r in obj.findall(q(ROLES, "right")):
            rname = text(r, q(ROLES, "name"))
            rval = text(r, q(ROLES, "value")).lower() == "true"
            if rname:
                rights[rname] = rval
                rls_entries: list[dict[str, str]] = []
                for rbc in r.findall(q(ROLES, "restrictionByCondition")):
                    cond = text(rbc, q(ROLES, "condition"))
                    fields = [
                        (f.text or "").strip()
                        for f in rbc.findall(q(ROLES, "field"))
                        if (f.text or "").strip()
                    ]
                    if cond or fields:
                        item: dict[str, str] = {}
                        if cond:
                            item["condition"] = cond
                        if fields:
                            item["fields"] = ", ".join(fields)
                        rls_entries.append(item)
                if rls_entries:
                    restrictions[rname] = rls_entries
        if obj_name:
            out.append(RoleRight(object_fqn=obj_name, rights=rights, restrictions=restrictions))
    return out


def parse_rights_meta(path: Path) -> dict:
    """Parse top-level role flags and RLS restriction templates from Rights.xml / Rights.rights."""
    if (mod := _native()) is not None:
        return mod.parse_rights_meta(str(path))
    try:
        root = etree.parse(str(path)).getroot()
    except (OSError, etree.XMLSyntaxError):
        return {
            "set_for_new_objects": False,
            "set_for_attributes_by_default": False,
            "independent_rights_of_child_objects": False,
            "restriction_templates": [],
        }
    templates: list[dict[str, str]] = []
    for tpl in root.findall(q(ROLES, "restrictionTemplate")):
        tname = text(tpl, q(ROLES, "name"))
        tcond = text(tpl, q(ROLES, "condition"))
        if tname or tcond:
            templates.append({"name": tname, "condition": tcond})
    return {
        "set_for_new_objects": text(root, q(ROLES, "setForNewObjects")).lower() == "true",
        "set_for_attributes_by_default": text(root, q(ROLES, "setForAttributesByDefault")).lower() == "true",
        "independent_rights_of_child_objects": text(root, q(ROLES, "independentRightsOfChildObjects")).lower() == "true",
        "restriction_templates": templates,
    }


def parse_predefined(path: Path, owner_fqn: str) -> list[Predefined]:
    """Parse <Object>/Ext/Predefined.xml -> predefined items."""
    if (mod := _native()) is not None:
        return [predefined_from_tuple(t) for t in mod.parse_predefined(str(path), owner_fqn)]
    tree = etree.parse(str(path))
    root = tree.getroot()
    out: list[Predefined] = []
    for item in root.findall(q(PREDEF, "Item")):
        name = text(item, q(PREDEF, "Name"))
        if not name:
            continue
        out.append(
            Predefined(
                name=name,
                fqn=f"{owner_fqn}.Predefined.{name}",
                code=text(item, q(PREDEF, "Code")),
                description=text(item, q(PREDEF, "Description")),
                is_folder=text(item, q(PREDEF, "IsFolder")).lower() == "true",
                uuid=item.get("id"),
            )
        )
    return out
