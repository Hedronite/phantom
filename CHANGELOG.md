# Changelog

All notable changes to the Phantom workspace are documented in this file.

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

[0.1.0]: https://github.com/Hedronite/phantom/releases/tag/v0.1.0