//! `fract mcp-config --harness H`: print, never write, a harness snippet.
//!
//! The snippet starts the canonical `phantom-fractal` binary with `mcp` and
//! nothing else: read-only by default, no `--allow-*` flag, never `fract`.
//! It holds no absolute path, no host name and no working directory, and
//! nothing here reads `HOME`, the data directory or the environment: the
//! command prints one JSON object to stdout and exits 0. A harness whose
//! configuration takes one server entry under `mcpServers`, `mcp` or
//! `context_servers` gets that shape, ready to paste.

use std::io::Write;
use std::process::ExitCode;

use clap::ValueEnum;
use serde_json::{Value, json};

/// The canonical binary a snippet runs.
const BINARY: &str = "phantom-fractal";

/// The one argument list a snippet passes: the read-only MCP server.
const ARGS: [&str; 1] = ["mcp"];

/// The seven harnesses `--harness` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Harness {
    /// oh-my-pi: `mcpServers` in its MCP configuration.
    Omp,
    /// OpenCode: `mcp` in `opencode.json`.
    Opencode,
    /// Antigravity: `mcpServers` in `mcp_config.json`.
    Agy,
    /// Claude Code: `mcpServers` in `.mcp.json`.
    Claude,
    /// Cursor: `mcpServers` in `.cursor/mcp.json`.
    Cursor,
    /// Grok CLI: `mcpServers` in its MCP configuration.
    Grok,
    /// Zed: `context_servers` in its settings.
    Zed,
}

/// The single JSON object a user pastes into `harness`'s configuration.
pub(crate) fn snippet(harness: Harness) -> Value {
    match harness {
        Harness::Opencode => json!({
            "mcp": {
                "phantom-fractal": {
                    "type": "local",
                    "command": [BINARY, "mcp"],
                    "enabled": true,
                }
            }
        }),
        Harness::Zed => json!({
            "context_servers": {
                "phantom-fractal": {
                    "command": BINARY,
                    "args": ARGS,
                }
            }
        }),
        Harness::Omp | Harness::Agy | Harness::Claude | Harness::Cursor | Harness::Grok => json!({
            "mcpServers": {
                "phantom-fractal": {
                    "command": BINARY,
                    "args": ARGS,
                }
            }
        }),
    }
}

/// The one line of JSON the command prints for `harness`.
pub(crate) fn line(harness: Harness) -> String {
    serde_json::to_string(&snippet(harness)).unwrap_or_else(|_| "null".to_owned())
}

/// Prints the snippet as one line of JSON and exits 0, or exits 1 when
/// stdout is gone.
pub(crate) fn run(harness: Harness) -> ExitCode {
    if writeln!(std::io::stdout().lock(), "{}", line(harness)).is_err() {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Harness; 7] = [
        Harness::Omp,
        Harness::Opencode,
        Harness::Agy,
        Harness::Claude,
        Harness::Cursor,
        Harness::Grok,
        Harness::Zed,
    ];

    #[test]
    fn every_harness_gets_one_object_with_the_canonical_binary() {
        for harness in ALL {
            let snippet = snippet(harness);
            assert!(snippet.is_object(), "{harness:?}");
            let line = serde_json::to_string(&snippet).expect("json");
            assert!(!line.contains('/'), "{harness:?}: {line}");
            assert!(line.contains(BINARY), "{harness:?}: {line}");
            assert!(line.contains("\"mcp\""), "{harness:?}: {line}");
            assert!(!line.contains("--allow"), "{harness:?}: {line}");
        }
    }

    #[test]
    fn opencode_and_zed_get_their_own_shapes() {
        let opencode = snippet(Harness::Opencode);
        assert_eq!(
            opencode
                .pointer("/mcp/phantom-fractal/command")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(2)
        );
        assert_eq!(
            opencode
                .pointer("/mcp/phantom-fractal/type")
                .and_then(Value::as_str),
            Some("local")
        );
        let zed = snippet(Harness::Zed);
        assert_eq!(
            zed.pointer("/context_servers/phantom-fractal/command")
                .and_then(Value::as_str),
            Some(BINARY)
        );
    }

    #[test]
    fn the_other_five_get_mcpservers() {
        for harness in [
            Harness::Omp,
            Harness::Agy,
            Harness::Claude,
            Harness::Cursor,
            Harness::Grok,
        ] {
            let snippet = snippet(harness);
            assert_eq!(
                snippet
                    .pointer("/mcpServers/phantom-fractal/command")
                    .and_then(Value::as_str),
                Some(BINARY),
                "{harness:?}"
            );
            assert_eq!(
                snippet
                    .pointer("/mcpServers/phantom-fractal/args/0")
                    .and_then(Value::as_str),
                Some("mcp"),
                "{harness:?}"
            );
        }
    }

    #[test]
    fn the_line_is_the_snippet_with_no_path() {
        for harness in ALL {
            let line = line(harness);
            assert!(!line.contains('/'), "{harness:?}: {line}");
            let parsed: Value = serde_json::from_str(&line).expect("the line is JSON");
            assert_eq!(parsed, snippet(harness), "{harness:?}");
        }
    }

    #[test]
    fn the_harness_names_are_the_seven_expected() {
        let names: Vec<String> = ALL
            .iter()
            .map(|harness| {
                harness
                    .to_possible_value()
                    .expect("a value")
                    .get_name()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            names,
            ["omp", "opencode", "agy", "claude", "cursor", "grok", "zed"]
        );
    }
}
