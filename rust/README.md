# Rust core for `onec-vecgraph` / `onec-lite`

Cargo workspace containing the native Rust accelerator for 1C:Enterprise parsing and SQLite FTS5 + call-graph indexing:

- `crates/onec-core` — pure-Rust library (zero Python dependencies):
  - `bsl`: single-pass byte-level comment/string stripper + zero-regex BSL routine & call-site parser (1:1 parity with `src/onec_vecgraph/bsl/parser.py`).
  - `tokens`: CamelCase / Cyrillic sub-word tokenizer (`search_tokens`).
  - `configurator` & `edt`: `quick-xml` parsers for 1C Configurator XML dumps and 1C:EDT `.mdo`/`.form` projects, including `Rights.xml` / `Rights.rights` (with RLS conditions and templates), `Predefined.xml`, `ConfigDumpInfo.xml`, and managed forms.
  - `walk` & `indexer`: multi-threaded (`rayon`) file discovery + BSL/XML extraction + batched `rusqlite` writer producing exact schema v9 SQLite FTS5 + `symbols`/`calls` databases.
- `crates/onec-py` — thin `PyO3` (`abi3-py312`) extension exposing `onec_vecgraph_rust`.
- `crates/onec-indexer` — standalone native CLI (`onec-indexer.exe`) built on `onec-core` with no Python dependency at runtime.

## Building on Windows

With `rustup` (`stable-x86_64-pc-windows-gnu` + portable `w64devkit` MinGW GCC for compiling bundled `sqlite3.c`, or MSVC Build Tools) and `maturin`:

```powershell
# Build & install PyO3 module into .venv + build rust/target/release/onec-indexer.exe
# For Windows GNU with portable MinGW/w64devkit, pass -MingwBin "C:\path\to\mingw\bin" (or set MINGW_BIN)
.\scripts\build_rust.ps1

# Build a distributable abi3 wheel into dist/
.\scripts\build_rust.ps1 -BuildWheel
```

## Runtime fallback & killswitch

`src/onec_vecgraph/_native.py` loads `onec_vecgraph_rust` automatically when installed and falls back transparently to pure Python otherwise.

To force pure-Python mode (for A/B benchmarks or differential tests):

```powershell
$env:ONEC_RUST = "0"
```

## Standalone CLI (`onec-indexer.exe`)

```powershell
# Build or incrementally update the onec-lite schema v9 SQLite FTS5 DB
.\rust\target\release\onec-indexer.exe index path\to\your\config --json

# Run an isolated temp-DB benchmark
.\rust\target\release\onec-indexer.exe bench path\to\your\config

# Parse a single BSL file
.\rust\target\release\onec-indexer.exe parse-bsl path\to\Module.bsl --json
```
