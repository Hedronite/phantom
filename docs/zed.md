# Phantom in Zed (D4)

Zed's agent speaks MCP over stdio, so Phantom needs no extension: point a
local `context_servers` entry at the canonical `phantom-fractal` binary and
the agent panel gets Phantom's 14 read-only tools and its two workflow
prompts. This page is the D4 setup: the settings entry, a read-only tool
permission profile, and the prompts.

## 1. Print the snippet

```sh
fract mcp-config --harness zed
```

It prints one JSON object and exits 0:

```json
{"context_servers":{"phantom-fractal":{"command":"phantom-fractal","args":["mcp"]}}}
```

The command only prints: it writes no file, reads nothing in your home
directory, and the entry runs the canonical `phantom-fractal` with `mcp` —
read-only, no `--allow-*` flag.

## 2. Add it to Zed settings

Paste the inner object into `context_servers` in Zed's `settings.json`
(`cmd-,` opens the settings editor; the JSON view edits the file):

```json
{
  "context_servers": {
    "phantom-fractal": {
      "command": "phantom-fractal",
      "args": ["mcp"]
    }
  }
}
```

The server id is `phantom-fractal`, which is what Zed's permission keys use:
every tool is `mcp:phantom-fractal:<tool>`.

Start Zed from a directory where `phantom-fractal` is on `PATH`, or replace
`"command"` with its full path. The server serves the repository the agent
was started in, and the `--allow-index` and `--allow-edit` flags are off by
default.

## 3. Read-only permissions

Zed asks for confirmation before calling an MCP tool unless
`agent.tool_permissions` allows it. Listing only the 14 read-only tools
lets the agent read the graph without prompting while every writing tool
still asks:

```json
{
  "agent": {
    "tool_permissions": {
      "default": "confirm",
      "tools": {
        "mcp:phantom-fractal:find_symbols": "allow",
        "mcp:phantom-fractal:show_symbol": "allow",
        "mcp:phantom-fractal:callers": "allow",
        "mcp:phantom-fractal:callees": "allow",
        "mcp:phantom-fractal:impact": "allow",
        "mcp:phantom-fractal:top_ranked": "allow",
        "mcp:phantom-fractal:repo_map": "allow",
        "mcp:phantom-fractal:repo_graph": "allow",
        "mcp:phantom-fractal:cochange": "allow",
        "mcp:phantom-fractal:diff_impact": "allow",
        "mcp:phantom-fractal:symbol_path": "allow",
        "mcp:phantom-fractal:repo_status": "allow",
        "mcp:phantom-fractal:cycles": "allow",
        "mcp:phantom-fractal:repos": "allow"
      }
    }
  }
}
```

| Tool | Writes | Permission |
|---|---|---|
| `find_symbols`, `show_symbol`, `callers`, `callees`, `impact`, `top_ranked`, `repo_map`, `repo_graph`, `cochange`, `diff_impact`, `symbol_path`, `repo_status`, `cycles`, `repos` | nothing | `allow` in the snippet above |
| `index_repo` | the Phantom data directory only | listed only with `--allow-index`; leave it at the default `confirm` |
| `replace_symbol`, `insert_after`, `delete_symbol`, `batch_edit`, `rename_symbol`, `rollback_checkpoint` | the indexed tree (behind a checkpoint) | listed only with `--allow-edit`; leave them at `confirm` |

The writing tools are not offered by a read-only server at all: they exist
only when the Zed entry passes `--allow-index` or `--allow-edit`, for
example `"args": ["mcp", "--allow-edit"]`. Add them deliberately, and keep
them on `confirm` so each write is approved in the agent panel.

## 4. Prompts

The same server offers two read-only MCP prompts, which Zed's agent panel
lists with its slash commands:

- **`diff_impact_review`** — reviews the blast radius of the current
  work-tree diff: `diff_impact`, then `callers`, `impact`, `cycles` and
  `cochange` for what changed. Optional arguments: `against` (a base ref;
  leave it out for `HEAD`) and `scope` (a path prefix or symbol name to keep
  the review focused).
- **`orient_repo_map`** — orients the agent in the repository: `repo_status`,
  then `repo_map` within a token budget, then `top_ranked` and the top
  symbol. Optional arguments: `focus` (an indexed file to put first) and
  `budget` (default 1500).

To invoke one, open the agent panel in Zed, type `/` and choose
`diff_impact_review` or `orient_repo_map` from the prompt list; the prompt
is inserted as the message with the arguments already filled in (both
prompts work with no arguments). The prompt text tells the model to call
the tools without a `repo` argument, so the server's default root — the
directory Zed runs the agent in — chooses the tree.

## 5. Extensions: D5 deferred

A Rust/WASM Zed extension (D5) that only resolves the `phantom-fractal`
command from `PATH` is **deferred**. Zed is retiring MCP server extensions
in favour of the official MCP registry, so the D4 settings entry above plus
the two prompts are the supported path today; publishing to the registry
(D6) is the planned follow-up once Phantom's name is public.

## 6. Troubleshooting

- `fract mcp-config --harness zed` must print valid JSON with no absolute
  path in the command; if the shell cannot find `phantom-fractal`, it is not
  on the agent's `PATH` (use the full path in `"command"`).
- The first tool call in a session may be slow while the server starts the
  tree it was rooted in; none of the read-only tools needs a prior index
  for `repo_status` and `repos` to answer.
- To take the server out, delete the `phantom-fractal` entry from
  `context_servers` and reload Zed.
