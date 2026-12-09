"""SQLite FTS5 (BM25) index over the working copy: ranked search without ML.

Opt-in layer between substring rg and the big server's vectors: units are BSL routines
(title = routine, tokens = CamelCase sub-words via the shared `chunking.search_tokens`,
documentation = the comment header, body = source) and object cards (name/synonym/attribute
names). BM25 column weights favour identifier/documentation hits over body mentions;
Cyrillic query tokens get a trimmed prefix
alternative («себестоимости» ↔ «Себестоимость» без стеммера).

Consistency by design:
  * the DB lives OUTSIDE the working copy (~/.onec-lite/fts/<digest>.db) — a developer's
    `git status` never sees it;
  * built in the background (kicked on workspace load, HTTP prebuild-all, admin button or
    CLI --build-fts) and refreshed incrementally by file mtime; a single writer at a time
    (the `_building` flag) never blocks searches; while the first build is in flight
    `search()` returns `ready=false` so the caller degrades to rg instead of silent
    emptiness; refresh is kicked at most every _REFRESH_TTL seconds and `built_at` is
    reported, so staleness is bounded and visible;
  * FTS5 availability is feature-detected — without it the tool degrades to a clear
    message (rg search keeps working).
"""

from __future__ import annotations

import hashlib
import json
import logging
import os
import re
import sqlite3
import threading
import time
from pathlib import Path

from .._native import native as _native
from ..chunking import search_tokens
from . import freshness
from . import admin as lite_admin
from . import code_intel, text_search
from .workspace import LiteSource, Workspace, read_text

_SCHEMA_VERSION = 10  # v10: split units_routine/units_object, exact_name + tokenchars '_', source_tag, symbol_trigrams
# v9: documentation is a separately weighted FTS column
# v8: исправлен разбор — конец рутины после `;` и многострочный
# литерал с закомментированным продолжением (парсер терял рутины ЦЕЛИКОМ, а их тело
# приписывалось предыдущей); инкремент по mtime сам бы это не пересобрал — файлы не менялись
# v7: calls хранит КАЖДОЕ вхождение вызова (парсер больше не схлопывает
# повторные вызовы одного метода в рутине — так пропадало 6 мест вызова из 254)
# v6: +calls.qualifier_low и symbols.object_low — SQLite lower()/LIKE НЕ
# приводят кириллицу к нижнему регистру, поэтому сравнение квалификатора в SQL молча не
# совпадало (object_hint отдавал 3 строки там, где их тысячи). Нормализуем в Python.
# v5: в юнит входит «шапка» комментариев над рутиной + region в токенах
# (версия поднята сознательно: состав текста юнита изменился, а инкремент по mtime сам его не
#  пересоберёт — файлы-то не менялись, поэтому нужна полная переиндексация)
_REFRESH_TTL = 30.0  # seconds between implicit mtime rescans on search
_BODY_CAP = 40_000  # предел текста юнита (по замеру критика на 20k молча обрезалось 873 юнита)
_DOC_HEAD_LINES = 40  # сколько строк «шапки» над объявлением берём в юнит (док-комментарий)
_BUILD_LOCK_STALE = 120.0  # сек без «касания» лока -> процесс-владелец умер, лок забираем
_LOCK_HEARTBEAT = 20.0     # сек: как часто живая сборка обновляет mtime своего лока
_BUILD_WAIT = 900.0  # сек: сколько синхронный build() ждёт уже идущую сборку
_FTS_TIER_TIMEOUT = 3.0    # сек: жёсткий дедлайн на один тир FTS-поиска
_FTS_TOTAL_TIMEOUT = 8.0   # сек: общий дедлайн на весь вызов fts_search (ниже клиентских 30с)
_SYM_TIMEOUT = 5.0         # сек: дедлайн на чтение symbols / symbol_trigrams
_COUNT_CAP = 2000          # верхний предел точного подсчёта total_matches для широких тиров
_BM25_WEIGHTS = "24.0, 12.0, 6.0, 4.0, 1.0, 0.0"  # exact_name, title, tokens, documentation, body, source_tag


def _touch_build_lock(handle) -> None:
    """Heartbeat живой сборки: обновляем mtime лока, чтобы её не приняли за осиротевшую.

    Без heartbeat убитый сервер (или упавший процесс) оставлял лок, который блокировал
    пересборку до истечения таймаута — на практике это выглядело как «индекс не обновляется»."""
    if not handle:
        return
    _fd, lock = handle
    try:
        os.utime(lock, None)
    except OSError:
        pass


def _acquire_build_lock(db_path: Path):
    """Межпроцессный лок сборки FTS: атомарный файл `<db>.building`. Возвращает handle или
    None, если индекс уже строит ДРУГОЙ процесс. Нужен потому, что каталог ~/.onec-lite/fts
    общий — два сервера (напр. stdio + http) иначе дерутся за один файл БД (блокировки/зависания).

    «Живость» владельца определяется по свежести mtime лока (его обновляет heartbeat сборки),
    а не по PID: кросс-платформенная проверка живости PID на Windows небезопасна."""
    lock = Path(str(db_path) + ".building")
    lock.parent.mkdir(parents=True, exist_ok=True)
    try:
        fd = os.open(str(lock), os.O_CREAT | os.O_EXCL | os.O_WRONLY)
    except FileExistsError:
        try:
            if time.time() - lock.stat().st_mtime <= _BUILD_LOCK_STALE:
                return None  # свежий лок — строит другой процесс
            lock.unlink()  # осиротевший — забираем
            fd = os.open(str(lock), os.O_CREAT | os.O_EXCL | os.O_WRONLY)
        except (OSError, FileExistsError):
            return None
    try:
        os.write(fd, f"{os.getpid()} {time.strftime('%Y-%m-%d %H:%M:%S')}".encode("utf-8"))
    except OSError:
        pass
    return fd, lock


def _release_build_lock(handle) -> None:
    if not handle:
        return
    fd, lock = handle
    try:
        os.close(fd)
    except OSError:
        pass
    try:
        lock.unlink()
    except OSError:
        pass


def _is_stale(path: str, idx_mtime: float | None) -> bool:
    """Разошёлся ли файл с тем, что записано в индексе (в т.ч. если файл удалён).

    Индекс — не истина: между сборками файлы правят и удаляют. Без этой проверки
    `find_declarations`/`find_overrides` отдавали координаты из старой версии файла (агент
    читал по ним чужой код) и не видели только что добавленных рутин и хуков."""
    try:
        return idx_mtime is None or Path(path).stat().st_mtime != idx_mtime
    except OSError:
        return True  # файла нет — строка индекса заведомо неверна


def fts_available() -> bool:
    try:
        con = sqlite3.connect(":memory:")
        try:
            con.execute("CREATE VIRTUAL TABLE t USING fts5(a)")
            return True
        finally:
            if con is not None:
                con.close()
    except sqlite3.OperationalError:
        return False


def index_dir() -> Path:
    """Каталог индексов. По умолчанию рядом с состоянием, но переопределяется env.

    Индексы — самая тяжёлая часть инструмента: на восьми конфигурациях 1С это ~9.5 ГБ, и
    держать их на системном диске часто нельзя (у нас он заполнился до отказа прямо во время
    пересборки, и она упала с «database or disk is full»). ONEC_LITE_FTS_DIR уводит их на
    любой том, не перемещая config.json."""
    override = os.environ.get("ONEC_LITE_FTS_DIR", "").strip()
    if not override:
        # Сохранённое значение: env живёт только в текущем процессе, а сервер и следующие
        # сессии должны находить индексы там же, иначе они молча пересоберутся с нуля.
        try:
            override = str(lite_admin.load_state(lite_admin.state_file()).get("fts_dir") or "")
        except Exception:  # noqa: BLE001 — состояние не должно ломать доступ к индексу
            override = ""
    return Path(override.strip()) if override.strip() else lite_admin.state_file().parent / "fts"


def db_path_for(ws: Workspace) -> Path:
    digest = hashlib.sha1(str(ws.root).lower().encode("utf-8")).hexdigest()[:16]
    return index_dir() / f"{digest}.db"


def _source_fingerprint(ws: Workspace) -> list[str]:
    """Отпечаток состава источников воркспейса (корни база+расширения, нормализованные).

    Сравнение с записанным при сборке отвечает на вопрос, который пофайловая проверка задать не
    может: не появился ли / не отключён ли ЦЕЛЫЙ источник."""
    return sorted(str(s.root).lower() for s in ws.fts_sources)


def prune_orphan_indexes(live_roots: list[str], *, dry_run: bool = True) -> dict:
    """Удалить БД индексов, не принадлежащие ни одному текущему воркспейсу.

    Имя файла — хэш от пути корня, поэтому смена/удаление воркспейса оставляет его индекс
    навсегда: у нас так накопилось 57 осиротевших БД (1 ГБ) при восьми живых. Ничто их не
    подметало, и обнаружилось это только когда кончилось место."""
    live = {hashlib.sha1(str(r).lower().encode("utf-8")).hexdigest()[:16] for r in live_roots}
    d = index_dir()
    removed: list[str] = []
    freed = 0
    kept = 0
    for f in sorted(d.glob("*.db")) if d.is_dir() else []:
        if f.stem in live:
            kept += 1
            continue
        size = f.stat().st_size
        for suf in ("", "-wal", "-shm"):
            side = Path(str(f) + suf)
            if side.is_file():
                size += side.stat().st_size if suf else 0
                if not dry_run:
                    try:
                        side.unlink()
                    except OSError:
                        continue
        removed.append(f.name)
        freed += size
    return {"dir": str(d), "kept": kept, "orphans": len(removed),
            "freed_bytes": freed, "dry_run": dry_run, "removed": removed[:20]}


# --------------------------------------------------------------------------- #
# Произвольный SELECT по индексу (агрегаты)
# --------------------------------------------------------------------------- #

_SQL_TIMEOUT = 10.0          # с: предохранитель от запроса, который «думает» бесконечно
_SQL_STEP_CHECK = 20_000     # шагов VM между проверками дедлайна
_SQL_FORBIDDEN = (
    "attach", "detach", "pragma", "insert", "update", "delete", "drop", "create",
    "alter", "replace", "vacuum", "reindex", "trigger", "savepoint", "begin", "commit",
)
# Таблицы индекса и смысл колонок — отдаётся при пустом sql, чтобы агент не угадывал схему.
_SQL_SCHEMA_DOC: dict[str, str] = {
    "symbols": "рутины: path, source, object, module, name, name_low, object_low, "
               "start_line, end_line, export(0/1), directive, override_mode, override_target",
    "calls": "рёбра вызовов, КАЖДОЕ вхождение: caller_id -> symbols.id, method_low, "
             "qualifier, qualifier_low, line",
    "files": "проиндексированные файлы: path, mtime, kind ('bsl' | 'meta')",
    "meta": "служебное: built_at, root, sources (отпечаток состава), heads (коммиты репо)",
    "unit_map": "связь path -> (tbl, rowid_ref) юнитов FTS (units_routine/units_object)",
    "units_routine": "FTS5-таблица процедур и функций; поиск — через fts_search, не SQL",
    "units_object": "FTS5-таблица карточек метаданных; поиск — через fts_search, не SQL",
    "symbol_trigrams": "FTS5-триграммы имён символов для быстрого поиска по подстроке",
}
_SQL_EXAMPLES = [
    "SELECT object, COUNT(*) n FROM symbols GROUP BY object ORDER BY n DESC LIMIT 20",
    "SELECT s.object, COUNT(*) n FROM calls c JOIN symbols s ON s.id = c.caller_id "
    "WHERE c.method_low = 'обработказаполнения' GROUP BY s.object ORDER BY n DESC LIMIT 20",
    "SELECT source, COUNT(*) n FROM symbols WHERE override_mode IS NOT NULL GROUP BY source",
    "SELECT qualifier, COUNT(*) n FROM calls WHERE qualifier IS NOT NULL "
    "GROUP BY qualifier ORDER BY n DESC LIMIT 20",
]


def _sql_reject(sql: str) -> str | None:
    """Почему запрос нельзя выполнять (None — можно). Соединение и так read-only, но внятный
    отказ лучше загадочной ошибки SQLite."""
    body = sql.strip().rstrip(";").strip()
    if not body:
        return "Пустой запрос."
    if ";" in body:
        return "Разрешён РОВНО ОДИН оператор: точка с запятой внутри запроса запрещена."
    head = body.lstrip("( \t\n").lower()
    if not (head.startswith("select") or head.startswith("with")):
        return "Разрешены только SELECT и WITH … SELECT (индекс открывается только на чтение)."
    words = set(re.findall(r"[a-z_]+", body.lower()))
    hit = sorted(words & set(_SQL_FORBIDDEN))
    if hit:
        return f"Запрещённые конструкции: {', '.join(hit)}. Индекс доступен только на чтение."
    return None


def sql_query(ws: Workspace, sql: str = "", *, max_rows: int = 200) -> dict:
    """Произвольный SELECT по индексу рутин и вызовов. Пустой sql — вернуть схему.

    Зачем: агрегаты («сколько и по каким объектам») наши обычные инструменты отдают строками, и
    на горячих именах это десятки тысяч токенов — один GROUP BY тут дешевле в разы. Ответ идёт по
    ИНДЕКСУ: живого подмеса незакоммиченных и подтянутых после сборки файлов здесь НЕТ, поэтому
    состояние индекса возвращается рядом с данными."""
    if not fts_available():
        return {"error": "FTS5 недоступен в этой сборке Python (sqlite3 без fts5)."}
    idx = index_for(ws)
    state = idx.status()
    index_note = {
        "built_at": state.get("built_at"),
        "built": state.get("built"),
        "sources_changed": state.get("sources_changed"),
        "live_merge": False,
        "note": "Данные из ИНДЕКСА. Незакоммиченные правки и подтянутое git'ом после сборки "
                "здесь НЕ учтены (в отличие от find_callers/find_routine). Для точного ответа "
                "по свежему коду берите их.",
    }
    if not state.get("built"):
        return {"error": "Индекс не построен — SQL по нему невозможен.", "index": index_note}
    if not sql.strip():
        con = sqlite3.connect(f"file:{idx.path}?mode=ro", uri=True)
        try:
            counts = {}
            for table in ("symbols", "calls", "files", "unit_map"):
                try:
                    counts[table] = con.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]
                except sqlite3.Error:
                    counts[table] = None
        finally:
            if con is not None:
                con.close()
        return {"schema": _SQL_SCHEMA_DOC, "row_counts": counts,
                "examples": _SQL_EXAMPLES, "index": index_note}
    if err := _sql_reject(sql):
        return {"error": err, "schema": _SQL_SCHEMA_DOC, "examples": _SQL_EXAMPLES}

    cap = max(1, min(int(max_rows or 200), 5000))
    con = sqlite3.connect(f"file:{idx.path}?mode=ro", uri=True)
    deadline = time.monotonic() + _SQL_TIMEOUT
    con.set_progress_handler(lambda: 1 if time.monotonic() > deadline else 0, _SQL_STEP_CHECK)
    t0 = time.monotonic()
    try:
        cur = con.execute(sql)
        rows = cur.fetchmany(cap + 1)
        columns = [d[0] for d in (cur.description or ())]
    except sqlite3.Error as exc:
        return {"error": f"SQL: {exc}", "schema": _SQL_SCHEMA_DOC, "examples": _SQL_EXAMPLES,
                "index": index_note}
    finally:
        con.set_progress_handler(None, 0)
        con.close()
    truncated = len(rows) > cap
    out_rows = [[v.hex() if isinstance(v, bytes) else v for v in r] for r in rows[:cap]]
    return {
        "columns": columns,
        "rows": out_rows,
        "row_count": len(out_rows),
        "truncated": truncated,
        # Полного счёта строк выборки НЕ выдумываем: узнать его можно только вторым запросом
        # (обёрнутым в COUNT(*)), и подсказка честнее правдоподобного числа.
        "total_hint": ("Строк больше, чем показано. Полный счёт: "
                       "SELECT COUNT(*) FROM (<ваш запрос>)" if truncated else None),
        "seconds": round(time.monotonic() - t0, 3),
        "index": index_note,
    }


def _connect(path: Path, *, readonly: bool = False) -> sqlite3.Connection:
    if readonly:
        con = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=15)
        con.execute("PRAGMA query_only=ON")
        con.execute("PRAGMA temp_store=MEMORY")
        con.execute("PRAGMA cache_size=-32768")
        return con
    path.parent.mkdir(parents=True, exist_ok=True)
    con = sqlite3.connect(str(path), timeout=30)
    con.execute("PRAGMA journal_mode=WAL")
    con.execute("PRAGMA synchronous=NORMAL")
    con.execute("PRAGMA temp_store=MEMORY")
    con.execute("PRAGMA cache_size=-65536")
    return con


def _set_deadline(con: sqlite3.Connection, timeout_s: float) -> float:
    deadline = time.monotonic() + max(0.05, timeout_s)
    con.set_progress_handler(
        lambda: 1 if time.monotonic() > deadline else 0,
        _SQL_STEP_CHECK,
    )
    return deadline


def _ensure_schema(con: sqlite3.Connection) -> None:
    ver = con.execute("PRAGMA user_version").fetchone()[0]
    if ver == _SCHEMA_VERSION:
        return
    con.executescript(
        """
        DROP TABLE IF EXISTS units;
        DROP TABLE IF EXISTS units_routine;
        DROP TABLE IF EXISTS units_object;
        DROP TABLE IF EXISTS symbol_trigrams;
        DROP TABLE IF EXISTS unit_map;
        DROP TABLE IF EXISTS files;
        DROP TABLE IF EXISTS meta;
        -- symbols/calls появились в v3 без DROP, из-за чего миграция v3->v4 падала на
        -- «table symbols already exists»: пересоздаём весь набор, а не часть.
        DROP TABLE IF EXISTS calls;
        DROP TABLE IF EXISTS symbols;
        CREATE VIRTUAL TABLE units_routine USING fts5(
            exact_name, title, tokens, documentation, body, source_tag,
            display UNINDEXED, source UNINDEXED, object UNINDEXED,
            path UNINDEXED, line UNINDEXED,
            tokenize="unicode61 remove_diacritics 2 tokenchars '_'"
        );
        CREATE VIRTUAL TABLE units_object USING fts5(
            exact_name, title, tokens, documentation, body, source_tag,
            display UNINDEXED, source UNINDEXED, object UNINDEXED,
            path UNINDEXED, line UNINDEXED,
            tokenize="unicode61 remove_diacritics 2 tokenchars '_'"
        );
        CREATE TABLE unit_map(path TEXT NOT NULL, tbl TEXT NOT NULL, rowid_ref INTEGER NOT NULL);
        CREATE INDEX unit_map_path ON unit_map(path);
        CREATE TABLE files(path TEXT PRIMARY KEY, mtime REAL NOT NULL, kind TEXT NOT NULL);
        CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);

        -- Индекс рутин и рёбер вызовов: наполняется тем же обходом, что и FTS (модуль уже
        -- разобран парсером, рёбра достаются бесплатно). Позволяет отвечать на «кто вызывает X»,
        -- «что переопределено» и графы вызовов SQL-выборкой — без текстового скана конфигурации
        -- и без обрезки по числу файлов-кандидатов.
        CREATE TABLE symbols(
            id INTEGER PRIMARY KEY,
            path TEXT NOT NULL, source TEXT NOT NULL, object TEXT NOT NULL, module TEXT NOT NULL,
            name TEXT NOT NULL, name_low TEXT NOT NULL, object_low TEXT NOT NULL,
            start_line INTEGER NOT NULL, end_line INTEGER NOT NULL, export INTEGER NOT NULL,
            directive TEXT,
            override_mode TEXT, override_target TEXT, override_target_low TEXT
        );
        CREATE INDEX symbols_name ON symbols(name_low);
        CREATE INDEX symbols_path ON symbols(path);
        CREATE INDEX symbols_object ON symbols(object_low);
        CREATE INDEX symbols_obj_name ON symbols(object_low, name_low);
        CREATE INDEX symbols_override ON symbols(override_target_low);
        CREATE VIRTUAL TABLE symbol_trigrams USING fts5(
            name, object,
            tokenize='trigram'
        );
        CREATE TABLE calls(
            caller_id INTEGER NOT NULL, method_low TEXT NOT NULL,
            qualifier TEXT, qualifier_low TEXT, line INTEGER NOT NULL
        );
        CREATE INDEX calls_qualifier ON calls(qualifier_low);
        CREATE INDEX calls_method ON calls(method_low);
        CREATE INDEX calls_caller ON calls(caller_id);
        """
    )
    con.execute(f"PRAGMA user_version={_SCHEMA_VERSION}")
    con.commit()


# --------------------------------------------------------------------------- #
# Unit extraction
# --------------------------------------------------------------------------- #

def _bsl_units(ws: Workspace, src: LiteSource, path: Path) -> list[tuple]:
    src_name, rel = ws.source_of_path(path)
    descr = code_intel.describe_bsl_path(src, rel)
    text = read_text(path)
    lines = text.splitlines()
    rows: list[tuple] = []
    routines = code_intel.routines_of(path)
    src_tag = text_search.source_tag(src_name)
    prev_end = 0  # 1-based номер последней строки предыдущей рутины
    for rt in routines:
        # В юнит входит и «шапка» над объявлением — блок документирующих комментариев между
        # концом предыдущей рутины и этой. Именно там лежит человеческое описание метода
        # («// Возвращает себестоимость партии…»), а fts_search продаётся как лучший старт для
        # запросов «где считается X». Раньше индексировалось только тело, и 13.8% строк модуля
        # (в первую очередь эти комментарии) не искались вообще.
        head_from = max(prev_end, rt.start_line - 1 - _DOC_HEAD_LINES)
        documentation = "\n".join(lines[head_from: rt.start_line - 1])[:_BODY_CAP]
        body = "\n".join(lines[rt.start_line - 1: rt.end_line])[:_BODY_CAP]
        tokens = search_tokens(rt.name, descr.get("object"), descr.get("module"), rt.region)
        rows.append((
            rt.name, search_tokens(rt.name), tokens, documentation, body, src_tag,
            rt.name, src_name, descr.get("object", ""), rel, rt.start_line,
        ))
        prev_end = rt.end_line
    return rows


def _write_symbols(con: sqlite3.Connection, ws: Workspace, src: LiteSource, path: Path) -> None:
    """Рутины файла и их вызовы -> symbols/symbol_trigrams/calls (модуль уже разобран кэшем)."""
    key = str(path)
    con.execute("DELETE FROM calls WHERE caller_id IN (SELECT id FROM symbols WHERE path=?)",
                (key,))
    con.execute("DELETE FROM symbol_trigrams WHERE rowid IN (SELECT id FROM symbols WHERE path=?)",
                (key,))
    con.execute("DELETE FROM symbols WHERE path=?", (key,))
    src_name, rel = ws.source_of_path(path)
    descr = code_intel.describe_bsl_path(src, rel)
    obj_fqn = descr.get("object", "")
    obj_low = (obj_fqn or "").lower()
    for rt in code_intel.routines_of(path):
        cur = con.execute(
            "INSERT INTO symbols(path, source, object, module, name, name_low, object_low,"
            " start_line, end_line, export, directive, override_mode, override_target,"
            " override_target_low) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            (key, src_name, obj_fqn, descr.get("module", ""), rt.name,
             rt.name.lower(), obj_low,
             rt.start_line, rt.end_line, int(rt.export), rt.directive,
             rt.override_mode, rt.override_target,
             (rt.override_target or "").lower() or None),
        )
        rid = cur.lastrowid
        con.execute(
            "INSERT INTO symbol_trigrams(rowid, name, object) VALUES(?,?,?)",
            (rid, rt.name, obj_fqn),
        )
        if rt.calls:
            con.executemany(
                "INSERT INTO calls(caller_id, method_low, qualifier, qualifier_low, line)"
                " VALUES(?,?,?,?,?)",
                [(rid, c.method.lower(), c.qualifier,
                  (c.qualifier or "").lower() or None, c.line or 0) for c in rt.calls],
            )


def _object_units(ws: Workspace, src: LiteSource, ref) -> list[tuple]:
    fqn, meta, _obj_dir = ref
    try:
        obj = ws.parse_object(src, ref)
    except ValueError:
        return []
    parts: list[str] = [obj.synonym or ""]
    token_srcs: list[str | None] = [obj.kind, obj.name, obj.synonym]
    for f in obj.fields:
        parts.append(f"{f.name} {f.synonym}".strip())
        token_srcs += [f.name, f.synonym]
    for ts in obj.tabular:
        parts.append(f"{ts.name} {ts.synonym}".strip())
        token_srcs += [ts.name, ts.synonym]
        for f in ts.fields:
            parts.append(f.name)
            token_srcs.append(f.name)
    for v in obj.enum_values:
        parts.append(f"{v.name} {v.synonym}".strip())
        token_srcs += [v.name, v.synonym]
    _src_name, rel = ws.source_of_path(meta)
    exact_name = f"{obj.kind} {obj.name}"
    src_tag = text_search.source_tag(src.name)
    return [(
        exact_name, search_tokens(obj.kind, obj.name, obj.synonym), search_tokens(*token_srcs),
        obj.synonym or "", "\n".join(p for p in parts if p)[:_BODY_CAP], src_tag,
        fqn, src.name, fqn, rel, 1,
    )]


# --------------------------------------------------------------------------- #
# Index
# --------------------------------------------------------------------------- #

def _repo_heads(ws: Workspace) -> dict[str, str]:
    """{корень репозитория: sha HEAD} для источников воркспейса (пусто, если git недоступен)."""
    try:
        from . import gitview as _gv
        by_root, _missing = _gv._repos(ws.fts_sources)  # noqa: SLF001 — общий внутренний слой
    except Exception:  # noqa: BLE001
        return {}
    out: dict[str, str] = {}
    for repo in by_root:
        try:
            code, sha = _gv._git(["rev-parse", "HEAD"], repo)  # noqa: SLF001
        except Exception:  # noqa: BLE001
            continue
        if code == 0 and sha.strip():
            out[str(repo)] = sha.strip()
    return out


_FULL_WALK_TTL = 3600.0  # с: не реже раза в час всё равно обходим ФС целиком


def _git_delta(ws: Workspace, was: dict[str, str],
               watch: set[str] | None = None) -> tuple[set[str], set[str]] | None:
    """(кандидаты на переиндексацию, «грязные сейчас» пути) по данным git. None — не доверять.

    Зачем: тёплая перевалидация упиралась в полный обход ФС (на УТ 2.2 с по .bsl плюс 2.4 с по
    метаданным — при нуле изменений). git знает ответ за доли секунды: закоммиченное с момента
    сборки даёт `diff old..HEAD`, незакоммиченное и новое — `status --porcelain -uall`.

    `watch` — пути, которые были ГРЯЗНЫМИ на прошлой сборке. Их обязательно перепроверяем, даже
    если git о них больше не говорит: файл, ВОЗВРАЩЁННЫЙ к закоммиченному состоянию, для
    `git status` чист, а в индексе остаётся его правленая версия. На живом УТ так в индексе
    осталась рутина, которой на диске уже нет.

    None возвращается при ЛЮБОМ сомнении (нет git, репозиторий не найден, сборка без записанных
    коммитов, любая команда с ошибкой) — тогда вызывающий делает полный обход. Ошибиться в
    сторону лишней работы можно, в сторону невидимой правки — нет."""
    if not was:
        return None                      # индекс собран версией без meta.heads
    try:
        from . import gitview as _gv
        by_root, missing = _gv._repos(ws.fts_sources)  # noqa: SLF001 — общий внутренний слой
    except Exception:  # noqa: BLE001
        return None
    if missing or not by_root:
        return None                      # источник вне git — полный обход
    out: set[str] = set(watch or ())     # прошлые «грязные» перепроверяем всегда
    dirty: set[str] = set()
    for repo in by_root:
        key = str(repo)
        old = was.get(key)
        if not old:
            return None                  # про этот репозиторий на момент сборки ничего не знаем
        code, cur = _gv._git(["rev-parse", "HEAD"], repo)  # noqa: SLF001
        if code != 0 or not cur.strip():
            return None
        if cur.strip() != old:
            code, txt = _gv._git(  # noqa: SLF001
                ["diff", "--name-only", f"{old}..HEAD"], repo)
            if code != 0:
                return None              # старый коммит недостижим (rebase/force-push)
            for rel in txt.splitlines():
                rel = rel.strip().strip('"')
                if rel:
                    out.add(str(repo / rel))
        # незакоммиченное и новое: -uall, иначе новый КАТАЛОГ сворачивается в одну запись
        code, txt = _gv._git(["status", "--porcelain", "-uall"], repo)  # noqa: SLF001
        if code != 0:
            return None
        for line in txt.splitlines():
            if len(line) < 4:
                continue
            rel = line[3:].strip().strip('"')
            paths = ([p.strip().strip('"') for p in rel.split(" -> ", 1)]
                     if " -> " in rel else [rel])   # переименование: обе стороны
            for one in paths:
                if one:
                    out.add(str(repo / one))
                    dirty.add(str(repo / one))
    return out, dirty


def indexed_heads(ws: Workspace) -> dict[str, str]:
    """Коммиты, на которых собран индекс (пусто — неизвестно/индекса нет)."""
    path = db_path_for(ws)
    if not path.exists():
        return {}
    try:
        con = sqlite3.connect(str(path))
        try:
            row = con.execute("SELECT value FROM meta WHERE key='heads'").fetchone()
        finally:
            if con is not None:
                con.close()
    except sqlite3.Error:
        return {}
    try:
        return json.loads(row[0]) if row and row[0] else {}
    except (TypeError, ValueError):
        return {}


class FtsIndex:
    def __init__(self, ws: Workspace) -> None:
        self.ws = ws
        self.path = db_path_for(ws)
        self._last_refresh = 0.0
        self._build_lock = threading.Lock()  # CAS флага _building (держится кратко)
        self._building = False                # идёт ли сборка (fg или bg) — единств. писатель
        self._lock_handle = None              # handle межпроцессного лока (для heartbeat)
        self._last_beat = 0.0
        self._sources_verified = False        # сверяли ли состав источников с записанным

    # -- status -------------------------------------------------------------

    def build_in_progress(self) -> bool:
        """Строится ли индекс в этом или другом процессе — без открытия SQLite.

        Этот быстрый предикат нужен структурным инструментам: во время полной пересборки
        таблица symbols временно пуста, и прежний фолбэк запускал многоминутный живой скан.
        Проверка только памяти и heartbeat-файла не ждёт SQLite-lock и годится для hot path.
        """
        if self._building:
            return True
        lock = Path(str(self.path) + ".building")
        try:
            return lock.is_file() and time.time() - lock.stat().st_mtime <= _BUILD_LOCK_STALE
        except OSError:
            return False

    def freshness(self) -> dict:
        """Commit identity is authoritative; an old build date alone is not stale."""
        heads = _repo_heads(self.ws)
        indexed = {}
        meta = {}
        try:
            # Read-only: checking freshness must never create or migrate an index.
            with sqlite3.connect(self.path.as_uri() + "?mode=ro", uri=True, timeout=2) as con:
                if con.execute("PRAGMA user_version").fetchone()[0] != _SCHEMA_VERSION:
                    return {"state": "stale", "reason": "schema_outdated", "fresh": False}
                meta = dict(con.execute("SELECT key,value FROM meta WHERE key IN ('heads','sources','built_at')"))
            indexed = json.loads(meta.get("heads") or "{}")
        except (sqlite3.Error, ValueError, OSError):
            return {"state": "unknown", "reason": "index_unreadable", "fresh": False}
        fresh = bool(heads) and heads == indexed and not self._sources_changed(meta)
        return {"state": "current" if fresh else "stale", "fresh": fresh,
                "source_heads": heads, "indexed_heads": indexed, "built_at": meta.get("built_at")}

    def status(self) -> dict:
        """Состояние индекса, включая идущую сборку в ДРУГОМ процессе.

        Флаг `building` показывал только сборку этого процесса, а схема пересоздаётся отдельным
        коммитом — поэтому всё окно пересборки (на большой конфигурации это минуты) читатели
        видели `symbols=0` и молча уезжали в полный скан, не понимая, что индекс строится, а не
        отсутствует. Теперь это видно в ответе и в metrics."""
        building = self.build_in_progress()
        out: dict = {"available": fts_available(), "db": str(self.path),
                     "built": False, "building": building}
        if building and not self._building:
            out["building_elsewhere"] = True  # строит другой процесс, не мы
        if not self.path.is_file():
            return out
        try:
            con = _connect(self.path, readonly=True)
            try:
                if con.execute("PRAGMA user_version").fetchone()[0] != _SCHEMA_VERSION:
                    out["schema_outdated"] = True  # нужна полная пересборка, инкремент не спасёт
                    return out
                meta = dict(con.execute("SELECT key, value FROM meta"))
                units = con.execute("SELECT count(*) FROM unit_map").fetchone()[0]
                files = con.execute("SELECT count(*) FROM files").fetchone()[0]
                symbols = con.execute("SELECT count(*) FROM symbols").fetchone()[0]
            finally:
                con.close()
        except sqlite3.Error as exc:
            # «Не смог прочитать» — НЕ то же, что «индекс пуст». Пока ошибка глушилась, занятая
            # чужой записью БД отдавала built=false, и это читалось как «индекса нет»: я сам так
            # решил, что пять воркспейсов потеряли индекс, хотя в файлах лежало 1.2 млн рутин.
            out["built"] = None
            out["unreadable"] = str(exc)[:200]
            out["note"] = ("Состояние индекса прочитать не удалось (обычно БД занята идущей "
                           "сборкой). Это НЕ признак отсутствия индекса — повторите позже.")
            return out
        out.update(built=bool(units or symbols), built_at=meta.get("built_at"), units=units,
                   files=files, symbols=symbols, size_bytes=self.path.stat().st_size)
        if out["built"]:
            out["sources_changed"] = changed = self._sources_changed(meta)
            if changed and not meta.get("sources"):
                out["note"] = ("Состав источников НЕ ПОДТВЕРЖДЁН: индекс собран версией без "
                               "отпечатка состава. Назначен рефреш, он запишет отпечаток. "
                               "Полные счётчики пока считать нельзя.")
            elif changed:
                out["note"] = ("Состав источников изменился после сборки (подключено или "
                               "отключено расширение) — индекс неполон, идёт/нужен рефреш. "
                               "Полные счётчики пока считать нельзя.")
        if not out["built"]:
            # Пустой индекс при существующем файле — это либо идущая сборка, либо сорванная:
            # называем причину, чтобы «нет индекса» не читалось как «нет данных в конфигурации».
            out["note"] = ("Индекс пуст: сборка идёт" if out["building"]
                           else "Индекс пуст: сборка не завершена — запустите её заново "
                                "(кнопка в админке или serve-lite --build-fts).")
        if freshness.required():
            with freshness.read_lock(self.ws.root) as acquired:
                out["freshness"] = self.freshness() if acquired else {"state": "updating", "fresh": False}
        return out

    # -- build / refresh ------------------------------------------------------

    def _try_start_build(self, *, force: bool) -> bool:
        """CAS: занять флаг «строится», если сборка не идёт и (force | истёк TTL).
        _build_lock держится лишь на время проверки, не на время самой сборки."""
        with self._build_lock:
            if self._building:
                return False
            if not force and time.monotonic() - self._last_refresh < _REFRESH_TTL:
                return False
            self._building = True
            return True

    def ensure_background(self, *, force: bool = False) -> bool:
        """Неблокирующе запустить инкрементальную сборку в daemon-потоке (если она не идёт
        и force|истёк TTL); поиск при этом работает по текущему индексу. Возвращает True,
        если сборка запущена этим вызовом."""
        if not fts_available():
            return False
        # Смена состава источников обходит TTL: ждать до 30 с с индексом без целого расширения
        # нельзя. Проверяем ОДИН раз на процесс (дальше отпечаток уже совпадает).
        if not force and not self._sources_verified:
            self._sources_verified = True
            try:
                if self.status().get("sources_changed"):
                    force = True
            except Exception:  # noqa: BLE001 — статус не должен мешать сборке
                pass
        if not self._try_start_build(force=force):
            return False

        def _run() -> None:
            try:
                self._build_locked()
            except Exception:  # noqa: BLE001 — фон не должен ронять сервер
                logging.getLogger(__name__).exception("fts: фоновая сборка упала (%s)", self.path)
            finally:
                with self._build_lock:
                    self._building = False

        threading.Thread(target=_run, name="fts-build", daemon=True).start()
        return True

    def _wait_not_building(self, timeout: float) -> bool:
        """Дождаться конца сборки, идущей в ЭТОМ процессе. True — флаг свободен."""
        deadline = time.monotonic() + timeout
        while True:
            with self._build_lock:
                if not self._building:
                    return True
            if time.monotonic() >= deadline:
                return False
            time.sleep(0.05)

    def build(self, *, wait: float = _BUILD_WAIT) -> dict:
        """Синхронная сборка (кнопка админки / --build-fts): по возвращении индекс СОБРАН.

        Если сборка уже идёт (фоновый прогрев или другой процесс) — не встаём вторым
        писателем, а ДОЖИДАЕМСЯ её (ограниченно по времени): вызывающий вправе считать, что
        после build() без ошибки индекс готов. wait=0 — не ждать (для не-блокирующих путей)."""
        if not fts_available():
            return {"error": "FTS5 недоступен в этой сборке Python (sqlite3 без fts5)."}
        if not self._try_start_build(force=True):
            # строится в этом процессе: ждём готовности вместо второго писателя
            if self._wait_not_building(wait) and self._built_at():
                return {"status": "built_by_background",
                        "note": "Сборку завершил фоновый прогрев.",
                        **{k: v for k, v in self.status().items() if k in ("units", "files")}}
            return {"status": "building", "note": "Сборка индекса ещё идёт; повторите позже."}
        try:
            return self._build_locked(wait=wait)
        finally:
            with self._build_lock:
                self._building = False

    def _build_locked(self, *, wait: float = 0.0) -> dict:
        if not freshness.required():
            return self._build_locked_current(wait=wait)
        with freshness.read_lock(self.ws.root) as acquired:
            if not acquired:
                return {"status": "building", "note": "Source refresh is in progress."}
            return self._build_locked_current(wait=wait)

    def _build_locked_current(self, *, wait: float = 0.0) -> dict:
        """Единственный писатель В ЭТОМ процессе гарантирован флагом _building; плюс
        МЕЖПРОЦЕССНЫЙ лок (файл `<db>.building`): если индекс строит другой процесс (общий
        каталог ~/.onec-lite/fts), не деремся за один файл БД (иначе блокировки SQLite /
        зависания вызовов) — фоновый путь (wait=0) сразу уступает, синхронный build() ждёт."""
        lock = _acquire_build_lock(self.path)
        if lock is None and wait > 0:
            deadline = time.monotonic() + wait
            while lock is None and time.monotonic() < deadline:
                time.sleep(0.2)
                lock = _acquire_build_lock(self.path)
        if lock is None:
            self._last_refresh = time.monotonic()  # строит другой процесс — отступаем по TTL
            return {"status": "building",
                    "note": "Индекс строит другой процесс — пропускаю (общий каталог fts)."}
        self._lock_handle = lock
        try:
            return self._run_build()
        finally:
            self._lock_handle = None
            _release_build_lock(lock)

    def _run_build(self) -> dict:
        """Incremental build by mtime (первый прогон индексирует всё). Единственный писатель
        гарантирован _building (в процессе) и файловым локом (между процессами)."""
        t0 = time.monotonic()
        con = _connect(self.path)
        try:
            _ensure_schema(con)
            known: dict[str, float] = {
                p: m for p, m in con.execute("SELECT path, mtime FROM files")
            }
            seen: set[str] = set()
            added = updated = removed = units_written = 0

            def reindex(abs_path: Path, kind: str, rows: list[tuple], mtime: float) -> int:
                """Перезаписать юниты файла. Возвращает число записанных — счётчик обязан
                считаться у ВЫЗЫВАЮЩЕГО: замыкание на nonlocal работало только для полного
                обхода, а git-дельта отчитывалась «units_written: 0» при записанных юнитах."""
                key = str(abs_path)
                for tbl, rid in con.execute(
                    "SELECT tbl, rowid_ref FROM unit_map WHERE path=?", (key,)
                ):
                    target = "units_routine" if tbl == "routine" else "units_object"
                    con.execute(f"DELETE FROM {target} WHERE rowid=?", (rid,))
                con.execute("DELETE FROM unit_map WHERE path=?", (key,))
                written = 0
                tbl_kind = "routine" if kind == "bsl" else "object"
                target_tbl = "units_routine" if kind == "bsl" else "units_object"
                for row in rows:
                    cur = con.execute(
                        f"INSERT INTO {target_tbl}(exact_name, title, tokens, documentation, body,"
                        " source_tag, display, source, object, path, line)"
                        " VALUES(?,?,?,?,?,?,?,?,?,?,?)", row,
                    )
                    con.execute("INSERT INTO unit_map(path, tbl, rowid_ref) VALUES(?,?,?)",
                                (key, tbl_kind, cur.lastrowid))
                    written += 1
                con.execute(
                    "INSERT OR REPLACE INTO files(path, mtime, kind) VALUES(?,?,?)",
                    (key, mtime, kind),
                )
                return written

            # БЫСТРЫЙ ПУТЬ: если git может перечислить изменения с момента сборки, полный обход
            # ФС не нужен. Он остаётся обязательным, когда git молчит, состав источников
            # разошёлся или прошёл час — иначе правка, невидимая для git, залежалась бы навсегда.
            meta_rows = dict(con.execute("SELECT key, value FROM meta"))
            fast = None
            if not self._sources_changed(meta_rows) and self._full_walk_fresh(meta_rows):
                try:
                    was = json.loads(meta_rows.get("heads") or "{}")
                    watch = set(json.loads(meta_rows.get("dirty_at_build") or "[]"))
                except (TypeError, ValueError):
                    was, watch = {}, set()
                fast = _git_delta(self.ws, was, watch)
            if (mod := _native()) is not None:
                # Close Python connection before Rust opens its write transaction.
                con.close()
                con = None
                src_tuples = [
                    (s.name, s.fmt, str(s.root), str(s.files_root))
                    for s in self.ws.fts_sources
                ]
                lock_path = str(self._lock_handle[1]) if self._lock_handle else None
                sources_json = json.dumps(_source_fingerprint(self.ws), ensure_ascii=False)
                heads_now = _repo_heads(self.ws)
                heads_json = json.dumps(heads_now, ensure_ascii=False)
                if fast is not None:
                    delta, dirty_now = fast
                    src_idx = {id(s): i for i, s in enumerate(self.ws.fts_sources)}
                    delta_entries = [
                        (k, src_idx[id(s)])
                        for k, s in sorted(self._delta_keys(delta).items())
                    ]
                    dirty_json = json.dumps(sorted(dirty_now), ensure_ascii=False)
                    res = mod.build_fts_delta(
                        str(self.path), src_tuples, delta_entries,
                        str(self.ws.root), sources_json, heads_json, dirty_json, lock_path,
                    )
                else:
                    dirty_now: set[str] = set()
                    try:
                        fresh = _git_delta(self.ws, heads_now)
                        if fresh is not None:
                            dirty_now = fresh[1]
                    except Exception:  # noqa: BLE001
                        dirty_now = set()
                    dirty_json = json.dumps(sorted(dirty_now), ensure_ascii=False)
                    res = mod.build_fts_full(
                        str(self.path), src_tuples,
                        str(self.ws.root), sources_json, heads_json, dirty_json, lock_path,
                    )
                self._last_refresh = time.monotonic()
                return {
                    "files_added": res["files_added"],
                    "files_updated": res["files_updated"],
                    "files_removed": res["files_removed"],
                    "units_written": res["units_written"],
                    "scan": res["scan"],
                    "seconds": res["seconds"],
                    "units": res["units"],
                    "files": res["files"],
                }

            if fast is not None:
                delta, dirty_now = fast
                stats = self._apply_delta(con, delta, known, reindex)
                return self._finish_build(con, t0, scan="git-delta", full_walk=False,
                                          dirty=dirty_now, **stats)

            # fresh=True: TTL-кэши списков скрыли бы удалённые файлы; исчезнувший между
            # листингом и stat() файл не попадает в seen -> его подметёт свип удалений.
            for s in self.ws.fts_sources:
                # mtime приходит из записи каталога (scandir) — без второго stat на файл
                for p, mtime in self.ws.bsl_files_stat(s, fresh=True):
                    key = str(p)
                    seen.add(key)
                    if known.get(key) == mtime:
                        continue
                    units_written += reindex(p, "bsl", _bsl_units(self.ws, s, p), mtime)
                    _write_symbols(con, self.ws, s, p)  # рутины+вызовы того же обхода
                    added += 1 if key not in known else 0
                    updated += 1 if key in known else 0
                    now = time.monotonic()
                    if now - self._last_beat > _LOCK_HEARTBEAT:
                        self._last_beat = now
                        _touch_build_lock(self._lock_handle)  # «я жив» для чужих процессов
                for ref in self.ws.listing(s, fresh=True):
                    meta_path = ref[1]
                    key = str(meta_path)
                    try:
                        mtime = meta_path.stat().st_mtime
                    except OSError:
                        continue
                    seen.add(key)
                    if known.get(key) == mtime:
                        continue
                    units_written += reindex(meta_path, "meta",
                                            _object_units(self.ws, s, ref), mtime)
                    added += 1 if key not in known else 0
                    updated += 1 if key in known else 0

            for gone in set(known) - seen:
                self._forget(con, gone)
                removed += 1

            # Полный обход тоже фиксирует «грязные сейчас» — чтобы следующая быстрая
            # перевалидация перепроверила их даже после возврата к закоммиченному состоянию.
            dirty_now: set[str] = set()
            try:
                fresh = _git_delta(self.ws, _repo_heads(self.ws))
                if fresh is not None:
                    dirty_now = fresh[1]
            except Exception:  # noqa: BLE001 — список наблюдения не обязателен для полного обхода
                dirty_now = set()
            return self._finish_build(con, t0, scan="full", full_walk=True, dirty=dirty_now,
                                      added=added, updated=updated, removed=removed,
                                      units_written=units_written)
        finally:
            if con is not None:
                con.close()

    def _forget(self, con: sqlite3.Connection, gone: str) -> None:
        """Убрать из индекса все следы файла (юниты, рутины, триграммы, рёбра, запись о файле)."""
        for tbl, rid in con.execute("SELECT tbl, rowid_ref FROM unit_map WHERE path=?", (gone,)):
            target = "units_routine" if tbl == "routine" else "units_object"
            con.execute(f"DELETE FROM {target} WHERE rowid=?", (rid,))
        con.execute("DELETE FROM unit_map WHERE path=?", (gone,))
        con.execute("DELETE FROM files WHERE path=?", (gone,))
        con.execute(
            "DELETE FROM calls WHERE caller_id IN (SELECT id FROM symbols WHERE path=?)", (gone,))
        con.execute(
            "DELETE FROM symbol_trigrams WHERE rowid IN (SELECT id FROM symbols WHERE path=?)",
            (gone,),
        )
        con.execute("DELETE FROM symbols WHERE path=?", (gone,))

    def _full_walk_fresh(self, meta: dict) -> bool:
        """Не пора ли всё равно обойти ФС целиком (страховка от невидимого для git)."""
        try:
            return time.time() - float(meta.get("full_walk_at") or 0) < _FULL_WALK_TTL
        except (TypeError, ValueError):
            return False

    def _delta_keys(self, delta: set[str]) -> dict[str, LiteSource]:
        """Пути от git -> ключи индекса в той форме, в какой их пишет обход источника.

        git отдаёт пути от СВОЕГО корня репозитория (канонический путь), а индекс хранит их
        от files_root источника, как он задан в конфигурации. Если формы различаются
        (8.3-имена Windows вроде RUNNER~1, junction/symlink, subst-диск, регистр букв),
        сравнение строк по префиксу молча отбрасывало правку как «вне источников»: heads
        записывались новые, а файл оставался в индексе старым (или удалённым — живым).
        Поэтому сравниваем канонические пути, а ключ строим от files_root источника.
        При вложенных корнях побеждает самый глубокий."""
        roots = sorted(((s.files_root.resolve(), s) for s in self.ws.fts_sources),
                       key=lambda item: len(item[0].parts), reverse=True)
        out: dict[str, LiteSource] = {}
        for raw in delta:
            canon = Path(raw).resolve()
            for root, src in roots:
                try:
                    rel = canon.relative_to(root)
                except ValueError:
                    continue
                out[str(src.files_root / rel)] = src
                break                           # иначе путь вне индексируемых источников
        return out

    def _apply_delta(self, con: sqlite3.Connection, delta: set[str],
                     known: dict[str, float], reindex) -> dict:
        """Переиндексировать ТОЛЬКО перечисленные git'ом пути. Обхода ФС нет."""
        added = updated = removed = units_written = 0
        listings: dict[str, dict[str, tuple]] = {}
        for key, src in sorted(self._delta_keys(delta).items()):
            path = Path(key)
            if not path.is_file():
                if key in known:
                    self._forget(con, key)
                    removed += 1
                continue
            try:
                mtime = path.stat().st_mtime
            except OSError:
                continue
            if known.get(key) == mtime:
                continue                        # git знает о правке, а файл уже проиндексирован
            if path.suffix.lower() == ".bsl":
                units_written += reindex(path, "bsl",
                                         _bsl_units(self.ws, src, path), mtime)
                _write_symbols(con, self.ws, src, path)
            else:
                # метаданные: карточка объекта строится по ref из листинга источника
                refs = listings.get(src.name)
                if refs is None:
                    refs = {str(r[1]): r for r in self.ws.listing(src, fresh=True)}
                    listings[src.name] = refs
                ref = refs.get(key)
                if ref is None:
                    continue                    # не файл-владелец объекта (форма, шаблон и пр.)
                units_written += reindex(path, "meta",
                                        _object_units(self.ws, src, ref), mtime)
            added += 1 if key not in known else 0
            updated += 1 if key in known else 0
        return {"added": added, "updated": updated, "removed": removed,
                "units_written": units_written}

    def _finish_build(self, con: sqlite3.Connection, t0: float, *, scan: str, full_walk: bool,
                      added: int, updated: int, removed: int, units_written: int,
                      dirty: set[str] | None = None) -> dict:
        """Записать метаданные сборки и вернуть отчёт (общее для полного обхода и git-дельты)."""
        stamp = [
            ("built_at", time.strftime("%Y-%m-%d %H:%M:%S")),
            ("root", json.dumps(str(self.ws.root), ensure_ascii=False)),
            # Состав ИСТОЧНИКОВ на момент сборки. Имя БД — хэш только корня, а _is_stale
            # проверяет пофайлово: появление или отключение целого расширения так не заметить.
            # Подключив расширение на 689 файлов, мы получали built=true при отсутствии в
            # индексе всего источника — до следующего рефреша по TTL.
            ("sources", json.dumps(_source_fingerprint(self.ws), ensure_ascii=False)),
            # Коммиты репозиториев на момент сборки. Без них ЗАКОММИЧЕННАЯ после сборки правка
            # была невидима: живым разбором подмешивается только незакоммиченное (git status),
            # а строк по такому файлу в выборке нет — значит и пометки stale не будет. Имея
            # базовый коммит, потребитель одним `git diff --name-only` узнаёт, что догонять.
            ("heads", json.dumps(_repo_heads(self.ws), ensure_ascii=False)),
            ("last_scan", scan),
            # Список наблюдения: пути, грязные на момент сборки. Файл, возвращённый к
            # закоммиченному состоянию, для `git status` чист — без этого списка быстрый путь
            # его больше не увидит, и в индексе останется правленая версия (на живом УТ так
            # осталась рутина, которой на диске уже нет).
            ("dirty_at_build", json.dumps(sorted(dirty or ()), ensure_ascii=False)),
        ]
        if full_walk:
            stamp.append(("full_walk_at", str(time.time())))
        for key, value in stamp:
            con.execute("INSERT OR REPLACE INTO meta(key, value) VALUES(?, ?)", (key, value))
        con.commit()
        self._last_refresh = time.monotonic()
        return {
            "files_added": added, "files_updated": updated, "files_removed": removed,
            "units_written": units_written, "scan": scan,
            "seconds": round(time.monotonic() - t0, 1),
            **{k: v for k, v in self.status().items() if k in ("units", "files")},
        }

    def _sources_changed(self, meta: dict) -> bool:
        """Разошёлся ли состав источников с записанным при сборке.

        Отсутствующий или битый отпечаток — тоже «разошёлся», а не «не знаю». Возврат None
        означал, что вызывающие (status и ensure_background) молча считали состав совпадающим:
        на боевом УТ индекс, собранный старой версией по пяти источникам, обслуживал воркспейс
        из ШЕСТИ — 689 файлов расширения были невидимы для индексного пути, и ни одного признака
        неполноты в ответе не было. Один принудительный рефреш записывает отпечаток, после чего
        ответ становится точным — это дешевле, чем неверный ответ без флага."""
        raw = meta.get("sources")
        if not raw:
            return True
        try:
            was = json.loads(raw)
        except (TypeError, ValueError):
            return True
        return sorted(was) != _source_fingerprint(self.ws)

    def _built_at(self) -> str | None:
        """Время последней ЗАВЕРШЁННОЙ сборки (meta.built_at пишется одним коммитом в конце)
        или None: файла нет / схема устарела / первая сборка ещё не докоммичена."""
        if not self.path.is_file():
            return None
        try:
            con = _connect(self.path, readonly=True)
            try:
                if con.execute("PRAGMA user_version").fetchone()[0] != _SCHEMA_VERSION:
                    return None
                row = con.execute("SELECT value FROM meta WHERE key='built_at'").fetchone()
                return row[0] if row else None
            finally:
                con.close()
        except sqlite3.Error:
            return None

    def git_covers_all_sources(self) -> bool:
        """True if every workspace source is git-tracked and recorded in `meta.heads`.

        When True, `_dirty_bsl_files | _behind_index_files` is guaranteed complete, so an empty
        symbol lookup is a proven zero (no 20-second full-repo ripgrep fallback on typos).
        """
        if not self.path.is_file():
            return False
        if freshness.required():
            return True
        try:
            con = _connect(self.path, readonly=True)
            try:
                if con.execute("PRAGMA user_version").fetchone()[0] != _SCHEMA_VERSION:
                    return False
                meta = dict(con.execute("SELECT key, value FROM meta WHERE key IN ('heads', 'sources')"))
            finally:
                con.close()
            if self._sources_changed(meta):
                return False
            indexed = json.loads(meta.get("heads") or "{}")
            if not indexed:
                return False
            now_heads = _repo_heads(self.ws)
            if not now_heads:
                return False
            # Verify every workspace source root sits inside a git repo represented in both maps.
            repo_roots = [Path(r).resolve() for r in now_heads if r in indexed]
            if not repo_roots:
                return False
            for s in self.ws.sources:
                sroot = s.root.resolve()
                if not any(sroot == rr or rr in sroot.parents for rr in repo_roots):
                    return False
            return True
        except (sqlite3.Error, ValueError, OSError):
            return False

    # -- search ---------------------------------------------------------------

    def search(self, query: str, *, limit: int = 20, unit: str = "", source: str = "",
                offset: int = 0) -> dict:
        if not freshness.required():
            return self._search_current(query, limit=limit, unit=unit, source=source, offset=offset)
        def unavailable(state):
            # Explicit error suppresses the server's automatic rg fallback: it must not
            # hide an incomplete index or race a source publication.
            return {"query": query, "ready": False, "stale": True,
                    "degraded": "fts_index_" + state["state"], "freshness": state,
                    "error": "Search index is updating or does not match the source commit; retry after refresh."}
        with freshness.read_lock(self.ws.root) as acquired:
            if not acquired:
                return unavailable({"state": "updating", "fresh": False})
            before = self.freshness()
            if not before["fresh"]:
                # Keep normal lazy recovery as a second line of defence. The scheduled
                # refresh performs the primary, verified rebuild.
                self.ensure_background()
                return unavailable(before)
            result = self._search_current(query, limit=limit, unit=unit, source=source, offset=offset)
            after = self.freshness()
            if not after["fresh"] or after.get("source_heads") != before.get("source_heads"):
                return unavailable(after)
            result["freshness"] = after
            return result

    def _symbol_fast_hits(
        self,
        con: sqlite3.Connection,
        qsym: text_search.QualifiedSymbol,
        *,
        source: str,
        limit: int,
        timeout_s: float,
    ) -> tuple[str, list[dict]]:
        """Tier 0: B-tree exact & prefix lookup in `symbols` (<2 ms) for full method names."""
        low = qsym.routine.lower()
        where_extra = ""
        extra_args: list = []
        if source:
            where_extra += " AND source = ?"
            extra_args.append(source)
        if qsym.kind and qsym.obj:
            where_extra += " AND object_low = ?"
            extra_args.append(f"{qsym.kind}.{qsym.obj}".lower())
        elif qsym.obj:
            where_extra += " AND (object_low = ? OR object_low LIKE ?)"
            ol = qsym.obj.lower()
            extra_args.extend([ol, f"%.{ol}"])
        elif qsym.kind:
            where_extra += " AND object_low LIKE ?"
            extra_args.append(f"{qsym.kind.lower()}.%")
        if qsym.module:
            where_extra += " AND lower(module) = ?"
            extra_args.append(qsym.module.lower())

        order_sql = (
            " ORDER BY export DESC,"
            " CASE WHEN object LIKE 'CommonModule.%' THEN 0"
            "      WHEN object LIKE 'Configuration%' THEN 1"
            "      WHEN object LIKE 'Document.%' THEN 2"
            "      WHEN object LIKE 'Catalog.%' THEN 3 ELSE 4 END,"
            " length(name_low), object, module"
        )
        base_sql = (
            "SELECT source, object, module, path, name, start_line, export"
            " FROM symbols WHERE "
        )

        def _to_items(rows: list[tuple], *, base_score: float, exact: bool) -> list[dict]:
            items: list[dict] = []
            for src_name, obj, mod, abs_path, rt_name, start_line, exp in rows:
                _s, rel = self.ws.source_of_path(Path(abs_path))
                tag = "Экспорт " if exp else ""
                items.append({
                    "title": rt_name,
                    "unit": "routine",
                    "source": src_name,
                    "object": obj,
                    "path": rel,
                    "line": start_line,
                    "snippet": f"{tag}[{rt_name}] ({obj} ▸ {mod})",
                    "score": base_score,
                    "exact_symbol": exact,
                    "_abs": abs_path,
                })
            return items

        _set_deadline(con, timeout_s)
        try:
            exact_rows = con.execute(
                base_sql + "name_low = ?" + where_extra + order_sql + " LIMIT ?",
                [low, *extra_args, max(1, limit)],
            ).fetchall()
            if exact_rows:
                return "symbol_exact", _to_items(exact_rows, base_score=1000.0, exact=True)
            if len(low) >= 4:
                hi = low[:-1] + chr(ord(low[-1]) + 1)
                pref_rows = con.execute(
                    base_sql + "name_low >= ? AND name_low < ?" + where_extra + order_sql + " LIMIT ?",
                    [low, hi, *extra_args, max(1, limit)],
                ).fetchall()
                if pref_rows:
                    return "symbol_prefix", _to_items(pref_rows, base_score=500.0, exact=False)
        except sqlite3.OperationalError:
            return "", []
        finally:
            con.set_progress_handler(None, 0)
        return "", []

    def _trigram_search_hits(
        self,
        con: sqlite3.Connection,
        raw_tokens: list[str],
        *,
        source: str,
        limit: int,
        timeout_s: float,
    ) -> list[dict]:
        """Fast substring match on routine names via `symbol_trigrams` FTS5 (1–3 ms)."""
        # Prefer longest identifier-like tokens (>=3 chars) for trigram substring lookup.
        cands = sorted(
            [t for t in raw_tokens if len(t) >= 3],
            key=lambda t: (-int(text_search.is_identifier_like(t)), -len(t)),
        )[:2]
        if not cands:
            return []
        _set_deadline(con, timeout_s)
        out: list[dict] = []
        seen: set[tuple] = set()
        try:
            for tok in cands:
                tq = text_search.trigram_query(tok)
                if not tq:
                    continue
                low = tok.lower()
                sql = (
                    "SELECT s.source, s.object, s.module, s.path, s.name, s.start_line, s.export"
                    " FROM symbol_trigrams t JOIN symbols s ON s.id = t.rowid"
                    " WHERE symbol_trigrams MATCH ? AND s.name_low LIKE ?"
                )
                args: list = [tq, f"%{low}%"]
                if source:
                    sql += " AND s.source = ?"
                    args.append(source)
                sql += (
                    " ORDER BY s.export DESC, length(s.name_low),"
                    " CASE WHEN s.object LIKE 'CommonModule.%' THEN 0"
                    "      WHEN s.object LIKE 'Document.%' THEN 1"
                    "      WHEN s.object LIKE 'Catalog.%' THEN 2 ELSE 3 END"
                    " LIMIT ?"
                )
                args.append(max(1, limit))
                rows = con.execute(sql, args).fetchall()
                for src_name, obj, mod, abs_path, rt_name, start_line, exp in rows:
                    _s, rel = self.ws.source_of_path(Path(abs_path))
                    key = ("routine", src_name, obj, rt_name, rel, start_line)
                    if key in seen:
                        continue
                    seen.add(key)
                    tag = "Экспорт " if exp else ""
                    out.append({
                        "title": rt_name,
                        "unit": "routine",
                        "source": src_name,
                        "object": obj,
                        "path": rel,
                        "line": start_line,
                        "snippet": f"{tag}[{rt_name}] ({obj} ▸ {mod})",
                        "score": 200.0,
                        "_abs": abs_path,
                    })
                if len(out) >= limit:
                    break
        except sqlite3.OperationalError:
            return out
        finally:
            con.set_progress_handler(None, 0)
        return out[:limit]

    def _query_fts_table(
        self,
        con: sqlite3.Connection,
        tbl: str,
        unit_kind: str,
        match_expr: str,
        *,
        fetch_limit: int,
        sql_offset: int,
        timeout_s: float,
    ) -> tuple[list[tuple], bool]:
        """Run one FTS5 MATCH on `units_routine` or `units_object` (no `body`, no UNINDEXED filter)."""
        _set_deadline(con, timeout_s)
        try:
            rows = con.execute(
                "SELECT display, source, object, path, line,"
                f"       snippet({tbl}, -1, '[', ']', '…', 12) AS snip,"
                f"       bm25({tbl}, {_BM25_WEIGHTS}) AS rank,"
                "       exact_name, title, tokens, documentation"
                f" FROM {tbl} WHERE {tbl} MATCH ? ORDER BY rank LIMIT ? OFFSET ?",
                (match_expr, fetch_limit, sql_offset),
            ).fetchall()
            return [(r[0], unit_kind, r[1], r[2], r[3], r[4], r[5], r[6], r[7], r[8], r[9], r[10])
                    for r in rows], False
        except sqlite3.OperationalError as exc:
            if "interrupted" in str(exc).lower():
                return [], True
            raise
        finally:
            con.set_progress_handler(None, 0)

    def _count_fts_capped(
        self,
        con: sqlite3.Connection,
        tables: list[tuple[str, str]],
        match_expr: str,
        *,
        timeout_s: float,
    ) -> tuple[int, bool]:
        """Bounded count up to `_COUNT_CAP + 1` so wide OR tiers never burn seconds on COUNT(*)."""
        if timeout_s <= 0.1:
            return 0, True
        total = 0
        capped = False
        _set_deadline(con, timeout_s)
        try:
            for tbl, _uk in tables:
                remain = (_COUNT_CAP + 1) - total
                if remain <= 0:
                    capped = True
                    break
                n = con.execute(
                    f"SELECT count(*) FROM (SELECT 1 FROM {tbl} WHERE {tbl} MATCH ? LIMIT ?)",
                    (match_expr, remain),
                ).fetchone()[0]
                total += n
                if total > _COUNT_CAP:
                    total = _COUNT_CAP
                    capped = True
                    break
        except sqlite3.OperationalError:
            return total, True
        finally:
            con.set_progress_handler(None, 0)
        return total, capped

    def _lookup_file_mtimes(self, con: sqlite3.Connection, rel_paths: list[str]) -> dict[str, float]:
        """Targeted `files` lookup ONLY for the final returned paths (0.1 ms vs 587 ms full dump)."""
        candidates: list[str] = []
        seen: set[str] = set()
        for rel in rel_paths:
            for s in self.ws.fts_sources:
                cand = str(s.files_root / rel)
                if cand not in seen:
                    seen.add(cand)
                    candidates.append(cand)
        if not candidates:
            return {}
        out: dict[str, float] = {}
        for i in range(0, len(candidates), 400):
            chunk = candidates[i: i + 400]
            marks = ",".join("?" for _ in chunk)
            for p, mt in con.execute(f"SELECT path, mtime FROM files WHERE path IN ({marks})", chunk):
                out[p] = mt
        return out

    def _search_current(self, query: str, *, limit: int = 20, unit: str = "", source: str = "",
                        offset: int = 0) -> dict:
        if not fts_available():
            return {"error": "FTS5 недоступен в этой сборке Python (sqlite3 без fts5).",
                    "fts_available": False, "ready": False}
        tiers = text_search.build_tiered_queries(query)
        qsym = text_search.parse_qualified_symbol(query)
        if not tiers and qsym is None:
            return {"error": "Пустой запрос."}
        if self._built_at() is None:
            # индекс ещё не построен/не докоммичен: запускаем фон и честно сообщаем «не готов»,
            # чтобы вызывающий (fts_search) прозрачно деградировал на rg, а не отдал пусто.
            self.ensure_background(force=True)
            return {"query": query, "ready": False, "building": self._building,
                    "note": "Индекс поиска строится в фоне — используйте search_code или "
                            "повторите запрос чуть позже."}
        self.ensure_background()  # неблокирующий инкрементальный рефреш по TTL (в фоне)

        norm_unit = (unit or "").strip().lower()
        if norm_unit == "routine":
            tables = [("units_routine", "routine")]
        elif norm_unit == "object":
            tables = [("units_object", "object")]
        elif norm_unit:
            return {"error": f"Неизвестный unit='{unit}'. Допустимо: 'routine', 'object' или пусто."}
        else:
            tables = [("units_routine", "routine"), ("units_object", "object")]

        src_tag_val = text_search.source_tag(source) if source else ""
        start_offset = max(0, offset)
        lim = max(1, limit)
        want_window = start_offset + lim
        rerank = start_offset < 1000
        fetch_limit = min(400, max(50, want_window * 4)) if rerank else lim
        min_sufficient = min(want_window, max(lim, 5))

        t_start = time.monotonic()
        total_deadline = t_start + _FTS_TOTAL_TIMEOUT
        query_low = query.strip().lower()
        terms = text_search.query_terms(query)
        raw_toks = text_search.raw_query_tokens(query)

        merged: list[dict] = []
        index_by_key: dict[tuple, int] = {}
        winning_tier = ""
        winning_match = ""
        timed_out = False

        def _add_item(item: dict) -> None:
            key = (item["unit"], item["source"], item["object"],
                   item["title"], item["path"], int(item["line"]))
            existing = index_by_key.get(key)
            if existing is not None:
                # Preserve Tier 0 top position, but upgrade synthetic snippet with FTS snippet.
                if merged[existing].get("exact_symbol") and not item.get("exact_symbol"):
                    if item.get("snippet"):
                        merged[existing]["snippet"] = item["snippet"]
                return
            index_by_key[key] = len(merged)
            merged.append(item)

        con = _connect(self.path, readonly=True)
        try:
            # Tier 0: instant B-tree lookup on `symbols` for single / qualified method names.
            if norm_unit != "object" and qsym is not None and start_offset < 200:
                rem = total_deadline - time.monotonic()
                if rem > 0.2:
                    t0_name, sym_items = self._symbol_fast_hits(
                        con, qsym, source=source, limit=min(100, want_window * 2),
                        timeout_s=min(_FTS_TIER_TIMEOUT, rem),
                    )
                    if sym_items:
                        winning_tier = t0_name
                        winning_match = f"symbols:{qsym.raw}"
                        for it in sym_items:
                            _add_item(it)

            # Tiers 1..5: FTS5 cascade from exact whole-token AND to bounded sub-word fallback.
            fts_match_for_count = ""
            trigram_tried = False
            for tier_name, base_expr in tiers:
                if len(merged) >= min_sufficient:
                    break
                # Before dropping to sub-word splits, try `symbol_trigrams` (1–3 ms) on routines.
                if tier_name.startswith("subword_") and not trigram_tried and norm_unit != "object":
                    trigram_tried = True
                    rem = total_deadline - time.monotonic()
                    if rem > 0.3 and raw_toks:
                        tri_items = self._trigram_search_hits(
                            con, raw_toks, source=source,
                            limit=min(100, want_window * 2),
                            timeout_s=min(_FTS_TIER_TIMEOUT, rem),
                        )
                        if tri_items:
                            if not winning_tier:
                                winning_tier = "trigram"
                                winning_match = f"trigram:{' '.join(raw_toks[:2])}"
                            for it in tri_items:
                                _add_item(it)
                            if len(merged) >= min_sufficient:
                                break

                rem = total_deadline - time.monotonic()
                if rem <= 0.15:
                    timed_out = True
                    break

                scoped = text_search.scope_fts_match(base_expr, source_tag_val=src_tag_val)
                tier_rows: list[tuple] = []
                per_tbl_timeout = min(_FTS_TIER_TIMEOUT, rem / max(1, len(tables)))
                for tbl, uk in tables:
                    rows_t, hit_to = self._query_fts_table(
                        con, tbl, uk, scoped,
                        fetch_limit=fetch_limit,
                        sql_offset=0 if rerank else start_offset,
                        timeout_s=per_tbl_timeout,
                    )
                    if hit_to:
                        timed_out = True
                    tier_rows.extend(rows_t)

                if tier_rows:
                    if rerank:
                        tier_rows.sort(
                            key=lambda r: _fts_rerank_key_fast(
                                r, query_low=query_low, qsym=qsym, terms=terms
                            ),
                            reverse=True,
                        )
                    if not winning_tier:
                        winning_tier = tier_name
                        winning_match = scoped
                    fts_match_for_count = scoped
                    for r in tier_rows:
                        _add_item({
                            "title": r[0],
                            "unit": r[1],
                            "source": r[2],
                            "object": r[3],
                            "path": r[4],
                            "line": r[5],
                            "snippet": r[6],
                            "score": round(-float(r[7] or 0.0), 3),
                        })

            # If still empty and trigram wasn't tried yet (e.g. single short identifier with no subwords)
            if not merged and not trigram_tried and norm_unit != "object" and raw_toks:
                rem = total_deadline - time.monotonic()
                if rem > 0.2:
                    tri_items = self._trigram_search_hits(
                        con, raw_toks, source=source,
                        limit=min(100, want_window * 2),
                        timeout_s=min(_FTS_TIER_TIMEOUT, rem),
                    )
                    if tri_items:
                        winning_tier = "trigram"
                        winning_match = f"trigram:{' '.join(raw_toks[:2])}"
                        for it in tri_items:
                            _add_item(it)

            built_at_row = con.execute("SELECT value FROM meta WHERE key='built_at'").fetchone()
            built_at = built_at_row[0] if built_at_row else None

            if rerank:
                page = merged[start_offset: start_offset + lim]
            else:
                page = merged[:lim]

            total = len(merged)
            total_capped = False
            if fts_match_for_count and (len(merged) >= fetch_limit or not rerank):
                rem = total_deadline - time.monotonic()
                cnt, capped = self._count_fts_capped(
                    con, tables, fts_match_for_count, timeout_s=min(1.5, rem)
                )
                total = max(total, cnt)
                total_capped = capped

            idx_mtimes = self._lookup_file_mtimes(con, [it["path"] for it in page])
        except sqlite3.OperationalError as exc:
            return {"error": f"Ошибка запроса FTS: {exc}"}
        finally:
            if con is not None:
                con.close()

        results = []
        for it in page:
            abs_path = it.pop("_abs", None)
            if not abs_path:
                for s in self.ws.fts_sources:
                    cand = str(s.files_root / it["path"])
                    if cand in idx_mtimes:
                        abs_path = cand
                        break
            stale = _is_stale(abs_path, idx_mtimes.get(abs_path)) if abs_path else False
            row_out = {
                "title": it["title"],
                "unit": it["unit"],
                "source": it["source"],
                "object": it["object"],
                "path": it["path"],
                "line": it["line"],
                "snippet": it["snippet"],
                "score": it["score"],
                **({"stale": True} if stale else {}),
            }
            results.append(row_out)

        out: dict = {
            "query": query,
            "match": winning_match or (tiers[0][1] if tiers else ""),
            "match_tier": winning_tier or "none",
            "ready": True,
            "built_at": built_at,
            "total_matches": total,
            "match_count": len(results),
            "offset": start_offset,
            "truncated": total_capped or (start_offset + len(results) < total),
            "results": results,
        }
        if total_capped:
            out["total_matches_capped"] = True
        if timed_out:
            out["degraded"] = "fts_timeout"
            out["note"] = (
                "Достигнут лимит времени FTS-поиска; возвращены лучшие найденные результаты. "
                "Для точного поиска используйте полное имя метода, find_routine или search_code."
            )
        return out

    # -- symbols/calls: ответы SQL-выборкой вместо текстового скана -------------

    def has_symbols(self) -> bool:
        """Готов ли индекс символов (сборка завершена и таблица наполнена)."""
        if self._built_at() is None:
            return False
        try:
            con = _connect(self.path, readonly=True)
            try:
                return bool(con.execute("SELECT 1 FROM symbols LIMIT 1").fetchone())
            finally:
                con.close()
        except sqlite3.Error:
            return False

    def callers_of(self, names: list[str], *, max_per_name: int = 100,
                   kinds: set[str] | None = None,
                   source_names: set[str] | None = None,
                   hint: str = "") -> dict[str, list[dict]]:
        """Места вызова для набора имён — одной SQL-выборкой по индексу.

        Возвращает ВСЕ найденные вызовы (без обрезки по числу файлов-кандидатов, как в
        текстовом скане), поэтому счёт полон и воспроизводим. Каждая строка содержит путь,
        охватывающую рутину и точную строку вызова. Файлы, изменённые после индексации,
        помечаются `stale=true` — вызывающий может перепроверить их живым парсером."""
        out: dict[str, list[dict]] = {n: [] for n in names}
        if not names:
            return out
        try:
            con = _connect(self.path, readonly=True)
        except sqlite3.Error:
            return out
        try:
            wanted = {n.lower(): n for n in names}
            marks = ",".join("?" for _ in wanted)
            args: list = list(wanted)
            kind_sql = ""
            if kinds:
                # Сужение по видам делаем В SQL, а не сбросом на текстовый скан: иначе
                # фильтр kinds стоил секунды и вместе с индексом терял полный счёт.
                kind_sql = " AND (" + " OR ".join("s.object LIKE ?" for _ in kinds) + ")"
                args += [f"{k}.%" for k in sorted(kinds)]
            if source_names:
                # source тоже в SQL: фильтрация ПОСЛЕ выборки отсекала уже обрезанное окно —
                # запрос по одному расширению возвращал ноль строк при непустом счёте.
                kind_sql += " AND s.source IN (" + ",".join("?" for _ in source_names) + ")"
                args += sorted(source_names)
            if hint:
                # object_hint — то же самое: применённый ПОСЛЕ окна он давал 0 строк там, где
                # реальных тысячи (первое совпадение лежало за пределами первых 20).
                kind_sql += (" AND (c.qualifier_low = ?"
                             " OR (c.qualifier IS NULL AND s.object_low LIKE ?))")
                args += [hint.lower(), f"%{hint.lower()}%"]
            rows = con.execute(
                "SELECT c.method_low, s.path, s.source, s.object, s.module, s.name,"
                "       s.start_line, s.end_line, s.export, c.qualifier, c.line,"
                "       (SELECT mtime FROM files WHERE files.path = s.path) AS idx_mtime"
                f" FROM calls c JOIN symbols s ON s.id = c.caller_id"
                f" WHERE c.method_low IN ({marks}){kind_sql}"
                " ORDER BY s.object, s.name, c.line",
                args,
            ).fetchall()
        except sqlite3.Error:
            return out
        finally:
            if con is not None:
                con.close()
        for (method_low, path, source, obj, module, rt_name, start, end, export,
             qualifier, line, idx_mtime) in rows:
            target = wanted.get(method_low)
            # Отбрасываем только НЕквалифицированный самовызов (рекурсия/то же имя в модуле).
            # Квалифицированный вызов одноимённого метода — настоящее место вызова: в 1С это
            # штатная идиома «обработчик объекта делегирует одноимённому методу общего модуля»
            # (Процедура ОбработкаЗаполнения -> ОбщийМодуль.ОбработкаЗаполнения(...)).
            if target is None or (qualifier is None and rt_name.lower() == method_low):
                continue
            bucket = out[target]
            if len(bucket) >= max_per_name:
                continue
            try:
                stale = idx_mtime is not None and Path(path).stat().st_mtime != idx_mtime
            except OSError:
                stale = True
            _src_name, rel = self.ws.source_of_path(Path(path))
            bucket.append({
                "source": source, "path": rel, "object": obj, "module": module,
                "routine": rt_name, "routine_lines": [start, end], "export": bool(export),
                "qualifier": qualifier, "call_line": line or None,
                # `_abs` — служебное поле для склейки с живым разбором; вызывающий его снимает
                "_abs": path,
                **({"stale": True} if stale else {}),
            })
        return out

    def overrides(self) -> list[dict] | None:
        """Все override-аннотации расширений из индекса (None — индекса нет).

        Таблица symbols уже несёт override_mode/override_target, поэтому полный список берётся
        SQL-выборкой вместо текстового скана расширений с разбором (на УТ это 3+ с холодных)."""
        if not self.has_symbols():
            return None
        try:
            con = _connect(self.path, readonly=True)
            try:
                rows = con.execute(
                    "SELECT source, object, module, path, name, override_mode, override_target,"
                    "       start_line, end_line, directive,"
                    "       (SELECT mtime FROM files WHERE files.path = symbols.path) AS idx_mtime"
                    " FROM symbols"
                    " WHERE override_mode IS NOT NULL ORDER BY object, name, path"
                ).fetchall()
            finally:
                con.close()
        except sqlite3.Error:
            return None
        out: list[dict] = []
        for (source, obj, module, path, name, mode, target, start, end,
             directive, idx_mtime) in rows:
            _s, rel = self.ws.source_of_path(Path(path))
            out.append({"source": source, "object": obj, "module": module, "path": rel,
                        "routine": name, "mode": mode, "target": target,
                        "directive": directive, "lines": [start, end],
                        "_abs": path, "_stale": _is_stale(path, idx_mtime)})
        return out

    def declarations(
        self,
        name: str,
        *,
        exported_only: bool = False,
        substring: bool = False,
        source_names: set[str] | None = None,
        kind: str = "",
        object_name: str = "",
        object_hint: str = "",
        module_hint: str = "",
    ) -> list[dict] | None:
        """Где объявлена рутина с этим именем — из индекса (None, если индекса нет).

        Все фильтры (`source_names`, `kind`, `object_name`, `object_hint`, `module_hint`)
        уходят прямо в SQL (индексы `symbols_name`, `symbols_object`, `symbols_obj_name`),
        а `substring=True` при длине >=3 ускоряется через `symbol_trigrams` (1–3 мс)."""
        if not self.has_symbols():
            return None
        low = name.lower()
        try:
            con = _connect(self.path, readonly=True)
            _set_deadline(con, _SYM_TIMEOUT)
            try:
                use_tri = substring and len(low) >= 3
                tq = text_search.trigram_query(low) if use_tri else None
                if tq:
                    from_sql = " FROM symbol_trigrams t JOIN symbols s ON s.id = t.rowid"
                    where_parts = ["symbol_trigrams MATCH ?", "s.name_low LIKE ?"]
                    args: list = [tq, f"%{low}%"]
                else:
                    from_sql = " FROM symbols s"
                    if substring:
                        where_parts = ["s.name_low LIKE ?"]
                        args = [f"%{low}%"]
                    else:
                        where_parts = ["s.name_low = ?"]
                        args = [low]

                if exported_only:
                    where_parts.append("s.export = 1")
                if source_names:
                    marks = ",".join("?" for _ in source_names)
                    where_parts.append(f"s.source IN ({marks})")
                    args.extend(sorted(source_names))
                if kind and object_name:
                    where_parts.append("s.object_low = ?")
                    args.append(f"{kind}.{object_name}".lower())
                elif kind:
                    where_parts.append("s.object_low LIKE ?")
                    args.append(f"{kind.lower()}.%")
                if object_hint:
                    hl = object_hint.strip().lower()
                    where_parts.append("s.object_low LIKE ?")
                    args.append(f"%{hl}%")
                if module_hint:
                    where_parts.append("lower(s.module) = ?")
                    args.append(module_hint.strip().lower())

                sql = (
                    "SELECT s.source, s.object, s.module, s.path, s.name,"
                    "       s.start_line, s.end_line, s.export, s.directive,"
                    "       (SELECT mtime FROM files WHERE files.path = s.path)"
                    + from_sql
                    + " WHERE " + " AND ".join(where_parts)
                    + " ORDER BY s.export DESC,"
                    " CASE WHEN s.object LIKE 'CommonModule.%' THEN 0"
                    "      WHEN s.object LIKE 'Configuration%' THEN 1"
                    "      WHEN s.object LIKE 'Document.%' THEN 2"
                    "      WHEN s.object LIKE 'Catalog.%' THEN 3 ELSE 4 END,"
                    " s.object, s.module"
                )
                rows = con.execute(sql, args).fetchall()
            finally:
                con.set_progress_handler(None, 0)
                con.close()
        except sqlite3.Error:
            return None
        out: list[dict] = []
        for (source, obj, module, path, rt_name, start, end, export,
             directive, idx_mtime) in rows:
            _s, rel = self.ws.source_of_path(Path(path))
            out.append({"source": source, "object": obj, "module": module, "path": rel,
                        "name": rt_name, "lines": [start, end], "export": bool(export),
                        "directive": directive,
                        "_abs": path, "_stale": _is_stale(path, idx_mtime)})
        return out

    def suggest_similar_names(
        self,
        name: str,
        *,
        kind: str = "",
        object_name: str = "",
        object_hint: str = "",
        source_names: set[str] | None = None,
        limit: int = 5,
    ) -> list[str]:
        """Fast `did_you_mean` suggestions (<5 ms) via B-tree prefix shrinking & `symbol_trigrams`."""
        low = (name or "").strip().lower()
        if len(low) < 4 or not self.has_symbols():
            return []
        where_extra = ""
        extra_args: list = []
        if source_names:
            marks = ",".join("?" for _ in source_names)
            where_extra += f" AND s.source IN ({marks})"
            extra_args.extend(sorted(source_names))
        if kind and object_name:
            where_extra += " AND s.object_low = ?"
            extra_args.append(f"{kind}.{object_name}".lower())
        elif kind:
            where_extra += " AND s.object_low LIKE ?"
            extra_args.append(f"{kind.lower()}.%")
        if object_hint:
            where_extra += " AND s.object_low LIKE ?"
            extra_args.append(f"%{object_hint.strip().lower()}%")

        found: list[str] = []
        seen: set[str] = {low}
        try:
            con = _connect(self.path, readonly=True)
            _set_deadline(con, 2.0)
            try:
                # 1) Exact substring in trigrams (e.g. `ТоварыПоЗаказу` -> `ТекстЗапросаТоварыПоЗаказу`)
                tq = text_search.trigram_query(low)
                if tq:
                    for (rt_name,) in con.execute(
                        "SELECT DISTINCT s.name FROM symbol_trigrams t"
                        " JOIN symbols s ON s.id = t.rowid"
                        f" WHERE symbol_trigrams MATCH ? AND s.name_low LIKE ?{where_extra}"
                        " ORDER BY length(s.name_low) LIMIT ?",
                        [tq, f"%{low}%", *extra_args, limit],
                    ):
                        if rt_name.lower() not in seen:
                            seen.add(rt_name.lower())
                            found.append(rt_name)
                # 2) Progressive prefix shrinking on B-tree `symbols_name`
                #    (catches extra suffix/typo like `...КодовТНВЭДиВидаСтавки` -> `...КодовТНВЭД`)
                if len(found) < limit:
                    plen = len(low)
                    tried_lens: set[int] = set()
                    while plen >= 6 and len(found) < limit:
                        plen = max(6, int(plen * 0.78))
                        if plen in tried_lens:
                            break
                        tried_lens.add(plen)
                        pref = low[:plen]
                        hi = pref[:-1] + chr(ord(pref[-1]) + 1)
                        for (rt_name,) in con.execute(
                            "SELECT DISTINCT s.name FROM symbols s"
                            f" WHERE s.name_low >= ? AND s.name_low < ?{where_extra}"
                            " ORDER BY abs(length(s.name_low) - ?) LIMIT ?",
                            [pref, hi, *extra_args, len(low), limit],
                        ):
                            if rt_name.lower() not in seen:
                                seen.add(rt_name.lower())
                                found.append(rt_name)
                                if len(found) >= limit:
                                    break
                        if plen == 6:
                            break
            finally:
                con.set_progress_handler(None, 0)
                con.close()
        except sqlite3.Error:
            return found[:limit]
        return found[:limit]

    def call_totals(self, names: list[str], *, source_names: set[str] | None = None,
                    kinds: set[str] | None = None, hint: str = "") -> dict[str, dict]:
        """Полная статистика мест вызова: {имя: {rows, distinct_callers, by_object[...]}}.

        Считается по ВСЕМУ множеству одним запросом, а не по окну выдачи: сводка `by_object`,
        построенная из обрезанных строк, показывала распределение по 2% данных (первые объекты
        по алфавиту) — агент планировал по ней и получал неверную картину. Фильтры source/kinds
        учитываются здесь же, иначе счёт не соответствует отданным строкам."""
        out: dict[str, dict] = {}
        if not names or not self.has_symbols():
            return out
        try:
            con = _connect(self.path, readonly=True)
        except sqlite3.Error:
            return out
        try:
            wanted = {n.lower(): n for n in names}
            marks = ",".join("?" for _ in wanted)
            args: list = list(wanted)
            extra = ""
            if source_names:
                extra += " AND s.source IN (" + ",".join("?" for _ in source_names) + ")"
                args += sorted(source_names)
            if kinds:
                extra += " AND (" + " OR ".join("s.object LIKE ?" for _ in kinds) + ")"
                args += [f"{k}.%" for k in sorted(kinds)]
            if hint:
                extra += (" AND (c.qualifier_low = ?"
                          " OR (c.qualifier IS NULL AND s.object_low LIKE ?))")
                args += [hint.lower(), f"%{hint.lower()}%"]
            rows = con.execute(
                "SELECT c.method_low, s.object, count(*) AS rows_n,"
                "       count(DISTINCT s.id) AS callers_n"
                " FROM calls c JOIN symbols s ON s.id = c.caller_id"
                f" WHERE c.method_low IN ({marks})"
                " AND NOT (c.qualifier IS NULL AND s.name_low = c.method_low)"
                f"{extra} GROUP BY c.method_low, s.object ORDER BY rows_n DESC",
                args,
            ).fetchall()
        except sqlite3.Error:
            return out
        finally:
            if con is not None:
                con.close()
        for method_low, obj, rows_n, callers_n in rows:
            name = wanted.get(method_low)
            if name is None:
                continue
            acc = out.setdefault(name, {"rows": 0, "distinct_callers": 0, "by_object": []})
            acc["rows"] += rows_n
            acc["distinct_callers"] += callers_n
            acc["by_object"].append({"object": obj, "count": rows_n})
        return out

    def has_name(self, name: str) -> bool:
        """Знает ли индекс это имя вообще (как объявление или как вызываемый метод).

        Отличает «в индексе нет такого имени — возможно, добавили после сборки» от «имя есть,
        вызовов действительно ноль». Без этого различия правило «пустое подтверждаем сканом»
        заставляло 27% имён платить полный обход конфигурации (до 14 с) ради корректного нуля."""
        if not self.has_symbols():
            return False
        try:
            con = _connect(self.path, readonly=True)
            try:
                low = name.lower()
                if con.execute("SELECT 1 FROM symbols WHERE name_low=? LIMIT 1",
                               (low,)).fetchone():
                    return True
                return bool(con.execute("SELECT 1 FROM calls WHERE method_low=? LIMIT 1",
                                        (low,)).fetchone())
            finally:
                con.close()
        except sqlite3.Error:
            return False

    def call_counts(self, names: list[str]) -> dict[str, int]:
        """Сколько всего мест вызова у каждого имени (для summary-first ответа)."""
        if not names:
            return {}
        try:
            con = _connect(self.path, readonly=True)
        except sqlite3.Error:
            return {}
        try:
            wanted = {n.lower(): n for n in names}
            marks = ",".join("?" for _ in wanted)
            rows = con.execute(
                "SELECT c.method_low, count(*) FROM calls c JOIN symbols s ON s.id = c.caller_id"
                f" WHERE c.method_low IN ({marks})"
                " AND NOT (c.qualifier IS NULL AND s.name_low = c.method_low)"
                " GROUP BY c.method_low",
                list(wanted),
            ).fetchall()
        except sqlite3.Error:
            return {}
        finally:
            if con is not None:
                con.close()
        return {wanted[m]: n for m, n in rows if m in wanted}


def _fts_query(query: str) -> str:
    """Compatibility wrapper; shared with platform-help FTS in ``text_search``."""
    return text_search.fts_query(query)


def _fts_rerank_key_fast(
    row: tuple,
    *,
    query_low: str,
    qsym: text_search.QualifiedSymbol | None,
    terms: list[str],
) -> tuple:
    """Fast, body-free second-stage key over a BM25 candidate window.

    Row tuple: (display, unit, source, object, path, line, snip, rank,
                exact_name, title, tokens, documentation).
    Never reads or tokenizes 40KB `body` in Python.
    """
    display = str(row[0] or "")
    owner = str(row[3] or "")
    title_low = display.lower()
    owner_low = owner.lower()
    owner_short = owner_low.split(".", 1)[-1]
    full_names = {title_low, f"{owner_low}.{title_low}", f"{owner_short}.{title_low}"}
    exact_full = int(query_low in full_names)
    if not exact_full and qsym is not None:
        rt_match = qsym.routine.lower() == title_low
        obj_match = (
            not qsym.obj
            or qsym.obj.lower() in (owner_low, owner_short)
        )
        kind_match = not qsym.kind or owner_low.startswith(f"{qsym.kind.lower()}.")
        exact_full = int(rt_match and obj_match and kind_match)
    exact_title = int(
        (qsym.routine.lower() == title_low) if qsym is not None
        else (query_low.rsplit(".", 1)[-1] == title_low)
    )

    # Light columns only: exact_name (8), title (9), tokens (10), documentation (11).
    coverage = text_search.term_coverage(terms, row[8], row[9], row[10], row[11])
    documentation_hits = text_search.term_coverage(terms, row[11])
    title_hits = text_search.term_coverage(terms, row[8], row[9])
    bm25_score = -float(row[7] or 0.0)  # SQLite: lower rank is better.
    return exact_full, exact_title, coverage, documentation_hits, title_hits, bm25_score


def _fts_rerank_key(row: tuple, query: str) -> tuple:
    """Compatibility wrapper for direct unit tests."""
    return _fts_rerank_key_fast(
        row,
        query_low=query.strip().lower(),
        qsym=text_search.parse_qualified_symbol(query),
        terms=text_search.query_terms(query),
    )


# Per-workspace index cache (keyed by root; the Workspace object may be re-created).
_INDEXES: dict[str, FtsIndex] = {}


def index_for(ws: Workspace) -> FtsIndex:
    key = str(ws.root).lower()
    idx = _INDEXES.get(key)
    if idx is None or idx.ws is not ws:
        idx = FtsIndex(ws)
        _INDEXES[key] = idx
    return idx


def format_build_report(res: dict) -> str:
    """Отчёт о сборке одной строкой — общий для `--build-fts`, кнопки админки и догона в синке.

    У build() есть ШТАТНЫЕ ранние ветки без счётчиков: сборку уже ведёт фоновый прогрев (он
    стартует при загрузке воркспейса) или вовсе другой процесс (общий каталог ~/.onec-lite/fts).
    Вызывающие читали счётчики по индексу и проверяли только "error" — поэтому на самой большой
    рабочей копии (bp-hr) `serve-lite --build-fts --check` падал с KeyError: 'files_added' при
    УСПЕШНО собранном индексе: обслуживающий скрипт записал отказ, а индекс через шесть минут
    был готов. Формат живёт здесь, чтобы ветку статусов нельзя было забыть в каждом вызывающем
    по отдельности, а счётчики читаются через .get(): даже в обычной сборке `units`/`files`
    подмешиваются из status(), а тот имеет свои ранние возвраты (БД занята, схема устарела)."""
    if err := res.get("error"):
        return str(err)
    status = res.get("status")
    if status == "built_by_background":
        return (f"{res.get('note') or 'Сборку завершил фоновый прогрев.'} "
                f"Юнитов {res.get('units', '?')}, файлов {res.get('files', '?')}.")
    if status:
        # Любой другой статус (сейчас это две ветки "building") — не отказ: индекс строится,
        # просто не нами. Печатаем пояснение автора ветки, а не выдуманные нули.
        return str(res.get("note") or f"Сборка не выполнялась (status={status}).")
    return (f"+{res.get('files_added', 0)} файлов, ~{res.get('files_updated', 0)} обновлено, "
            f"-{res.get('files_removed', 0)}; юнитов записано {res.get('units_written', 0)} "
            f"за {res.get('seconds', '?')} с (всего {res.get('units')})")
