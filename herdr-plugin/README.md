# Phantom for Herdr

A Herdr workflow plugin (`hedronite.phantom`) that puts Phantom's code graph
on the workspace you are already in: five popup actions, an on-demand watch
pane, and hooks for new and removed git worktrees. Every entry runs the
canonical `phantom-fractal` binary from `PATH`; the plugin ships no binary of
its own and compiles nothing.

## Requirements

- Herdr **0.9.5** or newer (`min_herdr_version = "0.9.5"` in the manifest).
- `phantom-fractal` 0.3.0 or newer on `PATH` (install it with
  `cargo install --locked phantom-fractal`). Scripts call the canonical
  `phantom-fractal`, never a bare `fract`, so a different program named
  `fract` earlier on `PATH` cannot shadow it. Set `PHANTOM_FRACTAL_BIN` to
  run a specific build.

## Install, link and unlink

```sh
# Local development: link the plugin directory on this checkout.
herdr plugin link herdr-plugin

# Confirm it is registered with no warnings.
herdr plugin list --json
herdr plugin action list --plugin hedronite.phantom

# Remove the link again (config and state directories are preserved).
herdr plugin unlink hedronite.phantom
```

Herdr validates the manifest when it links. Keep the plugin directory
checked in as is: `herdr-plugin.toml` plus the executable wrappers under
`bin/`.

## Why `min_herdr_version = "0.9.5"`

The manifest uses only fields Herdr 0.9.5 documents and validates: the
required top-level `id`, `name`, `version` and `min_herdr_version`,
`platforms = ["linux", "macos"]`, dot-free action and pane ids, explicit
`placement = "split"` for the pane, and the dotted event names
`worktree.created` and `worktree.removed`. Pinning 0.9.5 makes Herdr refuse
to link on an older binary instead of silently ignoring a field, and it
matches the `herdr api schema --json` protocol 22 / schema 1 that the
plugin was tested against.

## Zero build, zero startup, zero agent-pane input

- **No `[[build]]` entry.** Nothing is compiled or installed at link or
  install time; the wrappers are plain POSIX `sh` scripts and the binary
  comes from `PATH`.
- **No `[[startup]]` entry.** Nothing starts with Herdr. The watcher is an
  explicit pane the user opens.
- **No agent-pane input.** No wrapper calls `send-text`, `send-keys`,
  `herdr pane run`, `agent.prompt` or any other API that writes into an
  agent pane. They print to their own popup or pane, or index and remove
  Phantom indexes, and nothing else.

## Actions

| Action id | Contexts | Runs |
|---|---|---|
| `map` | `workspace`, `pane` | `phantom-fractal map --budget 2000 --repo <workspace cwd>` |
| `impact-selection` | `selection` | `phantom-fractal impact <selected text> --repo <workspace cwd>` |
| `diff-impact` | `workspace`, `pane` | `phantom-fractal impact --diff --repo <workspace cwd>` |
| `status` | `workspace`, `pane` | `phantom-fractal status --repo <workspace cwd>` |
| `cycles` | `workspace`, `pane` | `phantom-fractal cycles --repo <workspace cwd>` |

The workspace directory comes from `HERDR_PLUGIN_CONTEXT_JSON`: first
`workspace_cwd`, then `focused_pane_cwd`, then `worktree.checkout_path`.
`impact-selection` trims `selected_text` from the same JSON; a selection
that is empty is reported on stderr and exits 1.

## Pane

| Pane id | Placement | Runs |
|---|---|---|
| `watch` | `split` | `phantom-fractal watch --repo <workspace cwd>` |

`phantom-fractal watch` holds the writer lock for its whole life. When
another writer already holds it the binary exits 4 (`lock_held`); the
wrapper treats that as nothing to do, prints one line on stderr and exits 0
without starting a second watcher.

## Events

| Hook (`on`) | Payload `type` | Runs |
|---|---|---|
| `worktree.created` | `worktree_created` | `phantom-fractal index <worktree.path>`, then records the index key in `$HERDR_PLUGIN_STATE_DIR/worktrees.tsv` |
| `worktree.removed` | `worktree_removed` | `phantom-fractal repos remove <key>` for the recorded key, then drops the record |

The wrapper checks the dotted `HERDR_PLUGIN_EVENT` and the underscored
`type` in `HERDR_PLUGIN_EVENT_JSON`, and does nothing for any other event.
The worktree path is `worktree.path` in the payload (with
`workspace.worktree.checkout_path` as a fallback). A removal with no
recorded key says so and exits 0.

## Where it writes

- **Indexes:** Phantom's data directory only, the location every other
  `phantom-fractal` command uses. `PHANTOM_FRACTAL_DATA` is honoured, so an
  isolated data directory keeps the hooks entirely off the real one.
- **Plugin state:** `HERDR_PLUGIN_STATE_DIR` only (`worktrees.tsv`). The
  wrapper never writes into `HERDR_PLUGIN_ROOT` (the plugin directory), and
  the plugin stores no credentials.
