"""Shared lexical-query helpers, qualified-symbol parsing, and tiered FTS5 query planning.

The lite server deliberately has no morphological/ML dependency. These helpers keep
Russian query normalisation, 1C qualified-name parsing, and tiered FTS5 query building
identical across working-copy search (`fts.py`), declaration lookup (`code_intel.py`),
routine resolution (`server.py`), and platform help (`platform_help.py`).
"""

from __future__ import annotations

import hashlib
import re
from dataclasses import dataclass

from ..chunking import search_tokens

_CYR = re.compile(r"[а-яё]", re.IGNORECASE)
_DIGIT = re.compile(r"[0-9]")
_ALNUM = re.compile(r"[0-9A-Za-zА-Яа-яЁё]")
_RAW_IDENT = re.compile(r"[0-9A-Za-zА-Яа-яЁё_]+")
_CAMEL_SPLIT = re.compile(
    r"(?<=[a-zа-яё0-9])(?=[A-ZА-ЯЁ])|(?<=[A-ZА-ЯЁ])(?=[A-ZА-ЯЁ][a-zа-яё])"
)

# Only words which carry virtually no retrieval intent are removed. Domain words such as
# «объект», «значение», «форма» and negation «не» deliberately stay in AND queries.
_STOPWORDS = frozenset({
    "а", "без", "бы", "в", "во", "где", "для", "до", "за", "и", "из", "или", "как", "к", "ко",
    "на", "над", "но", "о", "об", "от", "по", "под", "при", "про", "с", "со", "у", "чтобы",
    "это", "этот", "эта", "эти",
})

# High-frequency 1C boilerplate words excluded ONLY in wide OR fallback tiers when rarer
# discriminators are present, preventing 100k+ posting-list explosions on UT/BUH/ERP.
_OR_NOISE_WORDS = frozenset({
    "получить", "получение", "установить", "запрос", "запроса", "данные", "данных",
    "объект", "объекта", "результат", "параметры", "параметр", "значение", "значения",
    "строка", "строки", "таблица", "список", "структура", "массив", "элемент",
    "документ", "документа", "справочник", "процедура", "функция", "метод",
    "выполнить", "создать", "заполнить", "заполнение", "проверить", "проверка",
    "обработка", "изменение", "записать", "запись", "общий", "модуль", "форма", "формы",
})

# RU/EN metadata kind names -> canonical English kind used in `symbols.object` / `units_*`.
KIND_ALIASES: dict[str, str] = {
    "catalog": "Catalog",
    "справочник": "Catalog",
    "справочники": "Catalog",
    "document": "Document",
    "документ": "Document",
    "документы": "Document",
    "commonmodule": "CommonModule",
    "общиймодуль": "CommonModule",
    "общиемодули": "CommonModule",
    "dataprocessor": "DataProcessor",
    "обработка": "DataProcessor",
    "обработки": "DataProcessor",
    "report": "Report",
    "отчет": "Report",
    "отчёт": "Report",
    "отчеты": "Report",
    "отчёты": "Report",
    "informationregister": "InformationRegister",
    "регистрсведений": "InformationRegister",
    "регистрысведений": "InformationRegister",
    "accumulationregister": "AccumulationRegister",
    "регистрнакопления": "AccumulationRegister",
    "регистрынакопления": "AccumulationRegister",
    "accountingregister": "AccountingRegister",
    "регистрбухгалтерии": "AccountingRegister",
    "регистрыбухгалтерии": "AccountingRegister",
    "calculationregister": "CalculationRegister",
    "регистррасчета": "CalculationRegister",
    "регистррасчёта": "CalculationRegister",
    "chartofcharacteristictypes": "ChartOfCharacteristicTypes",
    "планвидовхарактеристик": "ChartOfCharacteristicTypes",
    "chartofaccounts": "ChartOfAccounts",
    "плансчетов": "ChartOfAccounts",
    "chartofcalculationtypes": "ChartOfCalculationTypes",
    "планвидоврасчета": "ChartOfCalculationTypes",
    "планвидоврасчёта": "ChartOfCalculationTypes",
    "exchangeplan": "ExchangePlan",
    "планобмена": "ExchangePlan",
    "businessprocess": "BusinessProcess",
    "бизнеспроцесс": "BusinessProcess",
    "task": "Task",
    "задача": "Task",
    "commonform": "CommonForm",
    "общаяформа": "CommonForm",
    "enum": "Enum",
    "перечисление": "Enum",
    "constant": "Constant",
    "константа": "Constant",
    "documentjournal": "DocumentJournal",
    "журналдокументов": "DocumentJournal",
    "eventsubscription": "EventSubscription",
    "подписканасобытие": "EventSubscription",
    "scheduledjob": "ScheduledJob",
    "регламентноезадание": "ScheduledJob",
    "httpservice": "HTTPService",
    "httpсервис": "HTTPService",
    "webservice": "WebService",
    "вебсервис": "WebService",
    "configuration": "Configuration",
    "конфигурация": "Configuration",
}

_MODULE_HINTS: dict[str, str] = {
    "module": "Module",
    "модуль": "Module",
    "object": "ObjectModule",
    "objectmodule": "ObjectModule",
    "модульобъекта": "ObjectModule",
    "manager": "ManagerModule",
    "managermodule": "ManagerModule",
    "модульменеджера": "ManagerModule",
    "recordset": "RecordSetModule",
    "recordsetmodule": "RecordSetModule",
    "модульнаборазаписей": "RecordSetModule",
    "value": "ValueManagerModule",
    "valuemanagermodule": "ValueManagerModule",
    "command": "CommandModule",
    "commandmodule": "CommandModule",
    "модулькоманды": "CommandModule",
    "managedapplicationmodule": "ManagedApplicationModule",
    "модульуправляемогоприложения": "ManagedApplicationModule",
    "ordinaryapplicationmodule": "OrdinaryApplicationModule",
    "sessionmodule": "SessionModule",
    "модульсеанса": "SessionModule",
    "externalconnectionmodule": "ExternalConnectionModule",
}

_FORM_PREFIXES = ("форма", "form")


@dataclass(frozen=True)
class QualifiedSymbol:
    """Parsed 1C symbol query: `Method`, `Owner.Method`, `Kind.Owner.Method`,
    `Owner.ManagerModule.Method`, `Owner.ФормаДокумента.Method`, etc."""

    kind: str       # Canonical EN kind (e.g. 'Document') or ''
    obj: str        # Metadata object name (e.g. 'ПриобретениеТоваровУслуг') or ''
    module: str     # Canonical module stem or 'Form:<Name>' or ''
    routine: str    # Routine/method name (never empty)
    raw: str        # Original stripped input

    @property
    def qualified(self) -> bool:
        return bool(self.kind or self.obj or self.module)

    @property
    def object_fqn(self) -> str:
        return f"{self.kind}.{self.obj}" if (self.kind and self.obj) else ""


def source_tag(source_name: str) -> str:
    """Deterministic ASCII FTS5 filter token matching Rust `onec_core::tokens::source_tag`."""
    digest = hashlib.sha1(source_name.lower().encode("utf-8")).hexdigest()[:12]
    return f"src_{digest}"


def normalize_module_name(module: str) -> str:
    """Normalize RU/EN module aliases and form prefixes (`Форма.Имя` / `Form.Имя` -> `Form:Имя`)."""
    raw = (module or "").strip()
    if not raw:
        return ""
    low = raw.lower()
    if low in _MODULE_HINTS:
        return _MODULE_HINTS[low]
    for sep in (":", "."):
        if sep in raw:
            head, _, tail = raw.partition(sep)
            if head.lower() in _FORM_PREFIXES and tail.strip():
                return f"Form:{tail.strip()}"
    return raw


def _is_valid_ident(part: str) -> bool:
    return bool(part) and bool(_RAW_IDENT.fullmatch(part)) and bool(_ALNUM.search(part))


def parse_qualified_symbol(query: str) -> QualifiedSymbol | None:
    """Parse a single-expression 1C method reference (no whitespace).

    Returns ``None`` for multi-word queries or non-identifier text.
    """
    q = (query or "").strip().rstrip("()")
    if not q or any(ch.isspace() for ch in q):
        return None
    # Allow `Form:<Name>` segment inside dotted path (`Obj.Form:ФормаДокумента.Метод`).
    parts = [p for p in q.split(".") if p]
    if not parts or len(parts) > 5:
        return None
    for p in parts:
        check = p.split(":", 1)[1] if ":" in p and p.split(":", 1)[0].lower() in _FORM_PREFIXES else p
        if not _is_valid_ident(check):
            return None

    if len(parts) == 1:
        return QualifiedSymbol(kind="", obj="", module="", routine=parts[0], raw=q)

    routine = parts[-1]
    prefix = parts[:-1]

    kind = ""
    if prefix and prefix[0].lower() in KIND_ALIASES:
        kind = KIND_ALIASES[prefix[0].lower()]
        prefix = prefix[1:]

    obj = ""
    module = ""
    if prefix:
        # Check if remaining prefix ends with module / form hint.
        if len(prefix) >= 2 and prefix[-2].lower() in _FORM_PREFIXES:
            module = f"Form:{prefix[-1]}"
            prefix = prefix[:-2]
        elif ":" in prefix[-1] and prefix[-1].split(":", 1)[0].lower() in _FORM_PREFIXES:
            module = f"Form:{prefix[-1].split(':', 1)[1]}"
            prefix = prefix[:-1]
        elif prefix[-1].lower() in _MODULE_HINTS:
            module = _MODULE_HINTS[prefix[-1].lower()]
            prefix = prefix[:-1]
        elif len(prefix) >= 2 and prefix[-1].lower().startswith("форма"):
            module = f"Form:{prefix[-1]}"
            prefix = prefix[:-1]

    if len(prefix) == 1:
        obj = prefix[0]
    elif len(prefix) > 1:
        return None

    # `Document.ПриобретениеТоваровУслуг` (Kind.Name without Method) is an object FQN, not a routine,
    # except `Configuration.<Method>` / `Configuration.<Module>.<Method>`.
    if kind and kind != "Configuration" and not obj:
        return None
    if not (obj or kind or module):
        return None
    return QualifiedSymbol(kind=kind, obj=obj, module=module, routine=routine, raw=q)


def is_identifier_like(raw_token: str) -> bool:
    """True for 1C code identifiers (underscore, CamelCase, or alnum codes like `ТОРГ16`)."""
    if "_" in raw_token:
        return True
    if _DIGIT.search(raw_token) and re.search(r"[A-Za-zА-Яа-яЁё]", raw_token):
        return True
    has_lower = any(c.islower() for c in raw_token)
    has_upper_inner = any(c.isupper() for c in raw_token[1:])
    return has_lower and has_upper_inner


def _should_prefix(raw_token: str) -> bool:
    """Conservative Russian stem-prefix eligibility: >=6 Cyrillic chars, no digits, not ALL-CAPS."""
    if len(raw_token) < 6 or not _CYR.search(raw_token) or _DIGIT.search(raw_token):
        return False
    letters = [c for c in raw_token if c.isalpha()]
    if letters and all(c.isupper() for c in letters):
        return False
    return True


def _quote_fts_term(term: str) -> str:
    safe = term.replace('"', " ").strip()
    return f'"{safe}"' if safe else ""


def _fts_atom(raw_token: str, *, allow_prefix: bool) -> str:
    low = raw_token.lower().replace('"', " ").strip()
    if not low:
        return ""
    if allow_prefix and _should_prefix(raw_token):
        stem = low[:-2]
        if stem and not stem.endswith("_"):
            return f'("{low}" OR "{stem}"*)'
    return f'"{low}"'


def raw_query_tokens(query: str, *, drop_stopwords: bool = True) -> list[str]:
    """Extract raw whitespace/punctuation-separated tokens preserving `_` and original case."""
    out: list[str] = []
    seen: set[str] = set()
    for m in _RAW_IDENT.finditer(query or ""):
        tok = m.group(0)
        if not _ALNUM.search(tok):
            continue
        low = tok.lower()
        if drop_stopwords and low in _STOPWORDS:
            continue
        if low in seen:
            continue
        seen.add(low)
        out.append(tok)
    return out


def query_terms(query: str, *, drop_stopwords: bool = True) -> list[str]:
    """Tokenise a user query like identifiers are tokenised at index time.

    The original identifier and its sub-words are retained by ``search_tokens``.
    Duplicates are removed case-insensitively while preserving order.
    """
    out: list[str] = []
    seen: set[str] = set()
    for token in search_tokens(query).split():
        low = token.lower()
        if not low or (drop_stopwords and low in _STOPWORDS) or low in seen:
            continue
        seen.add(low)
        out.append(low)
    return out


def fts_query(query: str) -> str:
    """Legacy/compat FTS5 OR query builder (kept for direct callers & platform-help fallback).

    Russian words of six or more characters get a conservative prefix alternative, matching
    common case/number endings without a stemmer (``значению`` -> ``значен*``).
    """
    terms = query_terms(query)
    if not terms:  # A query made only of stop words is still searchable, not silently empty.
        terms = query_terms(query, drop_stopwords=False)
    parts: list[str] = []
    for term in terms:
        safe = term.replace('"', " ").strip()
        if not safe:
            continue
        if _CYR.search(safe) and len(safe) >= 6 and not _DIGIT.search(safe):
            parts.append(f'("{safe}" OR "{safe[:-2]}"*)')
        else:
            parts.append(f'"{safe}"')
    return " OR ".join(parts)


def build_tiered_queries(query: str) -> list[tuple[str, str]]:
    """Build an ordered cascade of FTS5 MATCH expressions from strictest to broadest.

    Tiers avoid OR-explosions on common 1C words (`получить*`, `запро*`, `цена`, `без`):
      1. ``exact_and``: exact whole tokens (with `_` and CamelCase intact, no `*`).
      2. ``segment_and``: underscore segments AND (e.g. `ДИТ_ЦенаБезДоставки` -> `дит AND ценабездоставки`).
      3. ``prefix_and``: whole tokens AND with safe Russian prefix fallback.
      4. ``raw_or``: whole tokens OR (NO CamelCase sub-word explosion; drops 1C boilerplate noise).
      5. ``subword_and``: CamelCase/underscore sub-words AND (excluding unfound super-tokens).
      6. ``subword_or``: top-3 most specific sub-words OR (last resort, bounded by deadline).
    """
    qsym = parse_qualified_symbol(query)
    if qsym and qsym.qualified:
        # Map RU kind away or rely on canonical object + routine tokens so RU "Документ" never misses.
        raws = [p for p in (qsym.obj, qsym.routine) if p]
    else:
        raws = raw_query_tokens(query, drop_stopwords=True)
        if not raws:
            raws = raw_query_tokens(query, drop_stopwords=False)
    if not raws:
        return []

    tiers: list[tuple[str, str]] = []
    seen_expr: set[str] = set()

    def _push(name: str, expr: str) -> None:
        if expr and expr not in seen_expr:
            seen_expr.add(expr)
            tiers.append((name, expr))

    # Tier 1: exact whole tokens AND (preserves `_` and full CamelCase method names).
    exact_atoms = [_fts_atom(t, allow_prefix=False) for t in raws]
    exact_atoms = [a for a in exact_atoms if a]
    _push("exact_and", " AND ".join(exact_atoms))

    # Tier 1b: if any token has `_`, try its underscore segments via AND (so `ДИТ_Метод` matches
    # both `ДИТ_Метод` and files referencing `ДИТ` + `Метод`, and works even on split content).
    if any("_" in t for t in raws):
        segs: list[str] = []
        seg_seen: set[str] = set()
        for t in raws:
            for part in (t.split("_") if "_" in t else [t]):
                low = part.lower()
                if part and _ALNUM.search(part) and low not in _STOPWORDS and low not in seg_seen:
                    seg_seen.add(low)
                    segs.append(part)
        if segs:
            seg_atoms = [_fts_atom(s, allow_prefix=False) for s in segs]
            _push("segment_and", " AND ".join(a for a in seg_atoms if a))

    # Tier 2: whole tokens AND with safe Russian prefix fallback.
    pref_atoms = [_fts_atom(t, allow_prefix=True) for t in raws]
    pref_atoms = [a for a in pref_atoms if a]
    _push("prefix_and", " AND ".join(pref_atoms))

    # Tier 3: whole tokens OR (NO CamelCase sub-word explosion!), filtering 1C boilerplate noise
    # when at least one specific/rare term is present.
    if len(raws) >= 2:
        non_noise = [t for t in raws if t.lower() not in _OR_NOISE_WORDS]
        or_src = non_noise if non_noise else raws
        or_atoms = [
            _fts_atom(t, allow_prefix=not is_identifier_like(t))
            for t in or_src
        ]
        or_atoms = [a for a in or_atoms if a]
        if len(or_atoms) >= 2:
            _push("raw_or", " OR ".join(or_atoms))
        elif len(or_atoms) == 1:
            _push("raw_or", or_atoms[0])

    # Tier 4 & 5: sub-word fallback EXCLUDING the unfound raw super-tokens themselves.
    raw_lows = {t.lower() for t in raws}
    subwords: list[str] = []
    sub_seen: set[str] = set()
    for t in raws:
        parts = t.split("_") if "_" in t else [t]
        for p in parts:
            if not p or not _ALNUM.search(p):
                continue
            for sub in _CAMEL_SPLIT.sub(" ", p).split():
                low = sub.lower()
                if (
                    len(sub) >= 3
                    and low not in raw_lows
                    and low not in _STOPWORDS
                    and low not in sub_seen
                ):
                    sub_seen.add(low)
                    subwords.append(sub)
            # Also include non-trivial `_` segment if it wasn't in raw_lows
            p_low = p.lower()
            if (
                len(p) >= 4
                and p_low not in raw_lows
                and p_low not in _STOPWORDS
                and p_low not in sub_seen
            ):
                sub_seen.add(p_low)
                subwords.append(p)

    if subwords:
        specific = [s for s in subwords if s.lower() not in _OR_NOISE_WORDS]
        pool = specific if specific else subwords
        # Pick up to 4 longest/most discriminating sub-words for AND.
        top_and = sorted(pool, key=lambda s: (-len(s), s.lower()))[:4]
        sub_and_atoms = [_fts_atom(s, allow_prefix=True) for s in top_and]
        _push("subword_and", " AND ".join(a for a in sub_and_atoms if a))

        # Last-resort OR over up to 3 longest non-noise sub-words (>=5 chars).
        top_or = [s for s in sorted(pool, key=lambda s: (-len(s), s.lower())) if len(s) >= 5][:3]
        if top_or:
            sub_or_atoms = [_fts_atom(s, allow_prefix=True) for s in top_or]
            _push("subword_or", " OR ".join(a for a in sub_or_atoms if a))

    return tiers


def trigram_query(needle: str) -> str | None:
    """Format a safe SQLite FTS5 trigram substring query (`>=3` characters)."""
    cleaned = (needle or "").strip().replace('"', " ").strip()
    if len(cleaned) < 3:
        return None
    return f'"{cleaned}"'


def scope_fts_match(match_expr: str, *, source_tag_val: str = "") -> str:
    """Wrap an FTS5 MATCH expression with an optional zero-weight `source_tag` filter."""
    if not source_tag_val:
        return match_expr
    return f"source_tag : {source_tag_val} AND ({match_expr})"


def term_coverage(terms: list[str], *texts: str | None) -> int:
    """How many query terms occur in the candidate, with the same Russian-prefix fallback."""
    if not terms:
        return 0
    candidate = {t.lower() for t in search_tokens(*texts).split()}
    covered = 0
    for term in terms:
        if term in candidate:
            covered += 1
            continue
        if _CYR.search(term) and len(term) >= 6 and not _DIGIT.search(term):
            prefix = term[:-2]
            if any(word.startswith(prefix) for word in candidate):
                covered += 1
    return covered
