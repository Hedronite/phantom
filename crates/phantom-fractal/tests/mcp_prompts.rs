//! MCP prompts (`G2-1`..`G2-5`) and `fract mcp-config` (`G2-6`..`G2-8`).
//!
//! Every scripted session runs both binary names (`phantom-fractal` and
//! `fract`) and requires the same replies. The prompt probes need no index:
//! each runs in an empty directory with a data directory that does not
//! exist, and asserts the prompts never create one.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};

const BINS: [&str; 2] = [
    env!("CARGO_BIN_EXE_phantom-fractal"),
    env!("CARGO_BIN_EXE_fract"),
];

/// The seven harnesses `mcp-config --harness` accepts.
const HARNESSES: [&str; 7] = ["omp", "opencode", "agy", "claude", "cursor", "grok", "zed"];

/// The read-only tools, in the order `tools/list` reports them.
const READ_TOOLS: [&str; 14] = [
    "find_symbols",
    "show_symbol",
    "callers",
    "callees",
    "impact",
    "top_ranked",
    "repo_map",
    "repo_graph",
    "cochange",
    "diff_impact",
    "symbol_path",
    "repo_status",
    "cycles",
    "repos",
];

/// The writing tools `--allow-edit` adds, in listing order.
const EDIT_TOOLS: [&str; 6] = [
    "replace_symbol",
    "insert_after",
    "delete_symbol",
    "batch_edit",
    "rename_symbol",
    "rollback_checkpoint",
];

/// A fresh directory under the system temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "phantom-g2-{label}-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path.canonicalize().expect("canonical temp dir"))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

/// One field of a JSON value, by JSON pointer.
fn at<'a>(value: &'a Value, pointer: &str) -> Option<&'a Value> {
    value.pointer(pointer)
}

/// The string at `pointer`, or the empty string.
fn text_at(value: &Value, pointer: &str) -> String {
    at(value, pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// What one server run printed.
struct Run {
    /// The stdout lines, parsed.
    replies: Vec<Value>,
    /// The stdout lines, as printed.
    lines: Vec<String>,
    stderr: String,
    code: Option<i32>,
}

/// Runs `bin mcp [extra]` in `cwd` with the data directory at `data`,
/// writes each message on its own line, closes stdin, and waits.
fn serve(bin: &str, extra: &[&str], cwd: &Path, data: &Path, messages: &[Value]) -> Run {
    let mut input = Vec::new();
    for message in messages {
        input.extend(serde_json::to_vec(message).expect("encode a message"));
        input.push(b'\n');
    }
    let mut child = Command::new(bin)
        .arg("mcp")
        .args(extra)
        .current_dir(cwd)
        .env("PHANTOM_FRACTAL_DATA", data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the server");
    let mut stdin = child.stdin.take().expect("stdin");
    let writer = std::thread::spawn(move || {
        stdin.write_all(&input).expect("write stdin");
    });
    let output = child.wait_with_output().expect("wait");
    writer.join().expect("the writer");
    let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
    let lines: Vec<String> = stdout.lines().map(str::to_owned).collect();
    let replies: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).expect("a JSON-RPC line"))
        .collect();
    Run {
        replies,
        lines,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        code: output.status.code(),
    }
}

fn request(id: i64, method: &str, params: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn initialize(id: i64, version: &str) -> Value {
    request(
        id,
        "initialize",
        &json!({
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": { "name": "scripted", "version": "0" },
        }),
    )
}

fn prompts_list(id: i64) -> Value {
    request(id, "prompts/list", &json!({}))
}

fn prompts_get(id: i64, params: &Value) -> Value {
    request(id, "prompts/get", params)
}

/// The names of the tools a `tools/list` reply lists.
fn tool_names(reply: &Value) -> Vec<String> {
    at(reply, "/result/tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| at(tool, "/name").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Asserts one `initialize` reply advertises both capabilities and the
/// canonical server name.
fn check_initialize(reply: &Value, bin: &str, answered: &str) {
    assert_eq!(text_at(reply, "/result/protocolVersion"), answered, "{bin}");
    assert_eq!(
        at(reply, "/result/capabilities"),
        Some(&json!({
            "tools": { "listChanged": false },
            "prompts": { "listChanged": false }
        })),
        "{bin}: {reply}"
    );
    assert_eq!(
        at(reply, "/result/serverInfo"),
        Some(&json!({ "name": "phantom-fractal", "version": "0.3.0" })),
        "{bin}"
    );
}

#[test]
fn g2_1_initialize_reports_tools_and_prompts_on_every_version() {
    let cwd = TempDir::new("init-cwd");
    let data = TempDir::new("init-data").path().join("absent");
    let versions = [
        ("2025-11-25", "2025-11-25"),
        ("2025-06-18", "2025-06-18"),
        ("2025-03-26", "2025-11-25"),
    ];
    let messages: Vec<Value> = versions
        .iter()
        .enumerate()
        .map(|(index, (asked, _))| initialize(index as i64 + 1, asked))
        .collect();
    for bin in BINS {
        let run = serve(bin, &[], cwd.path(), &data, &messages);
        assert_eq!(run.code, Some(0), "{bin}");
        assert!(run.stderr.is_empty(), "{bin}: {}", run.stderr);
        assert_eq!(run.replies.len(), versions.len(), "{bin}");
        for (reply, (_, answered)) in run.replies.iter().zip(versions.iter()) {
            check_initialize(reply, bin, answered);
        }
    }
    assert!(!data.exists(), "initialize created a data directory");
}

/// Asserts one `prompts/list` reply lists both prompts with their fields.
fn check_prompts_list(reply: &Value, bin: &str) {
    assert!(reply.get("error").is_none(), "{bin}: {reply}");
    let prompts = at(reply, "/result/prompts")
        .and_then(Value::as_array)
        .expect("a prompts array");
    assert_eq!(prompts.len(), 2, "{bin}");
    let names: Vec<&str> = prompts
        .iter()
        .filter_map(|prompt| at(prompt, "/name").and_then(Value::as_str))
        .collect();
    assert_eq!(names, ["diff_impact_review", "orient_repo_map"], "{bin}");
    for prompt in prompts {
        assert!(
            at(prompt, "/title").and_then(Value::as_str).is_some(),
            "{prompt}"
        );
        assert!(
            at(prompt, "/description").and_then(Value::as_str).is_some(),
            "{prompt}"
        );
        let arguments = at(prompt, "/arguments")
            .and_then(Value::as_array)
            .expect("an arguments array");
        assert_eq!(arguments.len(), 2, "{prompt}");
    }
}

#[test]
fn g2_2_prompts_list_needs_no_index_and_stays_under_four_kib() {
    let cwd = TempDir::new("list-cwd");
    let container = TempDir::new("list-data");
    let empty = TempDir::new("list-empty");
    let messages = [initialize(1, "2025-11-25"), prompts_list(2)];
    let absent = container.path().join("absent-data");
    let data_dirs = [absent.clone(), empty.path().to_path_buf()];
    for data in &data_dirs {
        for bin in BINS {
            let run = serve(bin, &[], cwd.path(), data, &messages);
            assert_eq!(run.code, Some(0), "{bin}");
            assert!(run.stderr.is_empty(), "{bin}: {}", run.stderr);
            let reply = run.replies.get(1).expect("a prompts/list reply");
            check_prompts_list(reply, bin);
            let line = run.lines.get(1).expect("the raw reply line");
            assert!(line.len() < 4096, "{bin}: {} bytes", line.len());
        }
    }
    assert!(!absent.exists(), "prompts/list created a data directory");
    assert_eq!(
        fs::read_dir(cwd.path()).expect("cwd").count(),
        0,
        "prompts/list wrote into the tree"
    );
}

#[test]
fn g2_3_prompts_get_errors_name_both_prompts_with_32602() {
    let cwd = TempDir::new("get-cwd");
    let data = TempDir::new("get-data").path().join("absent");
    let cases = [
        json!({ "name": "bogus" }),
        json!({}),
        json!({ "name": 7 }),
        json!({ "name": "diff_impact_review", "arguments": { "budget": 1 } }),
        json!({ "name": "diff_impact_review", "arguments": "nope" }),
        json!({ "name": "orient_repo_map", "arguments": { "focus": [] } }),
        json!({ "name": "orient_repo_map", "arguments": { "unknown": "x" } }),
    ];
    let mut messages = vec![initialize(1, "2025-11-25")];
    for (index, params) in cases.iter().enumerate() {
        messages.push(prompts_get(index as i64 + 2, params));
    }
    for bin in BINS {
        let run = serve(bin, &[], cwd.path(), &data, &messages);
        assert_eq!(run.code, Some(0), "{bin}");
        assert_eq!(run.replies.len(), cases.len() + 1, "{bin}");
        for (reply, params) in run.replies.iter().skip(1).zip(cases.iter()) {
            assert_eq!(
                at(reply, "/error/code").and_then(Value::as_i64),
                Some(-32602),
                "{bin} {params}: {reply}"
            );
            let message = text_at(reply, "/error/message");
            assert!(
                message.contains("diff_impact_review"),
                "{params}: {message}"
            );
            assert!(message.contains("orient_repo_map"), "{params}: {message}");
            assert!(
                reply.get("result").is_none(),
                "an error carries no result: {reply}"
            );
        }
    }
    assert!(!data.exists(), "prompts/get created a data directory");
}

/// The machine's host name, or the empty string when it cannot be read.
fn host_name() -> String {
    let Ok(output) = Command::new("hostname").output() else {
        return String::new();
    };
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Asserts `text` holds no absolute path, no home directory, no working
/// directory and no host name.
fn assert_host_free(text: &str, home: &str, host: &str, cwd: &Path) {
    for word in text.split_whitespace() {
        assert!(
            !word.starts_with('/'),
            "an absolute path in the prompt: {word}"
        );
    }
    assert!(!text.contains("/etc/passwd"), "{text}");
    assert!(!text.contains("../escape"), "{text}");
    assert!(
        !text.contains(&format!("{}/", cwd.display())),
        "the working directory in the prompt: {text}"
    );
    if !home.is_empty() {
        assert!(
            !text.contains(home),
            "the home directory in the prompt: {text}"
        );
    }
    if host.len() > 3 {
        assert!(
            !text
                .to_ascii_lowercase()
                .contains(&host.to_ascii_lowercase()),
            "the host name in the prompt: {text}"
        );
    }
}

/// The `prompts/get` messages `g2_4` sends after `initialize`.
fn prompt_get_messages() -> Vec<Value> {
    vec![
        initialize(1, "2025-11-25"),
        prompts_get(2, &json!({ "name": "diff_impact_review" })),
        prompts_get(3, &json!({ "name": "orient_repo_map" })),
        prompts_get(
            4,
            &json!({
                "name": "diff_impact_review",
                "arguments": { "against": "main", "scope": "src/lib.rs" }
            }),
        ),
        prompts_get(
            5,
            &json!({
                "name": "orient_repo_map",
                "arguments": { "focus": "src/lib.rs", "budget": 900 }
            }),
        ),
        prompts_get(
            6,
            &json!({
                "name": "diff_impact_review",
                "arguments": { "against": "/etc/passwd", "scope": "../escape" }
            }),
        ),
    ]
}

#[test]
fn g2_4_prompt_text_is_host_free_and_asks_for_repo_omitted() {
    let cwd = TempDir::new("text-cwd");
    let data = TempDir::new("text-data").path().join("absent");
    let home = std::env::var("HOME").unwrap_or_default();
    let host = host_name();
    let messages = prompt_get_messages();
    for bin in BINS {
        let run = serve(bin, &[], cwd.path(), &data, &messages);
        assert!(run.stderr.is_empty(), "{bin}: {}", run.stderr);
        assert_eq!(run.replies.len(), messages.len(), "{bin}");
        for reply in run.replies.iter().skip(1) {
            assert!(reply.get("error").is_none(), "{bin}: {reply}");
            assert_eq!(text_at(reply, "/result/messages/0/role"), "user");
            assert_eq!(text_at(reply, "/result/messages/0/content/type"), "text");
            let text = text_at(reply, "/result/messages/0/content/text");
            assert_host_free(&text, &home, &host, cwd.path());
            assert!(text.contains("`repo` omitted"), "{bin}: {text}");
        }
        let with_args = text_at(
            run.replies.get(3).expect("the review with arguments"),
            "/result/messages/0/content/text",
        );
        assert!(with_args.contains("`main`"), "{with_args}");
        assert!(with_args.contains("`src/lib.rs`"), "{with_args}");
        let orient = text_at(
            run.replies.get(4).expect("the orient with arguments"),
            "/result/messages/0/content/text",
        );
        assert!(orient.contains("`900`"), "{orient}");
        assert!(orient.contains("`src/lib.rs`"), "{orient}");
    }
    assert!(!data.exists(), "prompts/get created a data directory");
}

#[test]
fn g2_5_tools_list_is_unchanged() {
    let cwd = TempDir::new("tools-cwd");
    let data = TempDir::new("tools-data").path().join("absent");
    let messages = [
        initialize(1, "2025-11-25"),
        prompts_list(2),
        request(3, "tools/list", &json!({})),
    ];
    for bin in BINS {
        let run = serve(bin, &[], cwd.path(), &data, &messages);
        assert_eq!(run.code, Some(0), "{bin}");
        let reply = run.replies.get(2).expect("a tools/list reply");
        assert_eq!(tool_names(reply), READ_TOOLS, "{bin}: the 14 read tools");
        let keys: Vec<&str> = at(reply, "/result")
            .and_then(Value::as_object)
            .map(|result| result.keys().map(String::as_str).collect())
            .unwrap_or_default();
        assert_eq!(keys, ["tools"], "{bin}: prompts did not join tools/list");

        let allowed = serve(bin, &["--allow-edit"], cwd.path(), &data, &messages);
        let edit_reply = allowed.replies.get(2).expect("a tools/list reply");
        let mut want: Vec<&str> = READ_TOOLS.to_vec();
        want.extend(EDIT_TOOLS);
        assert_eq!(
            tool_names(edit_reply),
            want,
            "{bin}: the 20 tools with --allow-edit"
        );
    }
    assert!(!data.exists(), "tools/list created a data directory");
}

/// Runs `bin mcp-config --harness harness` in an isolated home and tree,
/// and asserts exit 0, empty stderr, one line, no path and no writes.
fn run_config(bin: &str, harness: &str, root: &Path) -> (String, PathBuf, PathBuf) {
    let home = root.join("home");
    let cwd = root.join("cwd");
    let data = root.join("absent-data");
    fs::create_dir_all(&home).expect("create home");
    fs::create_dir_all(&cwd).expect("create cwd");
    let output = Command::new(bin)
        .args(["mcp-config", "--harness", harness])
        .current_dir(&cwd)
        .env("HOME", &home)
        .env("PHANTOM_FRACTAL_DATA", &data)
        .output()
        .expect("run mcp-config");
    assert_eq!(output.status.code(), Some(0), "{bin} {harness}");
    assert!(
        output.stderr.is_empty(),
        "{bin} {harness}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf-8");
    assert_eq!(stdout.lines().count(), 1, "{bin} {harness}: {stdout}");
    assert!(!stdout.contains('/'), "{bin} {harness}: {stdout}");
    assert!(!stdout.contains("--allow"), "{bin} {harness}: {stdout}");
    (stdout, home, cwd)
}

/// Asserts the `phantom-fractal` entry of `harness` has its own shape.
fn check_shape(bin: &str, harness: &str, key: &str, entry: &Value) {
    match harness {
        "opencode" => {
            assert_eq!(key, "mcp", "{bin} {harness}");
            assert_eq!(
                at(entry, "/command"),
                Some(&json!(["phantom-fractal", "mcp"])),
                "{bin} {harness}"
            );
            assert_eq!(
                at(entry, "/enabled"),
                Some(&Value::Bool(true)),
                "{bin} {harness}"
            );
        }
        "zed" => {
            assert_eq!(key, "context_servers", "{bin} {harness}");
            assert_eq!(
                at(entry, "/command").and_then(Value::as_str),
                Some("phantom-fractal"),
                "{bin} {harness}"
            );
            assert_eq!(at(entry, "/args"), Some(&json!(["mcp"])), "{bin} {harness}");
        }
        _ => {
            assert_eq!(key, "mcpServers", "{bin} {harness}");
            assert_eq!(
                at(entry, "/command").and_then(Value::as_str),
                Some("phantom-fractal"),
                "{bin} {harness}"
            );
            assert_eq!(at(entry, "/args"), Some(&json!(["mcp"])), "{bin} {harness}");
        }
    }
}

/// Asserts `bin mcp-config --harness harness` prints one pasteable object
/// with the canonical binary and the read-only argument list, and writes
/// nothing anywhere.
fn check_snippet(bin: &str, harness: &str, root: &Path) {
    let (stdout, home, cwd) = run_config(bin, harness, root);
    let snippet: Value = serde_json::from_str(stdout.trim()).expect("a JSON snippet");
    let object = snippet.as_object().expect("one JSON object");
    assert_eq!(object.len(), 1, "{bin} {harness}: {snippet}");
    let (key, server) = object.iter().next().expect("one key");
    let entry = at(server, "/phantom-fractal").expect("the phantom-fractal entry");
    check_shape(bin, harness, key, entry);
    assert_eq!(
        fs::read_dir(&home).expect("home").count(),
        0,
        "{bin} {harness}: wrote into HOME"
    );
    assert_eq!(
        fs::read_dir(&cwd).expect("cwd").count(),
        0,
        "{bin} {harness}: wrote into the tree"
    );
    assert!(
        !root.join("absent-data").exists(),
        "{bin} {harness}: created the data directory"
    );
}

#[test]
fn g2_6_every_harness_snippet_is_print_only_and_parseable() {
    for harness in HARNESSES {
        let root = TempDir::new(&format!("cfg-{harness}"));
        for bin in BINS {
            check_snippet(bin, harness, root.path());
        }
    }
}

#[test]
fn g2_7_an_unknown_harness_is_a_usage_error_with_no_snippet() {
    let root = TempDir::new("bogus");
    let home = root.path().join("home");
    let data = root.path().join("absent-data");
    fs::create_dir_all(&home).expect("create home");
    let cases: [&[&str]; 3] = [
        &["mcp-config", "--harness", "bogus"],
        &["mcp-config", "--harness", "vscode"],
        &["mcp-config"],
    ];
    for args in cases {
        for bin in BINS {
            let output = Command::new(bin)
                .args(args)
                .env("HOME", &home)
                .env("PHANTOM_FRACTAL_DATA", &data)
                .output()
                .expect("run mcp-config");
            assert_eq!(output.status.code(), Some(1), "{bin} {args:?}");
            assert!(output.stdout.is_empty(), "{bin} {args:?} printed a snippet");
            assert!(!output.stderr.is_empty(), "{bin} {args:?} said nothing");
        }
    }
    assert_eq!(fs::read_dir(&home).expect("home").count(), 0);
    assert!(!data.exists());
}

#[test]
fn g2_8_every_harness_name_prints_its_own_shape() {
    for harness in HARNESSES {
        let root = TempDir::new(&format!("shape-{harness}"));
        check_snippet(BINS[0], harness, root.path());
    }
}
