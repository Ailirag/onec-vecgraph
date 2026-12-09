"""Differential parity tests: Rust native core (`ONEC_RUST=1`) vs pure Python (`ONEC_RUST=0`)."""

from __future__ import annotations

import json
import sqlite3
import subprocess
from dataclasses import asdict
from pathlib import Path

import pytest

from onec_vecgraph import _native, chunking
from onec_vecgraph.bsl import parser as bsl_parser
from onec_vecgraph.lite import Workspace, fts
from onec_vecgraph.parsing import parse_config
from onec_vecgraph.parsing.forms import extract_form_text, parse_form_handlers
from onec_vecgraph.parsing.objects import parse_rights, parse_rights_meta

pytestmark = pytest.mark.skipif(
    not _native.is_available(), reason="onec_vecgraph_rust native extension not installed"
)

_TRICKY_BSL = """#Область СлужебныеПроцедурыИФункции
// Шапка комментариев для FTS
&НаСервере
&Вместо("ПередЗаписью")
Функция Многострочная(Знач А,
    Знач Б = "текст // не коммент") Экспорт
    Т = "Колонки:
        //|Закомментировано");
        |Актуально");
    ОбщийМодуль.Вызов(А);
    ОбщийМодуль.Вызов(Б);
    А.Б.Цепочка();
    Если Истина Тогда Внутренний(); КонецЕсли;КонецФункции
#КонецОбласти

Функция ВОднуСтроку() Возврат 1; КонецФункции

Процедура Незакрытая()
    ПоследнийВызов();
"""

_MDCLASS = 'xmlns:mdclass="http://g5.1c.ru/v8/dt/metadata/mdclass"'


def _write(p: Path, text: str) -> None:
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(text, encoding="utf-8")


def _make_sample_edt(root: Path) -> Path:
    src = root / "conf" / "src"
    _write(
        src / "Configuration" / "Configuration.mdo",
        f'<?xml version="1.0" encoding="UTF-8"?>\n<mdclass:Configuration {_MDCLASS} uuid="1"><name>ДемоБаза</name></mdclass:Configuration>',
    )
    _write(
        src / "Catalogs" / "Номенклатура" / "Номенклатура.mdo",
        f"""<?xml version="1.0" encoding="UTF-8"?>
<mdclass:Catalog {_MDCLASS} uuid="2">
  <name>Номенклатура</name>
  <synonym><key>ru</key><value>Номенклатура товаров</value></synonym>
  <attributes uuid="3"><name>Артикул</name><synonym><key>ru</key><value>Артикул товара</value></synonym><type><types>String</types></type><fillChecking>ShowError</fillChecking></attributes>
  <tabularSections uuid="4"><name>Штрихкоды</name><synonym><key>ru</key><value>Штрихкоды</value></synonym>
    <attributes uuid="5"><name>Код</name><type><types>String</types></type></attributes>
  </tabularSections>
  <forms uuid="6"><name>ФормаЭлемента</name></forms>
</mdclass:Catalog>""",
    )
    _write(
        src / "Catalogs" / "Номенклатура" / "Forms" / "ФормаЭлемента" / "Form.form",
        """<?xml version="1.0" encoding="UTF-8"?>
<form:Form xmlns:form="http://g5.1c.ru/v8/dt/form">
  <title><key>ru</key><value>Карточка товара</value></title>
  <handlers><event>OnCreateAtServer</event><name>ПриСозданииНаСервере</name></handlers>
</form:Form>""",
    )
    _write(src / "CommonModules" / "РасчетЦен" / "РасчетЦен.mdo",
           f'<?xml version="1.0" encoding="UTF-8"?><mdclass:CommonModule {_MDCLASS} uuid="7"><name>РасчетЦен</name><server>true</server></mdclass:CommonModule>')
    _write(src / "CommonModules" / "РасчетЦен" / "Module.bsl", _TRICKY_BSL)
    _write(
        src / "Roles" / "Менеджер" / "Менеджер.mdo",
        f'<?xml version="1.0" encoding="UTF-8"?><mdclass:Role {_MDCLASS} uuid="8"><name>Менеджер</name></mdclass:Role>',
    )
    _write(
        src / "Roles" / "Менеджер" / "Rights.rights",
        """<?xml version="1.0" encoding="UTF-8"?>
<Rights xmlns="http://v8.1c.ru/8.2/roles">
  <setForNewObjects>false</setForNewObjects>
  <object>
    <name>Catalog.Номенклатура</name>
    <right>
      <name>Read</name><value>true</value>
      <restrictionByCondition><condition>ГДЕ Организация = &amp;Текущая</condition><field>Артикул</field></restrictionByCondition>
    </right>
  </object>
</Rights>""",
    )
    return root


def _dump_db_contents(db_path: Path) -> dict:
    con = sqlite3.connect(str(db_path))
    try:
        routines = sorted(
            con.execute(
                "SELECT exact_name, title, tokens, documentation, body, source_tag,"
                " display, source, object, path, line FROM units_routine"
            ).fetchall()
        )
        objects = sorted(
            con.execute(
                "SELECT exact_name, title, tokens, documentation, body, source_tag,"
                " display, source, object, path, line FROM units_object"
            ).fetchall()
        )
        trigrams = sorted(
            con.execute("SELECT name, object FROM symbol_trigrams").fetchall()
        )
        symbols = sorted(
            con.execute(
                "SELECT path, source, object, module, name, name_low, object_low,"
                " start_line, end_line, export, directive, override_mode, override_target, override_target_low"
                " FROM symbols"
            ).fetchall()
        )
        calls = sorted(
            con.execute(
                "SELECT s.path, s.name, c.method_low, c.qualifier, c.qualifier_low, c.line"
                " FROM calls c JOIN symbols s ON s.id = c.caller_id"
            ).fetchall()
        )
        files = sorted(con.execute("SELECT path, mtime, kind FROM files").fetchall())
        ver = con.execute("PRAGMA user_version").fetchone()[0]
        return {
            "ver": ver,
            "routines": routines,
            "objects": objects,
            "trigrams": trigrams,
            "symbols": symbols,
            "calls": calls,
            "files": files,
        }
    finally:
        con.close()


def test_killswitch_env_disables_native(monkeypatch: pytest.MonkeyPatch) -> None:
    assert _native.is_available() is True
    monkeypatch.setenv("ONEC_RUST", "0")
    assert _native.is_available() is False


def test_bsl_and_tokens_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("ONEC_RUST", "1")
    rs_clean = bsl_parser.strip_comments_strings(_TRICKY_BSL)
    rs_rts = [asdict(r) for r in bsl_parser.parse_module(_TRICKY_BSL)]
    rs_tok = chunking.search_tokens(
        "РассчитатьСебестоимостьПартии",
        "Catalog.Номенклатура",
        "ДИТ_ЦенаБезДоставки",
        "НДСРасчет HTTPЗапрос ТНВЭДКод",
        "___",
        None,
    )

    monkeypatch.setenv("ONEC_RUST", "0")
    py_clean = bsl_parser.strip_comments_strings(_TRICKY_BSL)
    py_rts = [asdict(r) for r in bsl_parser.parse_module(_TRICKY_BSL)]
    py_tok = chunking.search_tokens(
        "РассчитатьСебестоимостьПартии",
        "Catalog.Номенклатура",
        "ДИТ_ЦенаБезДоставки",
        "НДСРасчет HTTPЗапрос ТНВЭДКод",
        "___",
        None,
    )

    assert rs_clean == py_clean
    assert rs_rts == py_rts
    assert rs_tok == py_tok


def test_metadata_and_forms_and_rights_parity(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    root = _make_sample_edt(tmp_path / "repo")
    form_p = root / "conf" / "src" / "Catalogs" / "Номенклатура" / "Forms" / "ФормаЭлемента" / "Form.form"
    rights_p = root / "conf" / "src" / "Roles" / "Менеджер" / "Rights.rights"

    monkeypatch.setenv("ONEC_RUST", "1")
    rs_cfg = parse_config(root, tenant_id="t")
    rs_handlers = parse_form_handlers(str(form_p))
    rs_ftext = extract_form_text(str(form_p))
    rs_rights = [asdict(r) for r in parse_rights(rights_p)]
    rs_rmeta = parse_rights_meta(rights_p)

    monkeypatch.setenv("ONEC_RUST", "0")
    py_cfg = parse_config(root, tenant_id="t")
    py_handlers = parse_form_handlers(str(form_p))
    py_ftext = extract_form_text(str(form_p))
    py_rights = [asdict(r) for r in parse_rights(rights_p)]
    py_rmeta = parse_rights_meta(rights_p)

    assert [asdict(o) for o in rs_cfg.objects] == [asdict(o) for o in py_cfg.objects]
    assert rs_handlers == py_handlers
    assert rs_ftext == py_ftext
    assert rs_rights == py_rights
    assert rs_rmeta == py_rmeta


def test_fts_db_exact_parity_and_mtime_freshness(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    root = _make_sample_edt(tmp_path / "repo")
    ws = Workspace(root)

    # Build with Rust
    monkeypatch.setenv("ONEC_RUST", "1")
    monkeypatch.setenv("ONEC_LITE_FTS_DIR", str(tmp_path / "fts_rs"))
    idx_rs = fts.FtsIndex(ws)
    st_rs = idx_rs.build()
    assert st_rs["files_added"] == 4
    rs_db = _dump_db_contents(idx_rs.path)

    # Verify zero false staleness: Python stat().st_mtime MUST equal SQLite files.mtime written by Rust
    for path_str, mtime_val, _kind in rs_db["files"]:
        assert Path(path_str).stat().st_mtime == mtime_val

    # Verify second build is a complete no-op (0 added, 0 updated, 0 removed)
    st_rs2 = idx_rs.build()
    assert (st_rs2["files_added"], st_rs2["files_updated"], st_rs2["files_removed"]) == (0, 0, 0)

    # Build with pure Python
    monkeypatch.setenv("ONEC_RUST", "0")
    monkeypatch.setenv("ONEC_LITE_FTS_DIR", str(tmp_path / "fts_py"))
    idx_py = fts.FtsIndex(ws)
    st_py = idx_py.build()
    assert st_py["files_added"] == 4
    py_db = _dump_db_contents(idx_py.path)

    assert rs_db == py_db


def test_standalone_cli_builds_compatible_db(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    cli = Path(__file__).parents[1] / "rust" / "target" / "release" / "onec-indexer.exe"
    if not cli.is_file():
        pytest.skip("onec-indexer.exe not built")

    root = _make_sample_edt(tmp_path / "repo")
    fts_dir = tmp_path / "fts_cli"
    monkeypatch.setenv("ONEC_LITE_FTS_DIR", str(fts_dir))
    ws = Workspace(root)
    db_path = fts.db_path_for(ws)

    proc = subprocess.run(
        [str(cli), "index", str(root), "--db", str(db_path), "--json"],
        capture_output=True,
        text=True,
        check=True,
    )
    payload = json.loads(proc.stdout)
    assert payload["files_added"] == 4
    assert payload["total_symbols"] == 3

    idx = fts.FtsIndex(ws)
    st = idx.status()
    assert st["built"] is True
    assert st["symbols"] == 3
    res = idx.search("Шапка комментариев")
    assert res["ready"] is True and res["results"][0]["title"] == "Многострочная"
    assert not res["results"][0].get("stale")
