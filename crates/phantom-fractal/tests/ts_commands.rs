//! TypeScript name forms through CLI verbs and MCP tools (SPEC-w18 G3a).
//!
//! A TS name uses `.` for qualification: `pkg.Func`, `Type.method`,
//! `@scope/pkg::Symbol`, `dir/f.ts::Type.method`, and `dir/f.ts:LINE`.
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

mod support;

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use support::{TempDir, copy_fixture};

const BIN: &str = env!("CARGO_BIN_EXE_phantom-fractal");

struct Tree {
    tmp: TempDir,
    repo: PathBuf,
}

impl Tree {
    fn fixture(name: &str) -> Self {
        let tree = Self::empty(name);
        copy_fixture(name, &tree.repo);
        tree.ok(&["index", "."]);
        tree
    }

    fn empty(label: &str) -> Self {
        let tmp = TempDir::new(label);
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).expect("repo dir");
        Self { tmp, repo }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .current_dir(&self.repo)
            .env("PHANTOM_FRACTAL_DATA", self.tmp.path().join("data"));
        command
    }

    fn line(&self, args: &[&str]) -> String {
        let out = self.command().args(args).output().expect("run");
        let stdout = String::from_utf8(out.stdout).expect("utf-8");
        stdout.trim_end_matches('\n').to_owned()
    }

    fn envelope(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.line(args)).expect("JSON envelope")
    }

    fn ok(&self, args: &[&str]) -> Value {
        let envelope = self.envelope(args);
        assert_eq!(envelope["ok"], true, "{args:?}: {envelope}");
        envelope["data"].clone()
    }

    fn at(&self, name: &str) -> (String, u64) {
        let data = self.ok(&["show", "--", name]);
        (
            text(&data["symbol"]["path"]),
            data["symbol"]["line"].as_u64().expect("line"),
        )
    }

    fn mcp(&self, calls: &[(&str, Value)]) -> Vec<String> {
        let mut input = String::from(
            "{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{},\"clientInfo\":{\"name\":\"ts\",\"version\":\"0\"}}}\n",
        );
        for (id, (name, arguments)) in calls.iter().enumerate() {
            let message = json!({
                "jsonrpc": "2.0",
                "id": id + 1,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments },
            });
            input.push_str(&message.to_string());
            input.push('\n');
        }
        let mut child = self
            .command()
            .args(["mcp", "--root"])
            .arg(&self.repo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn server");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(input.as_bytes())
            .expect("write stdin");
        let output = child.wait_with_output().expect("wait");
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8(output.stdout).expect("utf-8");
        let replies: Vec<Value> = stdout
            .lines()
            .map(|line| serde_json::from_str(line).expect("JSON line"))
            .collect();
        assert_eq!(replies.len(), calls.len() + 1);
        replies[1..]
            .iter()
            .map(|reply| text(&reply["result"]["content"][0]["text"]))
            .collect()
    }
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_else(|| panic!("not text: {value}"))
        .to_owned()
}

fn column(rows: &Value, key: &str) -> Vec<String> {
    rows.as_array()
        .expect("rows")
        .iter()
        .map(|row| text(&row[key]))
        .collect()
}

fn reason_names(impact: &Value) -> Vec<String> {
    impact["reasons"]
        .as_array()
        .expect("reasons")
        .iter()
        .map(|r| text(&r["reason"]))
        .collect()
}

const GREET_QUAL: &str = "src/index.ts.greet";
const CALLER_QUAL: &str = "src/index.ts.caller";

#[test]
fn every_ts_name_form_names_its_symbol() {
    let tree = Tree::fixture("ts-basic");
    let cases: [(&str, u64, &[&str]); 2] = [
        (
            "src/index.ts",
            1,
            &[
                "greet",
                "@fixture/ts-basic::greet",
                "src/index.ts::greet",
                "src/index.ts:1",
            ],
        ),
        (
            "src/index.ts",
            4,
            &[
                "caller",
                "@fixture/ts-basic::caller",
                "src/index.ts::caller",
            ],
        ),
    ];
    for (path, line, forms) in cases {
        for form in forms {
            assert_eq!(tree.at(form), (path.to_owned(), line), "{form}");
        }
    }
}

#[test]
fn class_method_and_scoped_package_round_trip() {
    let tree = Tree::empty("ts-class");
    fs::write(
        tree.repo.join("package.json"),
        r#"{"name":"@fixture/ts-class","private":true}"#,
    )
    .expect("package.json");
    fs::create_dir_all(tree.repo.join("src")).expect("src");
    fs::write(
        tree.repo.join("src/App.tsx"),
        "export class App { render() { return null; } }\nexport function page() { new App().render(); }\n",
    )
    .expect("App.tsx");
    tree.ok(&["index", "."]);
    let forms = [
        "App.render",
        "@fixture/ts-class::App.render",
        "src/App.tsx::App.render",
    ];
    for form in forms {
        assert_eq!(tree.at(form).0, "src/App.tsx", "{form}");
    }
    assert_eq!(tree.at("App.render").1, 1);
    let at_line = tree.envelope(&["show", "--", "src/App.tsx::App.render"]);
    assert_eq!(at_line["ok"], true, "{at_line}");
}

#[test]
fn every_verb_takes_ts_names_and_impact_is_honest() {
    let tree = Tree::fixture("ts-basic");

    let callers = tree.ok(&["callers", "--", "src/index.ts::greet"]);
    assert_eq!(callers["symbol"]["name"], GREET_QUAL);
    assert!(
        callers["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .any(|hit| { hit["line"].as_u64() == Some(5) && text(&hit["path"]) == "src/index.ts" })
    );

    let callees = tree.ok(&["callees", "--", "src/index.ts::caller"]);
    assert_eq!(callees["symbol"]["name"], CALLER_QUAL);

    let impact = tree.ok(&["impact", "--", "src/index.ts:1"]);
    assert_eq!(impact["symbol"]["name"], GREET_QUAL);
    assert_eq!(impact["exact"], true, "{impact}");
    assert!(impact["reasons"].as_array().expect("reasons").is_empty());

    let found = tree.ok(&["find", "--", "greet"]);
    assert!(!column(&found["hits"], "path").is_empty(), "{found}");

    let shown = tree.ok(&["show", "--", "@fixture/ts-basic::greet"]);
    assert_eq!(shown["symbol"]["qual_name"], GREET_QUAL);

    let exact_false = Tree::empty("ts-inexact");
    fs::write(
        exact_false.repo.join("package.json"),
        r#"{"name":"@fixture/ts-inexact"}"#,
    )
    .expect("package.json");
    fs::create_dir_all(exact_false.repo.join("src")).expect("src");
    fs::write(
        exact_false.repo.join("src/app.ts"),
        "export function target() { return 1; }\nlet x: any;\nexport function caller() { x.target(); }\n",
    )
    .expect("app.ts");
    exact_false.ok(&["index", "."]);
    let loose = exact_false.ok(&["impact", "--", "target"]);
    assert_eq!(loose["exact"], false, "{loose}");
    assert!(reason_names(&loose).contains(&"unresolved_refs".to_owned()));
}

#[test]
fn mcp_tools_take_the_same_ts_names_and_reply_as_the_cli() {
    let tree = Tree::fixture("ts-basic");
    let cases: [(&str, Value, &[&str]); 8] = [
        (
            "show_symbol",
            json!({ "symbol": "src/index.ts::greet" }),
            &["show", "--", "src/index.ts::greet"],
        ),
        (
            "callers",
            json!({ "symbol": "@fixture/ts-basic::greet" }),
            &["callers", "--", "@fixture/ts-basic::greet"],
        ),
        (
            "callees",
            json!({ "symbol": "src/index.ts::caller" }),
            &["callees", "--", "src/index.ts::caller"],
        ),
        (
            "impact",
            json!({ "symbol": "src/index.ts::greet" }),
            &["impact", "--", "src/index.ts::greet"],
        ),
        (
            "symbol_path",
            json!({ "from": "src/index.ts::caller", "to": "src/index.ts::greet" }),
            &["path", "--", "src/index.ts::caller", "src/index.ts::greet"],
        ),
        (
            "find_symbols",
            json!({ "query": "greet" }),
            &["find", "--", "greet"],
        ),
        ("top_ranked", json!({ "kind": "symbols" }), &["rank"]),
        (
            "repo_map",
            json!({ "budget": 600 }),
            &["map", "--budget", "600"],
        ),
    ];
    let calls: Vec<(&str, Value)> = cases
        .iter()
        .map(|(tool, arguments, _)| (*tool, arguments.clone()))
        .collect();
    let replies = tree.mcp(&calls);
    for ((tool, _, cli), reply) in cases.iter().zip(&replies) {
        assert_eq!(reply, &tree.line(cli), "{tool}");
        let envelope: Value = serde_json::from_str(reply).expect("envelope");
        assert_eq!(envelope["ok"], true, "{tool}: {envelope}");
        assert!(!reply.contains("fixture/ts-basic::"), "{tool}: {reply}");
    }
    assert!(replies[0].contains(GREET_QUAL), "{}", replies[0]);
}

#[test]
fn doctor_names_all_grammars_and_version_the_store_schema() {
    let tree = Tree::fixture("ts-basic");
    let doctor = tree.ok(&["doctor"]);
    let grammar = doctor["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == "grammar")
        .expect("grammar check");
    let detail = text(&grammar["detail"]);
    assert!(detail.starts_with("tree-sitter-rust 0."), "{detail}");
    assert!(detail.contains("tree-sitter-go 0.25.0"), "{detail}");
    assert!(
        detail.ends_with("tree-sitter-typescript 0.23.2"),
        "{detail}"
    );
    assert_eq!(tree.ok(&["version"])["store_schema"], 6);
}
