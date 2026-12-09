"""Regression and behavioral tests for schema v10 search, full method names,
tiered FTS5 planner, symbol trigrams, find_routine, and read_routine fixes."""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

from onec_vecgraph import chunking
from onec_vecgraph.lite import Workspace, code_intel, fts, text_search
from onec_vecgraph.lite import server as lite_server

_MD = 'xmlns:mdclass="http://g5.1c.ru/v8/dt/metadata/mdclass"'


def _w(p: Path, text: str) -> None:
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(text, encoding="utf-8")


@pytest.fixture()
def rich_ws(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Workspace:
    monkeypatch.setenv("ONEC_LITE_FTS_DIR", str(tmp_path / "fts"))
    code_intel.clear_caches()

    # Base configuration: УправлениеТорговлей
    base = tmp_path / "repo" / "base" / "src"
    _w(base / "Configuration" / "Configuration.mdo",
       f'<?xml version="1.0" encoding="UTF-8"?><mdclass:Configuration {_MD} uuid="1"><name>УправлениеТорговлей</name></mdclass:Configuration>')
    _w(base / "Documents" / "ПриобретениеТоваровУслуг" / "ПриобретениеТоваровУслуг.mdo",
       f'<?xml version="1.0" encoding="UTF-8"?><mdclass:Document {_MD} uuid="2">'
       '<name>ПриобретениеТоваровУслуг</name><synonym><key>ru</key><value>Приобретение товаров и услуг</value></synonym>'
       '<attributes uuid="21"><name>ЦенаБезДоставки</name><synonym><key>ru</key><value>Цена без доставки</value></synonym></attributes>'
       '</mdclass:Document>')
    _w(base / "Documents" / "ПриобретениеТоваровУслуг" / "ObjectModule.bsl",
       "Процедура ОбработкаПроведения(Отказ, РежимПроведения)\n"
       "    // Проведение приобретения товаров\n"
       "    ЗаполнитьПоОстаткамЗаказов();\n"
       "КонецПроцедуры\n")
    _w(base / "Documents" / "ПриобретениеТоваровУслуг" / "ManagerModule.bsl",
       "// Возвращает результат запроса по остаткам заказов поставщикам.\n"
       "Функция ПолучитьРезультатЗапросаПоОстаткамЗаказов(МассивЗаказов) Экспорт\n"
       + "".join(f"    // строка тела {i}\n" for i in range(1, 35))
       + "    Возврат Неопределено;\n"
       "КонецФункции\n\n"
       "Функция ТекстЗапросаТоварыПоЗаказуПоставщику() Экспорт\n"
       "    Возврат \"ВЫБРАТЬ * ИЗ РегистрНакопления.ЗаказыПоставщикам\";\n"
       "КонецФункции\n")
    _w(base / "Documents" / "ЗаявлениеОВвозеТоваров" / "ЗаявлениеОВвозеТоваров.mdo",
       f'<?xml version="1.0" encoding="UTF-8"?><mdclass:Document {_MD} uuid="3">'
       '<name>ЗаявлениеОВвозеТоваров</name></mdclass:Document>')
    _w(base / "Documents" / "ЗаявлениеОВвозеТоваров" / "ManagerModule.bsl",
       "Функция ПолучитьДанныеПоСоответствиюКодовТНВЭД(СписокТоваров) Экспорт\n"
       "    // Обработка ТНВЭД и ТОРГ16 и ВесНетто2\n"
       "    Возврат Новый ТаблицаЗначений;\n"
       "КонецФункции\n")
    _w(base / "CommonModules" / "ОбщийРасчетНДС" / "ОбщийРасчетНДС.mdo",
       f'<?xml version="1.0" encoding="UTF-8"?><mdclass:CommonModule {_MD} uuid="4">'
       '<name>ОбщийРасчетНДС</name><server>true</server></mdclass:CommonModule>')
    _w(base / "CommonModules" / "ОбщийРасчетНДС" / "Module.bsl",
       "Процедура ОбработкаПроведения()\n"
       "    // Вспомогательная процедура общего модуля\n"
       "КонецПроцедуры\n\n"
       "Функция НДСРасчетСуммы(Сумма) Экспорт\n"
       "    Возврат Сумма * 0.2;\n"
       "КонецФункции\n")

    # Alphabetically first extension with NO .bsl modules for ПриобретениеТоваровУслуг (битЕГАИС_УТ trap!)
    ext_empty = tmp_path / "repo" / "ext_egais" / "src"
    _w(ext_empty / "Configuration" / "Configuration.mdo",
       f'<?xml version="1.0" encoding="UTF-8"?><mdclass:Configuration {_MD} uuid="10">'
       '<name>битЕГАИС_УТ</name><objectBelonging>Adopted</objectBelonging>'
       '<configurationExtensionPurpose>Customization</configurationExtensionPurpose></mdclass:Configuration>')
    _w(ext_empty / "Documents" / "ПриобретениеТоваровУслуг" / "ПриобретениеТоваровУслуг.mdo",
       f'<?xml version="1.0" encoding="UTF-8"?><mdclass:Document {_MD} uuid="11">'
       '<name>ПриобретениеТоваровУслуг</name><objectBelonging>Adopted</objectBelonging></mdclass:Document>')

    # Second extension with `_`-prefixed methods and Form module
    ext_dit = tmp_path / "repo" / "ext_dit" / "src"
    _w(ext_dit / "Configuration" / "Configuration.mdo",
       f'<?xml version="1.0" encoding="UTF-8"?><mdclass:Configuration {_MD} uuid="20">'
       '<name>ДИТ_РасширениеАдаптацияУТ</name><objectBelonging>Adopted</objectBelonging>'
       '<configurationExtensionPurpose>Customization</configurationExtensionPurpose></mdclass:Configuration>')
    _w(ext_dit / "Documents" / "ПриобретениеТоваровУслуг" / "ПриобретениеТоваровУслуг.mdo",
       f'<?xml version="1.0" encoding="UTF-8"?><mdclass:Document {_MD} uuid="21">'
       '<name>ПриобретениеТоваровУслуг</name><objectBelonging>Adopted</objectBelonging>'
       '<attributes uuid="22"><name>ДИТ_ЦенаБезДоставки</name><synonym><key>ru</key><value>Цена без доставки ДИТ</value></synonym></attributes>'
       '</mdclass:Document>')
    _w(ext_dit / "Documents" / "ПриобретениеТоваровУслуг" / "ManagerModule.bsl",
       "&После(\"ПолучитьРезультатЗапросаПоОстаткамЗаказов\")\n"
       "Процедура ДИТ_ПолучитьРезультатЗапросаПоОстаткамЗаказов(МассивЗаказов)\n"
       "    // Доработка цены без доставки\n"
       "    ДИТ_ЦенаБезДоставки(МассивЗаказов);\n"
       "КонецПроцедуры\n\n"
       "Процедура ДИТ_ЦенаБезДоставки(Данные) Экспорт\n"
       "    // Расчет цены без доставки\n"
       "КонецПроцедуры\n")
    _w(ext_dit / "Documents" / "ПриобретениеТоваровУслуг" / "Forms" / "ФормаДокумента" / "Module.bsl",
       "&После(\"ТоварыКоличествоУпаковокПриИзменении\")\n"
       "Процедура ДИТ_ТоварыКоличествоУпаковокПриИзмененииПосле(Элемент)\n"
       "    // Обработчик формы\n"
       "КонецПроцедуры\n")

    ws = Workspace(
        tmp_path / "repo" / "base",
        ext_roots=(tmp_path / "repo" / "ext_egais", tmp_path / "repo" / "ext_dit"),
    )
    fts.index_for(ws).build()
    return ws


def test_three_level_tokenization_preserves_underscore_and_acronyms() -> None:
    toks = chunking.search_tokens("ДИТ_ЦенаБезДоставки", "НДСРасчет", "HTTPЗапрос", "___")
    assert toks == "ДИТ_ЦенаБезДоставки ДИТ ЦенаБезДоставки Цена Без Доставки НДСРасчет НДС Расчет HTTPЗапрос HTTP Запрос"


def test_parse_qualified_symbol_all_1c_forms() -> None:
    s1 = text_search.parse_qualified_symbol("ДИТ_ЦенаБезДоставки")
    assert s1 is not None and not s1.qualified and s1.routine == "ДИТ_ЦенаБезДоставки"

    s2 = text_search.parse_qualified_symbol("ПриобретениеТоваровУслуг.ОбработкаПроведения")
    assert s2 is not None and s2.obj == "ПриобретениеТоваровУслуг" and s2.routine == "ОбработкаПроведения"

    s3 = text_search.parse_qualified_symbol("Документ.ПриобретениеТоваровУслуг.ОбработкаПроведения")
    assert s3 is not None and s3.kind == "Document" and s3.obj == "ПриобретениеТоваровУслуг" and s3.routine == "ОбработкаПроведения"

    s4 = text_search.parse_qualified_symbol("Документ.ПриобретениеТоваровУслуг.МодульМенеджера.ЗаполнитьПоОстаткамЗаказов")
    assert s4 is not None and s4.kind == "Document" and s4.module == "ManagerModule"

    s5 = text_search.parse_qualified_symbol("ПриобретениеТоваровУслуг.ФормаДокумента.КоличествоПриИзменении")
    assert s5 is not None and s5.obj == "ПриобретениеТоваровУслуг" and s5.module == "Form:ФормаДокумента"

    # Kind.ObjectName (no method) is an object FQN, not a method reference
    assert text_search.parse_qualified_symbol("Document.ПриобретениеТоваровУслуг") is None
    assert text_search.parse_qualified_symbol("где считается себестоимость") is None


def test_tiered_queries_do_not_corrupt_alnum_codes_or_allcaps() -> None:
    tiers = dict(text_search.build_tiered_queries("ТОРГ16 ВесНетто2 ТНВЭД"))
    assert '"торг16"' in tiers["exact_and"]
    assert '"торг"*' not in tiers.get("prefix_and", "")
    assert '"веснет"*' not in tiers.get("prefix_and", "")
    assert '"тнв"*' not in tiers.get("prefix_and", "")


def test_fts_full_method_name_with_underscore_and_without_prefix(rich_ws: Workspace) -> None:
    idx = fts.index_for(rich_ws)

    # Full name with underscore ranks exact declaration #1
    r1 = idx.search("ДИТ_ЦенаБезДоставки", unit="routine", limit=5)
    assert r1["ready"] is True
    assert r1["results"][0]["title"] == "ДИТ_ЦенаБезДоставки"
    assert r1["match_tier"] in ("symbol_exact", "exact_and")

    # Searching base name without `ДИТ_` finds both base and `ДИТ_`-prefixed routine
    r2 = idx.search("ПолучитьРезультатЗапросаПоОстаткамЗаказов", unit="routine", limit=5)
    titles = [x["title"] for x in r2["results"]]
    assert titles[0] == "ПолучитьРезультатЗапросаПоОстаткамЗаказов"
    assert "ДИТ_ПолучитьРезультатЗапросаПоОстаткамЗаказов" in titles


def test_fts_two_identifiers_and_qualified_and_trigram_fallback(rich_ws: Workspace) -> None:
    idx = fts.index_for(rich_ws)

    # Qualified Owner.Method (including RU Kind!)
    rq = idx.search("Документ.ПриобретениеТоваровУслуг.ОбработкаПроведения", unit="routine", limit=5)
    assert rq["results"][0]["title"] == "ОбработкаПроведения"
    assert rq["results"][0]["object"] == "Document.ПриобретениеТоваровУслуг"

    # Two identifiers together (ONE-4153 query pattern)
    r2 = idx.search("ПолучитьРезультатЗапросаПоОстаткамЗаказов ДИТ_ЦенаБезДоставки", unit="routine", limit=5)
    titles = [x["title"] for x in r2["results"]]
    assert "ДИТ_ПолучитьРезультатЗапросаПоОстаткамЗаказов" in titles or "ПолучитьРезультатЗапросаПоОстаткамЗаказов" in titles

    # Substring of a longer routine name caught via trigram fallback!
    r3 = idx.search("ТоварыПоЗаказуПоставщику", unit="routine", limit=5)
    assert any(x["title"] == "ТекстЗапросаТоварыПоЗаказуПоставщику" for x in r3["results"])

    # Nonexistent method does not flood with garbage results
    r4 = idx.search("ПолучитьНесуществующийМетодЦены123", unit="routine", limit=5)
    assert r4["results"] == [] or all("несуществующий" in str(x).lower() for x in r4["results"])

    # Source filter uses zero-weight source_tag inside FTS5
    rs = idx.search("ЦенаБезДоставки", unit="object", source="ДИТ_РасширениеАдаптацияУТ", limit=5)
    assert rs["results"] and all(x["source"] == "ДИТ_РасширениеАдаптацияУТ" for x in rs["results"])


def test_find_routine_kind_only_qualified_trigram_and_did_you_mean(rich_ws: Workspace) -> None:
    # `kind="Document"` without `name` must NOT return CommonModule!
    by_kind = code_intel.find_declarations(rich_ws, "ОбработкаПроведения", kind="Document")
    assert by_kind["declaration_count"] == 1
    assert by_kind["declarations"][0]["object"] == "Document.ПриобретениеТоваровУслуг"

    # Qualified Owner.Method in find_routine
    qual = code_intel.find_declarations(rich_ws, "Документ.ПриобретениеТоваровУслуг.ОбработкаПроведения")
    assert qual["declaration_count"] == 1
    assert qual["declarations"][0]["object"] == "Document.ПриобретениеТоваровУслуг"

    # Trigram substring lookup
    sub = code_intel.find_declarations(rich_ws, "ТоварыПоЗаказу", substring=True)
    assert any(d["name"] == "ТекстЗапросаТоварыПоЗаказуПоставщику" for d in sub["declarations"])

    # Git-tracked repo: typo must NOT fall back to full rg scan, and must return did_you_mean!
    git_root = rich_ws.root.parent.parent / "git_repo"
    (git_root / "base" / "src" / "Documents" / "ЗаявлениеОВвозеТоваров").mkdir(parents=True)
    _w(git_root / "base" / "src" / "Configuration" / "Configuration.mdo",
       f'<?xml version="1.0" encoding="UTF-8"?><mdclass:Configuration {_MD} uuid="1"><name>УТ</name></mdclass:Configuration>')
    _w(git_root / "base" / "src" / "Documents" / "ЗаявлениеОВвозеТоваров" / "ЗаявлениеОВвозеТоваров.mdo",
       f'<?xml version="1.0" encoding="UTF-8"?><mdclass:Document {_MD} uuid="3">'
       '<name>ЗаявлениеОВвозеТоваров</name></mdclass:Document>')
    _w(git_root / "base" / "src" / "Documents" / "ЗаявлениеОВвозеТоваров" / "ManagerModule.bsl",
       "Функция ПолучитьДанныеПоСоответствиюКодовТНВЭД(СписокТоваров) Экспорт\n"
       "    Возврат Новый ТаблицаЗначений;\n"
       "КонецФункции\n")
    subprocess.run(["git", "init", "-q"], cwd=str(git_root), check=True, capture_output=True)
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "add", "-A"],
                   cwd=str(git_root), check=True, capture_output=True)
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "init"],
                   cwd=str(git_root), check=True, capture_output=True)
    gws = Workspace(git_root / "base")
    fts.index_for(gws).build()
    typo = code_intel.find_declarations(
        gws, "ПолучитьДанныеПоСоответствиюКодовТНВЭДиВидаСтавки",
        object_hint="ЗаявлениеОВвозеТоваров",
    )
    assert typo["engine"] == "index"
    assert typo["declaration_count"] == 0
    assert "ПолучитьДанныеПоСоответствиюКодовТНВЭД" in (typo.get("did_you_mean") or [])


def test_read_routine_empty_extension_form_alias_qualified_and_pagination(
    rich_ws: Workspace, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(lite_server, "_ws", lambda _w="": rich_ws)

    # 1) Empty module="" must NOT fail on alphabetically-first `битЕГАИС_УТ` (no .bsl)
    r_empty = lite_server.read_routine(
        kind="Document", name="ПриобретениеТоваровУслуг",
        routine_name="ДИТ_ТоварыКоличествоУпаковокПриИзмененииПосле", module="",
    )
    assert "error" not in r_empty, r_empty
    assert r_empty["source"] == "ДИТ_РасширениеАдаптацияУТ"

    # 2) Bare form name `ФормаДокумента` and `Форма.ФормаДокумента` work without literal `Form:`
    r_bare = lite_server.read_routine(
        kind="Document", name="ПриобретениеТоваровУслуг",
        routine_name="ДИТ_ТоварыКоличествоУпаковокПриИзмененииПосле", module="ФормаДокумента",
    )
    assert "error" not in r_bare, r_bare
    r_dot = lite_server.read_routine(
        kind="Document", name="ПриобретениеТоваровУслуг",
        routine_name="ДИТ_ТоварыКоличествоУпаковокПриИзмененииПосле", module="Форма.ФормаДокумента",
    )
    assert "error" not in r_dot, r_dot

    # 3) Qualified routine_name works directly
    r_qual = lite_server.read_routine(
        routine_name="Документ.ПриобретениеТоваровУслуг.ОбработкаПроведения"
    )
    assert "error" not in r_qual, r_qual
    assert r_qual["object"] == "Document.ПриобретениеТоваровУслуг"

    # 4) Pagination on large routine
    r_page = lite_server.read_routine(
        kind="Document", name="ПриобретениеТоваровУслуг",
        routine_name="ПолучитьРезультатЗапросаПоОстаткамЗаказов",
        offset_lines=5, max_lines=10,
    )
    assert "error" not in r_page, r_page
    assert r_page["total_lines"] >= 35
    assert r_page["offset_lines"] == 5
    assert r_page["returned_lines"] == 10
    assert r_page["truncated"] is True
    assert len(r_page["text"].splitlines()) == 10
