//! Seam 1 `fract order --diff` probes (SPEC-w19 G2b).
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

mod support;

use std::fs;
use std::process::Command;

use serde_json::Value;
use support::{HEAD, Repo, Script, TempDir, copy_fixture, history};

const BIN: &str = env!("CARGO_BIN_EXE_phantom-fractal");

const NOT_GIT_ORDER: &str = "{\"ok\":false,\"data\":null,\"error\":{\"kind\":\"usage\",\"message\":\"order --diff needs a git root: the indexed tree is not the top of a git work tree\",\"exit\":1},\"schema\":1}";

struct World {
    repo: Repo,
    data: TempDir,
}

impl World {
    fn history() -> Self {
        let world = Self {
            repo: Repo::new("order", &history()),
            data: TempDir::new("order-data"),
        };
        world.index();
        world
    }

    fn index(&self) {
        let output = Command::new(BIN)
            .args(["index", "."])
            .current_dir(&self.repo.root)
            .env("PHANTOM_FRACTAL_DATA", self.data.path())
            .output()
            .expect("index");
        assert!(output.status.success(), "{:?}", output.stderr);
    }

    fn line(&self, args: &[&str]) -> (Option<i32>, String) {
        let output = Command::new(BIN)
            .args(args)
            .current_dir(&self.repo.root)
            .env("PHANTOM_FRACTAL_DATA", self.data.path())
            .output()
            .expect("run");
        let stdout = String::from_utf8(output.stdout).expect("utf-8");
        let line = stdout.strip_suffix('\n').unwrap_or(&stdout).to_owned();
        assert!(!line.contains('\n'), "{line}");
        (output.status.code(), line)
    }

    fn ok_data(&self, args: &[&str]) -> Value {
        let (code, line) = self.line(args);
        assert_eq!(code, Some(0), "{args:?}: {line}");
        let envelope: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(envelope["ok"], true);
        envelope["data"].clone()
    }

    fn parse(&self, line: &str) -> Value {
        serde_json::from_str(line).expect("json")
    }
}

fn locks(data: &Value) {
    assert_eq!(data["advisory_only"], true);
    assert_eq!(data["tests_are"], "lower_bound");
    assert_eq!(data["mutants"], "not_selected");
    assert!(data.get("mutants").and_then(|v| v.as_array()).is_none());
}

#[test]
fn s1_not_git_exits_non_zero_without_ordered_lists() {
    let dir = TempDir::new("order-nogit");
    let root = dir.path().join("tree");
    let data = TempDir::new("order-nogit-data");
    copy_fixture("graph", &root);
    let output = Command::new(BIN)
        .args(["index", "."])
        .current_dir(&root)
        .env("PHANTOM_FRACTAL_DATA", data.path())
        .output()
        .expect("index");
    assert!(output.status.success());
    let output = Command::new(BIN)
        .args(["order", "--diff"])
        .current_dir(&root)
        .env("PHANTOM_FRACTAL_DATA", data.path())
        .output()
        .expect("order");
    assert_ne!(output.status.code(), Some(0));
    let line = String::from_utf8(output.stdout).expect("utf-8");
    assert_eq!(line.trim_end_matches('\n'), NOT_GIT_ORDER);
}

#[test]
fn s1_stale_fail_closed_and_allow_stale() {
    let world = World::history();
    let (code, line) = world.line(&["order", "--diff"]);
    assert_eq!(code, Some(0), "{line}");
    locks(&world.parse(&line)["data"]);
    fs::write(world.repo.root.join("src/lib.rs"), "// touch\n").expect("write");
    let (stale_code, stale_line) = world.line(&["order", "--diff"]);
    assert_ne!(stale_code, Some(0), "{stale_line}");
    let stale = world.parse(&stale_line);
    assert_eq!(stale["ok"], true);
    let stale_data = &stale["data"];
    locks(stale_data);
    assert!(stale_data.get("tests").is_none());
    assert!(stale_data.get("packages").is_none());
    assert!(stale_data.get("affected_files").is_none());
    let (ok_code, ok_line) = world.line(&["order", "--diff", "--allow-stale"]);
    assert_eq!(ok_code, Some(0), "{ok_line}");
    let allow = world.parse(&ok_line)["data"].clone();
    locks(&allow);
    assert!(
        allow["stale"].as_bool() == Some(true)
            || allow["reasons"]
                .as_array()
                .is_some_and(|rs| rs.iter().any(|r| r["reason"] == "stale_index"))
    );
    assert!(allow.get("tests").is_some());
}

#[test]
fn s1_manifest_fail_closed() {
    let world = World::history();
    fs::write(
        world.repo.root.join("Cargo.toml"),
        "[package]\nname = \"history\"\nversion = \"9.9.9\"\n",
    )
    .expect("write");
    let (code, line) = world.line(&["order", "--diff"]);
    assert_ne!(code, Some(0), "{line}");
    let allow = world.ok_data(&["order", "--diff", "--allow-stale"]);
    locks(&allow);
    assert!(
        allow["reasons"]
            .as_array()
            .is_some_and(|rs| rs.iter().any(|r| r["reason"] == "manifest_changed"))
    );
}

#[test]
fn s1_nonsymbol_changed_files_without_mutants() {
    let world = World::history();
    let note = world.repo.root.join("docs/note.md");
    fs::create_dir_all(note.parent().expect("parent")).expect("mkdir");
    fs::write(&note, "# note\n").expect("write");
    world.repo.git(&["add", "docs/note.md"], None);
    world.repo.git(&["commit", "-qm", "add note"], None);
    fs::write(&note, "# note edited\n").expect("write");
    let (code, stale_line) = world.line(&["order", "--diff"]);
    assert_ne!(code, Some(0), "{stale_line}");
    let blocked = world.parse(&stale_line)["data"].clone();
    locks(&blocked);
    assert_eq!(blocked["exact"], false);
    assert!(blocked.get("tests").is_none());
    assert!(blocked.get("packages").is_none());
    assert!(blocked.get("affected_files").is_none());
    let data = world.ok_data(&["order", "--diff", "--allow-stale"]);
    locks(&data);
    assert_eq!(data["exact"], false);
    assert!(
        data["reasons"]
            .as_array()
            .is_some_and(|rs| rs.iter().any(|r| r["reason"] == "unindexed_changes"))
    );
    let paths: Vec<_> = data["changed_files"]
        .as_array()
        .expect("changed_files")
        .iter()
        .filter_map(|row| row["path"].as_str())
        .collect();
    assert!(paths.iter().any(|p| p.contains("docs/note.md")));
}

#[test]
fn s1_go_path_uses_import_path() {
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/go-testpkg");
    let paths = [
        "go.mod",
        "internal/calc/calc.go",
        "internal/calc/calc_external_test.go",
        "internal/calc/calc_internal_test.go",
        "internal/calc/impl_darwin.go",
        "internal/calc/impl_linux.go",
        "internal/calc/tagged.go",
    ];
    let files: Vec<(&str, String)> = paths
        .into_iter()
        .map(|path| {
            let body = fs::read_to_string(fixture.join(path)).expect("fixture");
            (path, body)
        })
        .collect();
    let mut script = support::Script::default();
    script.commit(HEAD, &files);
    let git = Repo::new("order-go", &script);
    let data = TempDir::new("order-go-data");
    Command::new(BIN)
        .args(["index", "."])
        .current_dir(&git.root)
        .env("PHANTOM_FRACTAL_DATA", data.path())
        .output()
        .expect("index");
    let calc = git.root.join("internal/calc/calc.go");
    let body = fs::read_to_string(&calc).expect("calc");
    fs::write(&calc, body.replace("return a + b", "return a + b + 1")).expect("write");
    let out = Command::new(BIN)
        .args(["order", "--diff", "--allow-stale"])
        .current_dir(&git.root)
        .env("PHANTOM_FRACTAL_DATA", data.path())
        .output()
        .expect("order");
    assert!(out.status.success(), "{:?}", out.stderr);
    let envelope: Value = serde_json::from_slice(&out.stdout).expect("json");
    let tests = envelope["data"]["tests"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let row = tests
        .iter()
        .find(|row| row.get("import_path").is_some())
        .unwrap_or_else(|| panic!("no go test rows: {envelope}"));
    assert_ne!(
        row["package_name"].as_str(),
        row["import_path"].as_str(),
        "{row}"
    );
    if tests.len() > 1 {
        let capped = Command::new(BIN)
            .args(["order", "--diff", "--allow-stale", "--limit", "1"])
            .current_dir(&git.root)
            .env("PHANTOM_FRACTAL_DATA", data.path())
            .output()
            .expect("order cap");
        let capped: Value = serde_json::from_slice(&capped.stdout).expect("json");
        assert_eq!(capped["data"]["truncated"], true);
        assert_eq!(capped["data"]["tests"].as_array().map(Vec::len), Some(1));
    }
}

#[test]
fn s1_sort_is_byte_stable() {
    let world = World::history();
    let (_, a) = world.line(&["order", "--diff", "--allow-stale"]);
    let (_, b) = world.line(&["order", "--diff", "--allow-stale"]);
    assert_eq!(a, b);
    assert!(!a.contains("/Users/"));
}

#[test]
fn s1_limit_cap_records_meta_and_truncated() {
    let world = World::history();
    let envelope = world.parse(
        &world
            .line(&["order", "--diff", "--allow-stale", "--limit", "2000"])
            .1,
    );
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["meta"]["limit"]["asked"], 2000);
    assert_eq!(envelope["meta"]["limit"]["used"], 1000);
    assert!(envelope["data"].get("truncated").is_none());
}

#[test]
fn s1_limit_at_cap_omits_false_truncation_when_under_fill() {
    let world = World::history();
    let full = world.ok_data(&["order", "--diff", "--allow-stale", "--limit", "1000"]);
    let tests = full["tests"].as_array().expect("tests").len();
    assert!(tests <= 1000);
    assert!(full.get("truncated").is_none());
    if tests > 0 {
        let limit = tests.to_string();
        let exact = world.ok_data(&["order", "--diff", "--allow-stale", "--limit", &limit]);
        assert_eq!(exact["tests"].as_array().expect("tests").len(), tests);
        assert!(exact.get("truncated").is_none());
    }
    let baseline = world.ok_data(&["order", "--diff", "--allow-stale"]);
    let count = baseline["tests"].as_array().map_or(0, Vec::len);
    if count > 2 {
        let cut = world.ok_data(&["order", "--diff", "--allow-stale", "--limit", "2"]);
        assert_eq!(cut["tests"].as_array().map_or(0, Vec::len), 2);
        assert_eq!(cut["truncated"], true);
    }
}

#[test]
fn s1_limit_truncates_when_tests_exceed_cap() {
    let mut script = Script::default();
    const LIB: &str = "pub fn work() -> u32 { 1 }\n\n#[test]\nfn t1() { assert_eq!(work(), 1); }\n\n#[test]\nfn t2() { assert_eq!(work(), 1); }\n\n#[test]\nfn t3() { assert_eq!(work(), 1); }\n";
    let files = [
        (
            "Cargo.toml",
            "[package]\nname = \"order-cap\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        ("src/lib.rs", LIB),
    ];
    let borrowed: Vec<(&str, String)> = files
        .iter()
        .map(|(path, body)| (*path, body.to_string()))
        .collect();
    script.commit(HEAD, &borrowed);
    let repo = Repo::new("order-cap", &script);
    let data_dir = TempDir::new("order-cap-data");
    Command::new(BIN)
        .args(["index", "."])
        .current_dir(&repo.root)
        .env("PHANTOM_FRACTAL_DATA", data_dir.path())
        .output()
        .expect("index");
    let lib_path = repo.root.join("src/lib.rs");
    fs::write(
        &lib_path,
        LIB.replace("pub fn work() -> u32 { 1 }", "pub fn work() -> u32 { 2 }"),
    )
    .expect("write");
    let out = Command::new(BIN)
        .args(["order", "--diff", "--allow-stale", "--limit", "1"])
        .current_dir(&repo.root)
        .env("PHANTOM_FRACTAL_DATA", data_dir.path())
        .output()
        .expect("order");
    assert!(out.status.success(), "{:?}", out.stderr);
    let envelope: Value = serde_json::from_slice(&out.stdout).expect("json");
    let data = envelope["data"].clone();
    assert_eq!(data["tests"].as_array().map_or(0, Vec::len), 1);
    assert_eq!(data["truncated"], true);
    let exact = Command::new(BIN)
        .args(["order", "--diff", "--allow-stale", "--limit", "3"])
        .current_dir(&repo.root)
        .env("PHANTOM_FRACTAL_DATA", data_dir.path())
        .output()
        .expect("order exact");
    assert!(exact.status.success(), "{:?}", exact.stderr);
    let exact_data = serde_json::from_slice::<Value>(&exact.stdout).expect("json")["data"].clone();
    assert_eq!(exact_data["tests"].as_array().map_or(0, Vec::len), 3);
    assert!(exact_data.get("truncated").is_none());
}

#[test]
fn order_max_tokens_sheds_and_records_tokens() {
    let world = World::history();
    let max = 200_u64;
    let data = world.ok_data(&[
        "order",
        "--diff",
        "--allow-stale",
        "--max-tokens",
        &max.to_string(),
    ]);
    let tokens = data["tokens"].as_object().expect("tokens");
    assert_eq!(tokens["max"], max);
    assert!(tokens["used"].as_u64().unwrap_or(0) <= max);
    assert!(tokens.get("omitted").is_some());
}

#[test]
fn s1_rust_lib_test_is_lib_not_integration() {
    let mut script = Script::default();
    let files = [
        (
            "Cargo.toml",
            "[package]\nname = \"order-lib-test\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        (
            "src/lib.rs",
            "pub fn work() -> u32 { 1 }\n\n#[test]\nfn unit_in_lib() {\n    assert_eq!(work(), 1);\n}\n",
        ),
    ];
    let borrowed: Vec<(&str, String)> = files
        .iter()
        .map(|(path, body)| (*path, body.to_string()))
        .collect();
    script.commit(HEAD, &borrowed);
    let repo = Repo::new("order-rust-lib", &script);
    let data = TempDir::new("order-rust-lib-data");
    Command::new(BIN)
        .args(["index", "."])
        .current_dir(&repo.root)
        .env("PHANTOM_FRACTAL_DATA", data.path())
        .output()
        .expect("index");
    let lib = repo.root.join("src/lib.rs");
    let body = fs::read_to_string(&lib).expect("lib");
    fs::write(
        &lib,
        body.replace("pub fn work() -> u32 { 1 }", "pub fn work() -> u32 { 2 }"),
    )
    .expect("write");
    let out = Command::new(BIN)
        .args(["order", "--diff", "--allow-stale"])
        .current_dir(&repo.root)
        .env("PHANTOM_FRACTAL_DATA", data.path())
        .output()
        .expect("order");
    assert!(out.status.success(), "{:?}", out.stderr);
    let envelope: Value = serde_json::from_slice(&out.stdout).expect("json");
    let data = envelope["data"].clone();
    locks(&data);
    let row = data["tests"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["name"] == "unit_in_lib"))
        .unwrap_or_else(|| panic!("no lib unit test: {data}"));
    assert_eq!(row["target_kind"], "lib");
    assert_ne!(row["target_kind"], "test");
}

#[test]
fn s1_ts_it_empty_tests_but_test_file_in_changed_files() {
    let mut script = Script::default();
    let files = [
        (
            "package.json",
            "{\n  \"name\": \"order-ts-it\",\n  \"private\": true,\n  \"type\": \"module\"\n}\n",
        ),
        (
            "tsconfig.json",
            "{\n  \"compilerOptions\": { \"moduleResolution\": \"bundler\" },\n  \"include\": [\"src\"]\n}\n",
        ),
        (
            "src/util.ts",
            "export function target() {\n  return 1;\n}\n",
        ),
        (
            "src/util.test.ts",
            "import { target } from \"./util.js\";\nit(\"checks\", () => {\n  target();\n});\n",
        ),
    ];
    let borrowed: Vec<(&str, String)> = files
        .iter()
        .map(|(path, body)| (*path, body.to_string()))
        .collect();
    script.commit(HEAD, &borrowed);
    let repo = Repo::new("order-ts-it", &script);
    let data = TempDir::new("order-ts-it-data");
    Command::new(BIN)
        .args(["index", "."])
        .current_dir(&repo.root)
        .env("PHANTOM_FRACTAL_DATA", data.path())
        .output()
        .expect("index");
    let util = repo.root.join("src/util.ts");
    let test = repo.root.join("src/util.test.ts");
    fs::write(&util, "export function target() {\n  return 2;\n}\n").expect("util");
    fs::write(
        &test,
        "import { target } from \"./util.js\";\nit(\"checks\", () => {\n  target();\n});\n// touch\n",
    )
    .expect("test");
    let out = Command::new(BIN)
        .args(["order", "--diff", "--allow-stale"])
        .current_dir(&repo.root)
        .env("PHANTOM_FRACTAL_DATA", data.path())
        .output()
        .expect("order");
    assert!(out.status.success(), "{:?}", out.stderr);
    let envelope: Value = serde_json::from_slice(&out.stdout).expect("json");
    let data = &envelope["data"];
    locks(data);
    assert_eq!(data["tests"].as_array().map(Vec::len), Some(0));
    let paths: Vec<_> = data["changed_files"]
        .as_array()
        .expect("changed_files")
        .iter()
        .filter_map(|row| row["path"].as_str())
        .collect();
    assert!(paths.iter().any(|p| p.contains("util.test.ts")));
}

#[test]
fn s1_sort_orders_same_depth_tests_by_path() {
    let world = World::history();
    let data = world.ok_data(&["order", "--diff", "--allow-stale"]);
    let tests = data["tests"].as_array().expect("tests");
    for window in tests.windows(2) {
        let left = &window[0];
        let right = &window[1];
        if left["depth"] == right["depth"] && left["reason_tier"] == right["reason_tier"] {
            assert!(left["path"].as_str() <= right["path"].as_str());
        }
    }
}

#[test]
fn impact_diff_bytes_unchanged_after_order() {
    let world = World::history();
    let (_, baseline) = world.line(&["impact", "--diff"]);
    let _ = world.line(&["order", "--diff", "--allow-stale"]);
    let (_, again) = world.line(&["impact", "--diff"]);
    assert_eq!(baseline, again);
}
