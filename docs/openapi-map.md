# Phantom OpenAPI and Surface Triple map

`openapi/openapi.json` is the machine-readable contract (OpenAPI 3.1.0): 26
paths, **27 routes**, 27 `operationId`s. `phantom-fractal openapi` and
`GET /v1/openapi` print the same document verbatim, and the unit tests in
`crates/phantom-fractal/src/api/openapi.rs` fail if the document, the
router's table and the MCP tool list disagree.

This page is the human map across the three surfaces (HTTP API, CLI, MCP),
the trust gates, the status table and the deliberate exceptions
(`SURFACE-TRIPLE` §5.B/§5.D).

## Surfaces at a glance

| Surface | Entry point | Count |
|---|---|---|
| HTTP API | `fract serve` on `<data>/run/api.sock` (`0700` dir, `0600` socket), or `--port N` on `127.0.0.1` with a bearer token from `<data>/run/token` (`0600`) | 27 routes, 27 `operationId`s |
| CLI | `phantom-fractal` / `fract` | 25 commands |
| MCP | `fract mcp` over stdio, hand-rolled JSON-RPC 2.0 | 14 read-only tools by default; 20 with `--allow-edit` (14 + 6); 15 with `--allow-index` (14 + `index_repo`); 21 with both |

Every handler calls the same `ops` function as the command line and the MCP
server, and answers with the command line's JSON envelope, so the three
surfaces return the same bytes for the same operation.

**Trust gates.** Read routes are always on. `--allow-index` opens the two
data-directory writers (`index.run`, `repos.remove`). `--allow-edit` opens
the tree writers and every checkpoint route. A closed gate answers `403`
with the envelope and never an empty success; MCP hides a gated tool
instead of refusing it.

## Routes, `operationId`s, CLI and MCP

`{key}` is an index key as `repos` reports it (`<slug>-<8 hex>`); `{sym}` is
a symbol as `show` takes it; `{path}` is a repo-relative path (slashes sent
literally; `%2f` is refused).

| # | Method and route | `operationId` | CLI | MCP tool | Gate |
|---|---|---|---|---|---|
| 1 | `GET /v1/health` | `system.doctor` | `doctor` | — | read |
| 2 | `GET /v1/version` | `system.version` | `version` | — | read |
| 3 | `GET /v1/openapi` | `system.openapi` | `openapi` | — | read |
| 4 | `GET /v1/repos` | `repos.list` | `repos` | `repos` | read |
| 5 | `GET /v1/repos/{key}/status` | `repo.status` | `status` | `repo_status` | read |
| 6 | `GET /v1/repos/{key}/symbols?q=` | `symbols.find` | `find` | `find_symbols` | read |
| 7 | `GET /v1/repos/{key}/symbols/{sym}` | `symbols.show` | `show` | `show_symbol` | read |
| 8 | `GET /v1/repos/{key}/symbols/{sym}/callers` | `symbols.callers` | `callers` | `callers` | read |
| 9 | `GET /v1/repos/{key}/symbols/{sym}/callees` | `symbols.callees` | `callees` | `callees` | read |
| 10 | `POST /v1/repos/{key}/impact` | `impact.symbol` / `impact.diff` | `impact` / `impact --diff` | `impact` / `diff_impact` | read |
| 11 | `POST /v1/repos/{key}/order` | `order.diff` | `order --diff` | — | read |
| 12 | `POST /v1/repos/{key}/facts` | `facts.query` | `facts` | — | read |
| 13 | `GET /v1/repos/{key}/cycles` | `graph.cycles` | `cycles` | `cycles` | read |
| 14 | `GET /v1/repos/{key}/rank` | `rank.top` | `rank` | `top_ranked` | read |
| 15 | `POST /v1/repos/{key}/map` | `map.render` | `map` | `repo_map` | read |
| 16 | `GET /v1/repos/{key}/graph` | `graph.snapshot` | `graph` | `repo_graph` | read |
| 17 | `GET /v1/repos/{key}/cochange/{path}` | `cochange.file` | `cochange` | `cochange` | read |
| 18 | `GET /v1/repos/{key}/path?from=&to=` | `graph.path` | `path` | `symbol_path` | read |
| 19 | `POST /v1/repos/{key}/index` | `index.run` | `index` | `index_repo` | `--allow-index` |
| 20 | `DELETE /v1/repos/{key}` | `repos.remove` | `repos remove` | — (absent) | `--allow-index` |
| 21 | `POST /v1/repos/{key}/edits` | `edit.replace` / `edit.insert_after` / `edit.delete` | `edit replace\|insert-after\|delete` | `replace_symbol` / `insert_after` / `delete_symbol` | `--allow-edit` |
| 22 | `POST /v1/repos/{key}/edits/rename` | `edit.rename` | `edit rename` | `rename_symbol` | `--allow-edit` |
| 23 | `POST /v1/repos/{key}/edits/batch` | `edit.batch` | `edit batch` | `batch_edit` | `--allow-edit` |
| 24 | `GET /v1/repos/{key}/checkpoints` | `checkpoint.list` | `checkpoint list` | — | `--allow-edit` |
| 25 | `DELETE /v1/repos/{key}/checkpoints` | `checkpoint.prune` | `checkpoint prune` | — | `--allow-edit` |
| 26 | `GET /v1/repos/{key}/checkpoints/{id}` | `checkpoint.show` | `checkpoint show` | — | `--allow-edit` |
| 27 | `POST /v1/repos/{key}/checkpoints/{id}/rollback` | `checkpoint.rollback` | `checkpoint rollback` | `rollback_checkpoint` | `--allow-edit` |

Notes on the table:

- Route 10 is one route for two `operationId`s: the body carries
  `"symbol"` for `impact.symbol` (MCP `impact`) or `"diff": true` for
  `impact.diff` (MCP `diff_impact`). The MCP tools stay separate.
- Route 21 is one route for three `operationId`s: the body's `"op"` is
  `"replace"`, `"insert-after"` or `"delete"` (MCP `replace_symbol`,
  `insert_after`, `delete_symbol`).
- The MCP column is the tool that shares the operation; `—` means none.
  `checkpoint.list`, `checkpoint.show` and `checkpoint.prune` have HTTP
  routes and CLI commands but no MCP tool (`repos.remove` likewise).
- MCP `repos` lists the server's roots; HTTP `repos.list` lists the data
  directory's indexes.

## HTTP status table (`E11`)

Every failure body is the envelope (`{"ok":false,"data":…,"error":{"kind","message","exit"},"schema":1}`).
The status follows `error.kind`; a failure is never `2xx`.

| Condition | `error.kind` | Status |
|---|---|---|
| Success | — | `200` |
| Usage: bad request line, method or target cap, `Transfer-Encoding`, bad `Content-Length`, unknown/repeated query parameter, bad JSON body, query value out of range | `usage` | `400` |
| Missing, malformed or wrong `Authorization: Bearer` on a `--port` listener | `usage` | `401` with `WWW-Authenticate: Bearer` |
| Route exists but its flag is off (`--allow-index` / `--allow-edit`) | `usage` | `403` |
| Path matched no route, or an index key is not registered / tree not found | `usage` / `not_found` | `404` |
| Known path, unsupported method (`PUT`, `OPTIONS`, `TRACE`, `CONNECT`, …) | `usage` | `405` with `Allow` |
| Tree has no index (for keyed read routes) | `no_index` | `409` |
| Lookup matched several candidates (candidates in `data`) | `ambiguous` | `409` |
| Stored schema is newer than the binary | `schema_newer` | `412` |
| Body larger than 1 MiB | `usage` | `413` |
| Another writer holds the index lock (`LockHeld`) | `lock_held` | `423` |
| Request line or header line over 8 KiB, more than 64 headers | `usage` | `400` / `431` |
| `Expect: 100-continue` | `usage` | `501` |
| Any internal failure that has no kind of its own | — | `500` |
| `GET /v1/health` (`doctor`), healthy or degraded | — | **always `200`**; `data.ok` carries the verdict (`E13`) |

`HEAD` answers a `GET` route without the body; the `Content-Length` is the
`GET` body's length. Every response says `Connection: close`; one request
per connection.

## `SURFACE-TRIPLE` exceptions

These are deliberate and are listed in the document's
`x-surface-exceptions` object:

| Operation or command | Why it is outside one surface |
|---|---|
| `watch` (`index.watch`) | A foreground daemon that holds the writer lock for its whole life; it has **no HTTP route** (`E14`). `repo.status` reports whether a writer holds the lock. CLI only. |
| `repos.remove` (`DELETE /v1/repos/{key}`) | Writes the data directory, so it sits behind `--allow-index`; **absent from MCP** by design (`B6`). CLI and HTTP only. |
| `order.diff` | TOPS seam for the work-tree ordering; read-only CLI and `POST …/order`; no MCP tool. |
| `facts.query` | TOPS seam for SQL-capped facts; read-only CLI and `POST …/facts`; no MCP tool. |
| `system.doctor` / `GET /v1/health` | Process and data-directory check; CLI and HTTP; no MCP tool. |
| `system.version` / `GET /v1/version` | Binary identity; CLI and HTTP; no MCP tool. |
| `system.openapi` / `GET /v1/openapi` | The contract itself; CLI and HTTP; no MCP tool. |
| `checkpoint.list`, `checkpoint.show`, `checkpoint.prune` | HTTP and CLI under `--allow-edit`; no MCP tool (MCP offers only `rollback_checkpoint`). |
| `mcp-config` (`system.mcp_config`) | Prints a harness snippet for a human to paste; reads no index and writes nothing; **no HTTP route** and not an MCP tool. |
| `mcp`, `serve` | Transports (stdio JSON-RPC and this HTTP API), not operations. |
| Multiplexed routes | `POST …/impact` serves `impact.symbol` and `impact.diff`; `POST …/edits` serves `edit.replace`, `edit.insert_after` and `edit.delete` by their `op` body field. |

`SURFACE-TRIPLE` runs MCP → API: every MCP tool above has an HTTP route
that serves its operation, and a denied API operation (`repos.remove`) is
absent from MCP rather than best-effort.
