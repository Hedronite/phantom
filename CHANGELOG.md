# Changelog

All notable changes to the Phantom workspace are documented in this file.

## [0.2.0] — 2026-12-07

Second published release. Extractor **20**, store schema **6**, envelope **schema 1**, nineteen commands.

### Added

- **TOPS seams (W19):** `fract order --diff` gives deterministic advisory ordering for the work-tree diff: fail-closed on a stale index, a manifest-only change or unindexed edits, with `advisory_only`, `tests_are: lower_bound` and `mutants: not_selected` locked in the reply; Go rows carry `import_path`, Rust rows `target_kind`.
- **TOPS seams (W19):** `fract facts` returns the index as SQL-capped facts (`summary`, `items`, `imports`, `calls`, `import-edges`) over store schema 6, read with `ORDER BY` then `LIMIT` and a one-row truncation probe, with `LIKE` wildcards escaped so a `--path` prefix matches `PREFIX` or `PREFIX/...` only.
- **TypeScript (W19):** caller placement for arrow, function-expression, field and `export default` initializers, and tsconfig resolution confined to the repo: a leaf or parent-directory symlink cannot escape it.
- **Skill (W21):** `where --limit N` and `show --limit N`, sliced in the skill because `find` has no such flag, with `total` kept whole and `truncated` honest on an ambiguous candidate list that falls short of `total` and on a capped `members` list.
- **Docs (W21):** the README repository pointer and `SKILL.md` carry the `--limit` advice and the W20 rules: a name is a symbol and never a file path, TypeScript import and barrel re-export questions go to `where`/`callers`/`impact` first, plain `cochange FILE` counts every tracked file against `cochange --rust FILE` on indexed source, and a miss is never a reason to inspect the shim or run `index`.
- **Gate:** `crates/phantom-fractal-lang-ts/rust-tops.yaml` (library-core) and its `RUST-TOPS.md` row, so the TypeScript crate is measured by the same coverage, CRAP and mutation thresholds as the others.

### Changed

- **TypeScript scan order:** the extractor visits a tree in source order. It previously pushed children in source order onto a LIFO stack, so siblings were reversed and a function body was visited before its parameters.
- **TypeScript type hints:** the scan keeps a lexical `ScopeTypes` stack, so a lower-case receiver takes its hint from the nearest binding: a single class annotation (`v: Svc`), or a direct `new Foo()` initializer. A utility wrapper, a primitive, a union, an intersection, an indexed access, a reassignment or a destructuring binds nothing, and an annotation is read before an initializer, so `let x: any = new Foo()` binds nothing.
- **TypeScript dispatch:** `typed-method` resolves the hinted class through the call's own module and its imports, and only that module's methods are candidates. A same-named class the call can neither see nor import no longer becomes an edge.
- **Dynamic calls:** one whole-identifier predicate bans `eval` and `Function` at both the scan and the resolve layer, so `evaluate()`, `revalidate()`, `myEval()`, `parseFunction()` and `getFunctionName()` are ordinary calls while every spelling of `eval`, `Function`, `new Function`, `(0, eval)` and `Function.prototype.call` stays fail-closed.
- **Dependencies:** `serde_json` 1.0.157, past RUSTSEC-2026-0649 and RUSTSEC-2026-0650.

### Packaging

- Ten workspace crates published at `0.2.0`; `lapis-graph` stays at its exact `=0.1.0` pin.
- `EXTRACTOR_VERSION` is 20. Every index written by 19 or earlier is refused with `no_index` until it is rebuilt; run `index` again.

## [0.1.0] — 2026-12-04

First published release of the Phantom code-graph engine on crates.io.

### Added

- **Languages:** Rust, Go, and TypeScript indexing and call-graph resolution (Tree-sitter extractors; extractor **17**, store schema **6**).
- **CLI:** `phantom-fractal` and `fract` — index, status, find, show, impact, diff-impact, graph, rank, map, cochange, watch, path, registry, doctor, and related commands with JSON envelope **schema 1**.
- **MCP:** `fract mcp` stdio server with tool schemas for agent harnesses.
- **Analysis:** Impact with completeness reasons, co-change mining (read-only git), freshness and watch helpers.

### Security & operations

- Inert engine: **zero network** during index and query; data stays under Phantom's data directory, not in the repository tree.

### Packaging

- Ten workspace crates published at `0.1.0` (`phantom-fractal`, `phantom-fractal-extract`, `phantom-fractal-store`, language packs, `phantom-fractal-analyze`, `phantom-fractal-git`, `phantom-fractal-lang`, `phantom-fractal-proto`).

[0.2.0]: https://github.com/Hedronite/phantom/releases/tag/v0.2.0
[0.1.0]: https://github.com/Hedronite/phantom/releases/tag/v0.1.0