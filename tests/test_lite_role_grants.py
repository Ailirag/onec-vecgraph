"""Tests for parse_rights RLS support and lite MCP tool find_role_grants."""

from __future__ import annotations

from pathlib import Path
import pytest

from onec_vecgraph.lite import admin as lite_admin
from onec_vecgraph.lite import server as lite_server
from onec_vecgraph.parsing.objects import parse_rights, parse_rights_meta


_CFG_XML = """<?xml version="1.0" encoding="UTF-8"?>
<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses">
  <Configuration uuid="00000000-0000-0000-0000-000000000001">
    <Properties><Name>DemoCfg</Name></Properties>
  </Configuration>
</MetaDataObject>
"""


def _write_cfg_role(root: Path, role_name: str, rights_xml: str) -> None:
    role_xml = f"""<?xml version="1.0" encoding="UTF-8"?>
<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses">
  <Role uuid="00000000-0000-0000-0000-000000000010">
    <Properties><Name>{role_name}</Name></Properties>
  </Role>
</MetaDataObject>
"""
    (root / "Roles").mkdir(parents=True, exist_ok=True)
    (root / "Roles" / f"{role_name}.xml").write_text(role_xml, encoding="utf-8")
    ext_dir = root / "Roles" / role_name / "Ext"
    ext_dir.mkdir(parents=True, exist_ok=True)
    (ext_dir / "Rights.xml").write_text(rights_xml, encoding="utf-8")


def _write_edt_role(proj_src: Path, role_name: str, rights_xml: str) -> None:
    role_dir = proj_src / "Roles" / role_name
    role_dir.mkdir(parents=True, exist_ok=True)
    (role_dir / f"{role_name}.mdo").write_text(
        f'<?xml version="1.0" encoding="UTF-8"?>'
        f'<mdclass:Role xmlns:mdclass="http://g5.1c.ru/v8/dt/metadata/mdclass" uuid="00000000-0000-0000-0000-000000000020">'
        f'<name>{role_name}</name></mdclass:Role>',
        encoding="utf-8",
    )
    (role_dir / "Rights.rights").write_text(rights_xml, encoding="utf-8")


_MANAGER_RIGHTS = """<?xml version="1.0" encoding="UTF-8"?>
<Rights xmlns="http://v8.1c.ru/8.2/roles">
  <setForNewObjects>false</setForNewObjects>
  <setForAttributesByDefault>true</setForAttributesByDefault>
  <independentRightsOfChildObjects>false</independentRightsOfChildObjects>
  <object>
    <name>Document.ЗаказКлиента</name>
    <right>
      <name>Read</name>
      <value>true</value>
      <restrictionByCondition>
        <condition>ГДЕ Организация = &amp;ТекущаяОрганизация</condition>
      </restrictionByCondition>
    </right>
    <right>
      <name>Posting</name>
      <value>true</value>
    </right>
    <right>
      <name>Delete</name>
      <value>false</value>
    </right>
  </object>
  <object>
    <name>Catalog.Контрагенты</name>
    <right>
      <name>Read</name>
      <value>true</value>
      <restrictionByCondition>
        <condition>ГДЕ ГруппаДоступа В (&amp;ДоступныеГруппы)</condition>
        <field>ИНН</field>
      </restrictionByCondition>
    </right>
  </object>
  <restrictionTemplate>
    <name>ПоОрганизации</name>
    <condition>ГДЕ Организация = &amp;ТекущаяОрганизация</condition>
  </restrictionTemplate>
</Rights>
"""

_VIEWER_RIGHTS = """<?xml version="1.0" encoding="UTF-8"?>
<Rights xmlns="http://v8.1c.ru/8.2/roles">
  <setForNewObjects>false</setForNewObjects>
  <object>
    <name>Document.ЗаказКлиента</name>
    <right><name>Read</name><value>true</value></right>
    <right><name>View</name><value>true</value></right>
  </object>
</Rights>
"""

_FULL_RIGHTS = """<?xml version="1.0" encoding="UTF-8"?>
<Rights xmlns="http://v8.1c.ru/8.2/roles">
  <setForNewObjects>true</setForNewObjects>
</Rights>
"""


def test_parse_rights_and_meta_extracts_rls_and_templates(tmp_path: Path) -> None:
    p = tmp_path / "Rights.xml"
    p.write_text(_MANAGER_RIGHTS, encoding="utf-8")

    rows = parse_rights(p)
    assert len(rows) == 2
    doc_row = next(r for r in rows if r.object_fqn == "Document.ЗаказКлиента")
    assert doc_row.rights == {"Read": True, "Posting": True, "Delete": False}
    assert doc_row.restrictions == {
        "Read": [{"condition": "ГДЕ Организация = &ТекущаяОрганизация"}]
    }
    cat_row = next(r for r in rows if r.object_fqn == "Catalog.Контрагенты")
    assert cat_row.restrictions == {
        "Read": [{"condition": "ГДЕ ГруппаДоступа В (&ДоступныеГруппы)", "fields": "ИНН"}]
    }

    meta = parse_rights_meta(p)
    assert meta["set_for_new_objects"] is False
    assert meta["set_for_attributes_by_default"] is True
    assert meta["restriction_templates"] == [
        {"name": "ПоОрганизации", "condition": "ГДЕ Организация = &ТекущаяОрганизация"}
    ]


def test_find_role_grants_configurator_rls_ru_aliases_and_set_for_new(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    cfg_root = tmp_path / "cfg"
    cfg_root.mkdir()
    (cfg_root / "Configuration.xml").write_text(_CFG_XML, encoding="utf-8")
    _write_cfg_role(cfg_root, "МенеджерПродаж", _MANAGER_RIGHTS)
    _write_cfg_role(cfg_root, "ПросмотрЗаказов", _VIEWER_RIGHTS)
    _write_cfg_role(cfg_root, "ПолныеПрава", _FULL_RIGHTS)

    state = tmp_path / "state.json"
    monkeypatch.setenv("ONEC_LITE_STATE", str(state))
    monkeypatch.setattr(lite_server, "_WORKSPACES", {})
    monkeypatch.setattr(lite_server, "_RIGHTS_META_CACHE", {})
    lite_admin.upsert_workspace(state, "demo", str(cfg_root), [])

    # 1. All roles granting rights on Document.ЗаказКлиента (RU kind alias works too)
    res = lite_server.find_role_grants(kind="Документ", name="ЗаказКлиента", workspace="demo")
    assert res["roles_scanned"] == 3
    assert res["grant_count"] == 2
    assert res["rls_count"] == 1
    assert [g["role"] for g in res["grants"]] == ["МенеджерПродаж", "ПросмотрЗаказов"]
    mgr = res["grants"][0]
    assert mgr["rights"] == ["Posting", "Read"]
    assert mgr["has_rls"] is True
    assert "Организация" in mgr["rls"]["Read"][0]["condition"]
    assert [r["role"] for r in res["set_for_new_objects_roles"]] == ["ПолныеПрава"]

    # 2. Filter by Russian right name ("Проведение" -> Posting)
    post = lite_server.find_role_grants(
        kind="Document", name="ЗаказКлиента", right="Проведение", workspace="demo"
    )
    assert [g["role"] for g in post["grants"]] == ["МенеджерПродаж"]
    assert post["rls_count"] == 0  # RLS is only on Read, not Posting

    # 3. rls_only across whole configuration
    rls_all = lite_server.find_role_grants(rls_only=True, workspace="demo")
    assert rls_all["grant_count"] == 2
    assert rls_all["rls_count"] == 2
    assert rls_all["set_for_new_objects_roles"] == []

    # 4. get_object(kind="Role") exposes rls_objects and rls in rights_sample
    role_card = lite_server.get_object(kind="Role", name="МенеджерПродаж", workspace="demo")
    assert role_card["rights_objects"] == 2
    assert role_card["rls_objects"] == 2
    assert any("rls" in item for item in role_card["rights_sample"])

    # 5. Pagination
    page1 = lite_server.find_role_grants(
        kind="Document", name="ЗаказКлиента", max_results=1, offset=0, workspace="demo"
    )
    assert page1["returned"] == 1 and page1["truncated"] is True and page1["next_offset"] == 1


def test_find_role_grants_edt_format(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    proj = tmp_path / "edt_proj"
    src = proj / "src"
    (src / "Configuration").mkdir(parents=True)
    (src / "Configuration" / "Configuration.mdo").write_text(
        '<?xml version="1.0" encoding="UTF-8"?>'
        '<mdclass:Configuration xmlns:mdclass="http://g5.1c.ru/v8/dt/metadata/mdclass" uuid="00000000-0000-0000-0000-000000000001">'
        '<name>EdtDemo</name></mdclass:Configuration>',
        encoding="utf-8",
    )
    _write_edt_role(src, "ЭДТМенеджер", _MANAGER_RIGHTS)

    state = tmp_path / "state.json"
    monkeypatch.setenv("ONEC_LITE_STATE", str(state))
    monkeypatch.setattr(lite_server, "_WORKSPACES", {})
    monkeypatch.setattr(lite_server, "_RIGHTS_META_CACHE", {})
    lite_admin.upsert_workspace(state, "edt", str(proj), [])

    res = lite_server.find_role_grants(kind="Catalog", name="Контрагенты", workspace="edt")
    assert res["grant_count"] == 1
    assert res["grants"][0]["role"] == "ЭДТМенеджер"
    assert res["grants"][0]["has_rls"] is True
    assert res["grants"][0]["rls"]["Read"][0]["fields"] == "ИНН"


def test_find_role_grants_rg_prefilter_matches_full_scan(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """ripgrep prefilter must return identical grants, RLS and setForNewObjects as full XML scan."""
    from onec_vecgraph.lite import search as lite_search

    base = tmp_path / "base"
    base.mkdir()
    (base / "Configuration.xml").write_text(_CFG_XML, encoding="utf-8")
    _write_cfg_role(base, "МенеджерПродаж", _MANAGER_RIGHTS)
    _write_cfg_role(base, "ПолныеПрава", _FULL_RIGHTS)

    state = tmp_path / "state.json"
    monkeypatch.setenv("ONEC_LITE_STATE", str(state))
    monkeypatch.setattr(lite_server, "_WORKSPACES", {})
    monkeypatch.setattr(lite_server, "_RIGHTS_META_CACHE", {})
    lite_admin.upsert_workspace(state, "demo", str(base), [])

    with_rg = lite_server.find_role_grants(kind="Document", name="ЗаказКлиента", workspace="demo")
    monkeypatch.setattr(lite_search, "rg_path", lambda: None)
    monkeypatch.setattr(lite_server, "_WORKSPACES", {})
    monkeypatch.setattr(lite_server, "_RIGHTS_META_CACHE", {})
    without_rg = lite_server.find_role_grants(kind="Document", name="ЗаказКлиента", workspace="demo")
    assert with_rg == without_rg
