//! Seam 1b `fract facts` probes (SPEC-w19 G3b).
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

mod support;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;
use support::{TempDir, copy_fixture};

struct Plain {
    _dir: TempDir,
    root: PathBuf,
}

impl Plain {
    fn fixture(name: &str, label: &str) -> Self {
        let dir = TempDir::new(label);
        let root = dir.path().join("tree");
        copy_fixture(name, &root);
        Self { _dir: dir, root }
    }
}

const BIN: &str = env!("CARGO_BIN_EXE_phantom-fractal");

fn golden(name: &str) -> String {
    let path = format!(
        "{}/../../fixtures/facts/goldens/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    fs::read_to_string(path).expect("golden")
}

fn run_dir(root: &PathBuf, data: &TempDir, args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(BIN)
        .args(args)
        .current_dir(root)
        .env("PHANTOM_FRACTAL_DATA", data.path())
        .output()
        .expect("run");
    let stdout = String::from_utf8(output.stdout).expect("utf-8");
    let line = stdout.strip_suffix('\n').unwrap_or(&stdout).to_owned();
    assert!(!line.contains('\n'), "{line}");
    (output.status.code(), line)
}

fn index_dir(root: &PathBuf, data: &TempDir) {
    let output = Command::new(BIN)
        .args(["index", "."])
        .current_dir(root)
        .env("PHANTOM_FRACTAL_DATA", data.path())
        .output()
        .expect("index");
    assert!(output.status.success(), "{:?}", output.stderr);
}

#[test]
fn s1b_ts_unexported_jsdoc_contract() {
    let data = TempDir::new("facts-ts-data");
    let tree = Plain::fixture("facts/w19-ts", "facts-ts-tree");
    index_dir(&tree.root, &data);
    let (code, line) = run_dir(
        &tree.root,
        &data,
        &["facts", "--kind", "items", "--lang", "ts"],
    );
    assert_eq!(code, Some(0));
    assert_eq!(line, golden("ts-items.json").trim());
    assert!(!line.contains("visibility"));
    assert!(!line.contains("doc_summary"));
    let (bad, bad_line) = run_dir(
        &tree.root,
        &data,
        &[
            "facts",
            "--kind",
            "items",
            "--lang",
            "ts",
            "--visibility",
            "public",
        ],
    );
    assert_eq!(bad, Some(1));
    assert!(bad_line.contains("usage") || bad_line.contains("\"exit\":1"));
}

#[test]
fn s1b_rust_go_contract_fixtures() {
    let data = TempDir::new("facts-rust-data");
    let tree = Plain::fixture("facts/w19-rust", "facts-rust-tree");
    index_dir(&tree.root, &data);
    let (_, items) = run_dir(
        &tree.root,
        &data,
        &[
            "facts", "--kind", "items", "--lang", "rust", "--path", "src",
        ],
    );
    assert_eq!(items, golden("rust-items.json").trim());
    let (_, imports) = run_dir(
        &tree.root,
        &data,
        &[
            "facts", "--kind", "imports", "--lang", "rust", "--path", "src",
        ],
    );
    assert_eq!(imports, golden("rust-imports.json").trim());

    let go_data = TempDir::new("facts-go-data");
    let go_tree = Plain::fixture("go-basic", "facts-go-tree");
    index_dir(&go_tree.root, &go_data);
    let (_, go_items) = run_dir(
        &go_tree.root,
        &go_data,
        &["facts", "--kind", "items", "--lang", "go", "--path", "pkg"],
    );
    assert_eq!(go_items, golden("go-items.json").trim());
}

#[test]
fn s1b_imports_use_kind() {
    let data = TempDir::new("facts-imp-data");
    let tree = Plain::fixture("facts/w19-rust", "facts-imp-tree");
    index_dir(&tree.root, &data);
    let (_, line) = run_dir(
        &tree.root,
        &data,
        &["facts", "--kind", "imports", "--lang", "rust"],
    );
    let value: Value = serde_json::from_str(&line).expect("json");
    let imports = value["data"]["imports"].as_array().expect("imports");
    assert!(!imports.is_empty());
    assert!(
        imports[0]["text"]
            .as_str()
            .unwrap()
            .contains("std::collections")
    );
}

#[test]
fn s1b_calls_absence_not_proved() {
    let data = TempDir::new("facts-call-data");
    let tree = Plain::fixture("resolve", "facts-call-tree");
    index_dir(&tree.root, &data);
    let (_, line) = run_dir(
        &tree.root,
        &data,
        &["facts", "--kind", "calls", "--lang", "rust"],
    );
    let value: Value = serde_json::from_str(&line).expect("json");
    assert_eq!(value["data"]["absence_not_proved"], true);
    assert!(value["data"].get("caller_count").is_none());
    let calls = value["data"]["calls"].as_array().expect("calls");
    assert!(!calls.is_empty());
    if let Some(zero) = calls.iter().find(|row| row["src_id"] == 0) {
        assert_eq!(zero["src_unplaced"], true);
    }
}

#[test]
fn s1b_calls_src_unplaced_serialization() {
    let data = TempDir::new("facts-unplaced-data");
    let tree = Plain::fixture("resolve", "facts-unplaced-tree");
    index_dir(&tree.root, &data);
    let (_, line) = run_dir(
        &tree.root,
        &data,
        &["facts", "--kind", "calls", "--lang", "rust"],
    );
    let value: Value = serde_json::from_str(&line).expect("json");
    let calls = value["data"]["calls"].as_array().expect("calls");
    for row in calls {
        if row["src_id"] == 0 {
            assert_eq!(row["src_unplaced"], true);
        } else {
            assert!(row.get("src_unplaced").is_none());
        }
    }
}

#[test]
fn s1b_path_rejects_absolute_and_dotdot() {
    let data = TempDir::new("facts-path-data");
    let tree = Plain::fixture("facts/w19-ts", "facts-path-tree");
    index_dir(&tree.root, &data);
    for args in [["facts", "--path", "/etc"], ["facts", "--path", "../x"]] {
        let (code, _) = run_dir(&tree.root, &data, &args);
        assert_eq!(code, Some(1), "{args:?}");
    }
    let (_, narrow) = run_dir(
        &tree.root,
        &data,
        &["facts", "--kind", "items", "--lang", "ts", "--path", "src"],
    );
    assert!(!narrow.contains("src-evil"));
}

#[test]
fn s1b_max_tokens_sheds_items() {
    let data = TempDir::new("facts-tokens-data");
    let tree = Plain::fixture("graph", "facts-tokens-tree");
    index_dir(&tree.root, &data);
    for kind_args in [
        &[
            "facts",
            "--kind",
            "items",
            "--lang",
            "rust",
            "--max-tokens",
            "200",
        ][..],
        &[
            "facts",
            "--kind",
            "imports",
            "--lang",
            "rust",
            "--max-tokens",
            "200",
        ][..],
    ] {
        let (_, line) = run_dir(&tree.root, &data, kind_args);
        let value: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(value["data"]["truncated"], true);
        assert!(value["data"]["tokens"]["omitted"].as_u64().unwrap_or(0) > 0);
    }
}

#[test]
fn s1b_path_like_percent_does_not_match_evil_prefix() {
    let data = TempDir::new("facts-like-data");
    let tree = Plain::fixture("facts/w19-ts", "facts-like-tree");
    let percent_dir = tree.root.join("src%");
    fs::create_dir_all(&percent_dir).expect("mkdir percent dir");
    fs::write(percent_dir.join("ok.ts"), "export function matched() {}\n")
        .expect("write percent path");
    index_dir(&tree.root, &data);
    let (_, line) = run_dir(
        &tree.root,
        &data,
        &["facts", "--kind", "items", "--lang", "ts", "--path", "src%"],
    );
    assert!(!line.contains("src-evil"));
    let value: Value = serde_json::from_str(&line).expect("json");
    let paths: Vec<_> = value["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["path"].as_str().unwrap())
        .collect();
    assert!(
        paths
            .iter()
            .all(|path| *path == "src%/ok.ts" || path.starts_with("src%/"))
    );
}

#[test]
fn s1b_cap_meta_limit_and_truncated() {
    let data = TempDir::new("facts-cap-data");
    let tree = Plain::fixture("graph", "facts-cap-tree");
    index_dir(&tree.root, &data);
    let (_, line) = run_dir(
        &tree.root,
        &data,
        &[
            "facts", "--kind", "items", "--lang", "rust", "--limit", "100000",
        ],
    );
    let value: Value = serde_json::from_str(&line).expect("json");
    assert_eq!(value["meta"]["limit"]["asked"], 100_000);
    assert_eq!(value["meta"]["limit"]["used"], 1000);
    let (_, boundary) = run_dir(
        &tree.root,
        &data,
        &[
            "facts", "--kind", "items", "--lang", "rust", "--limit", "1001",
        ],
    );
    let boundary_v: Value = serde_json::from_str(&boundary).expect("json");
    assert_eq!(boundary_v["meta"]["limit"]["asked"], 1001);
    assert_eq!(boundary_v["meta"]["limit"]["used"], 1000);
    let (_, small) = run_dir(
        &tree.root,
        &data,
        &["facts", "--kind", "items", "--lang", "rust", "--limit", "5"],
    );
    let small_v: Value = serde_json::from_str(&small).expect("json");
    assert_eq!(small_v["data"]["truncated"], true);
    assert_eq!(small_v["data"]["items"].as_array().unwrap().len(), 5);
}

#[test]
fn s1b_repeat_byte_identical() {
    let data = TempDir::new("facts-repeat-data");
    let tree = Plain::fixture("facts/w19-ts", "facts-repeat-tree");
    index_dir(&tree.root, &data);
    let args = ["facts", "--kind", "summary", "--lang", "ts"];
    let (_, one) = run_dir(&tree.root, &data, &args);
    let (_, two) = run_dir(&tree.root, &data, &args);
    assert_eq!(one, two);
    assert!(!one.contains("/Users/"));
    assert!(!one.contains("/home/"));
}

#[test]
fn s1b_skipped_provenance_fields() {
    let data = TempDir::new("facts-skip-data");
    let tree = Plain::fixture("facts/w19-ts", "facts-skip-tree");
    index_dir(&tree.root, &data);
    for kind in ["summary", "imports", "calls", "import-edges"] {
        let (_, line) = run_dir(&tree.root, &data, &["facts", "--kind", kind]);
        let value: Value = serde_json::from_str(&line).expect("json");
        assert!(value["data"].get("source_skipped").is_some(), "{kind}");
        assert!(value["data"].get("build_excluded").is_some(), "{kind}");
    }
}
