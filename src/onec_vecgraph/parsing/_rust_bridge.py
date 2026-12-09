"""Bridge helpers converting Rust `onec_vecgraph_rust` structures into Python domain dataclasses."""

from __future__ import annotations

from typing import Any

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
)
from .types import TypeRef


def field_from_tuple(ft: tuple[Any, ...]) -> Field:
    return Field(
        name=ft[0],
        role=ft[1],
        fqn=ft[2],
        synonym=ft[3],
        comment=ft[4],
        uuid=ft[5],
        types=[TypeRef(raw=t[0], category=t[1], ref_kind=t[2], ref_name=t[3]) for t in ft[6]],
        type_text=ft[7],
        fill_checking=ft[8],
    )


def role_right_from_tuple(rr: tuple[Any, ...]) -> RoleRight:
    return RoleRight(object_fqn=rr[0], rights=dict(rr[1]), restrictions=dict(rr[2]))


def predefined_from_tuple(p: tuple[Any, ...]) -> Predefined:
    return Predefined(
        name=p[0], fqn=p[1], code=p[2], description=p[3], is_folder=p[4], uuid=p[5]
    )


def meta_object_from_dict(d: dict[str, Any]) -> MetaObject:
    return MetaObject(
        kind=d["kind"],
        name=d["name"],
        fqn=d["fqn"],
        config_id=d["config_id"],
        synonym=d["synonym"],
        comment=d["comment"],
        uuid=d["uuid"],
        belonging=d["belonging"],
        config_version=d["config_version"],
        flags=dict(d["flags"]),
        details=dict(d["details"]),
        fields=[field_from_tuple(f) for f in d["fields"]],
        tabular=[
            TabularSection(
                name=ts[0],
                fqn=ts[1],
                synonym=ts[2],
                comment=ts[3],
                uuid=ts[4],
                fill_checking=ts[5],
                fields=[field_from_tuple(f) for f in ts[6]],
            )
            for ts in d["tabular"]
        ],
        enum_values=[EnumValue(*ev) for ev in d["enum_values"]],
        predefined=[predefined_from_tuple(p) for p in d["predefined"]],
        forms=[FormRef(*f) for f in d["forms"]],
        modules=[ModuleRef(*m) for m in d["modules"]],
        templates=[TemplateRef(*t) for t in d["templates"]],
        commands=[CommandRef(*c) for c in d["commands"]],
        owners=list(d["owners"]),
        register_records=list(d["register_records"]),
        content=list(d["content"]),
        child_subsystems=list(d["child_subsystems"]),
        source_types=[TypeRef(*t) for t in d["source_types"]],
        event=d["event"],
        handler_module_fqn=d["handler_module_fqn"],
        handler_method=d["handler_method"],
        handler_raw=d["handler_raw"],
        rights=[role_right_from_tuple(rr) for rr in d["rights"]],
    )
