# Changelog

All notable changes to the Phantom workspace are documented in this file.

## [0.3.0] — 2026-12-13

Third published release. Extractor **22**, store schema **6**, envelope **schema 1**, twenty-two commands, fourteen read-only MCP tools and twenty with `--allow-edit`.

### Added

- **Spans (W22):** every indexed `Item` and `Method` carries its exact byte span, so `show` slices a symbol from its file and an edit rewrites exactly one. `EXTRACTOR_VERSION` moves to 22 while store `SCHEMA_VERSION` stays 6.
- **Cycles (W22):** `fract cycles` runs an iterative Tarjan SCC over the import or the call graph (`--kind imports|calls`), skips test code with `--exclude-tests` and drops edges below `--min-confidence`. It is read-only, and the MCP `cycles` tool is read-only too.
- **Checkpoints and span edits (W22):** `fract edit replace|insert-after|delete|batch` writes under the `WriterLock` after a crash-safe checkpoint under `<data>/repos/<key>/checkpoints/<id>/` (directory `0700`, files `0600`), and `fract checkpoint list|show|rollback|prune` manages those snapshots. `fract mcp --allow-edit` adds the six writing tools, for twenty in all; the other fourteen never write.
- **Rename (W22):** `fract edit rename <SYMBOL> <NEW_NAME> [--apply] [--include-text] [--min-confidence 0.8] [--allow-visibility-change] [--reindex]` previews a rename before it writes: the definition token inside the symbol's stored span, every resolved call site at or above `--min-confidence`, and every `use`/`import`/`export` specifier are high sites; a comment, a macro argument, a TypeScript shorthand property or a dynamic-import string is a `text_match` low site, written only with `--include-text`. `completeness.reasons` names `dynamic_call`, `macro_arg`, `typescript_dynamic_import`, `unapplied_text_match_sites`, `unparsed_file`, `unverified_ast_ref` and `value_reference`, so an inexact answer says why. A Go leading-case change needs `--allow-visibility-change`; a keyword in any target language, a no-op, and a same-file collision are refused. `--apply` writes one checkpoint under the writer lock, and `--reindex` rescues a stale index or refreshes the tree after the write. The MCP `rename_symbol` tool is listed only under `--allow-edit` and previews unless `apply` is true.
- **Impact:** `intra_repo_exact` beside `exact` in `impact`, `impact --diff` and the MCP `impact` and `diff_impact` replies: true when no reason but `external_users_possible` applies, so every user inside the indexed tree is seen. `exact` and the envelope (`schema` 1) are unchanged.

### Changed

- **TypeScript dynamic calls:** the extractor files `eval`, `new Function`, and a non-literal `import()` or `require()` under `__ts_dynamic_global__`, which still marks every TypeScript target, and a computed member call (`obj[k]()`, `a?.[k]()`) under `__ts_dynamic_computed__`, which marks only methods, classes, and functions a module object (`import * as ns`, a literal `import()` or `require()`, a side-effect import, `export *`) can carry through the re-exports of the file it names. An import that resolved to no indexed file carries every function. A static optional call `a?.b()` is an ordinary method call named `b`.
- **TypeScript value references:** a module-level name read as a value, such as `m` in `{ m }`, `{ fn: m }`, `[m]`, `const f = m`, `x = m`, `run(m)`, `m.call(...)` or a default export, is a `value_ref`, so a function stored in a dispatch table or passed as a callback is never `exact`.
- **Non-callable targets:** a target of any kind but a function, a method, a class or a module (a `const`, `var`, type alias, interface, enum, struct or trait; a module is a container whose members are walked on their own) always carries `value_reference`, counted when value references name it and null otherwise, since the call graph holds calls, not reads.
- `EXTRACTOR_VERSION` is 22. Every index written by 21 or earlier is refused with `no_index` until it is rebuilt; run `index` again.

### Packaging

- Ten workspace crates at `0.3.0`; `lapis-graph` stays at its exact `=0.1.0` pin and the release adds no dependency.
- `README.md` and `docs/reference.md` carry `v0.3.0`, extractor **22**, twenty-two commands and the fourteen default / twenty `--allow-edit` MCP tool counts. The README repository pointer stays inside its 1,500-character cap and `SKILL.md` inside its 8,192-byte cap, both unchanged.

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

[0.3.0]: https://github.com/Hedronite/phantom/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/Hedronite/phantom/releases/tag/v0.2.0
[0.1.0]: https://github.com/Hedronite/phantom/releases/tag/v0.1.0