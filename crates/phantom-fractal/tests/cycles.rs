#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]
//! `fract cycles` probes (SPEC-w22 G1a, rows G1-1 to G1-10).
//!
//! Every tree is written into a scratch directory and indexed with the
//! binary under test, with `PHANTOM_FRACTAL_DATA` pointed at a scratch data
//! directory, so no probe can touch a live index.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use support::{TempDir, snapshot};

const BIN: &str = env!("CARGO_BIN_EXE_phantom-fractal");

/// A scratch tree and its scratch data directory.
struct Tree {
    _dir: TempDir,
    _data: TempDir,
    root: PathBuf,
}

impl Tree {
    fn new(label: &str) -> Self {
        let dir = TempDir::new(label);
        let data = TempDir::new(&format!("{label}-data"));
        let root = dir.path().join("tree");
        fs::create_dir_all(&root).expect("tree");
        Self {
            _dir: dir,
            _data: data,
            root,
        }
    }

    fn file(self, rel: &str, text: &str) -> Self {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent");
        }
        fs::write(path, text).expect("write");
        self
    }

    /// A Cargo package with one lib target.
    fn rust(self) -> Self {
        self.file(
            "Cargo.toml",
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
    }

    /// A Go module with the conventional dot import of the standard library
    /// left out: these fixtures only use their own packages.
    fn go(self) -> Self {
        self.file("go.mod", "module example.com/probe\n\ngo 1.22\n")
    }

    /// A TypeScript package whose tsconfig resolves `./name` to `name.ts`.
    fn ts(self) -> Self {
        self.file("package.json", r#"{"name":"probe","private":true}"#)
            .file(
                "tsconfig.json",
                r#"{"compilerOptions":{"moduleResolution":"bundler","allowImportingTsExtensions":true}}"#,
            )
    }

    fn data(&self) -> &Path {
        self._data.path()
    }

    fn index(&self) {
        let out = Command::new(BIN)
            .args(["index", "."])
            .current_dir(&self.root)
            .env("PHANTOM_FRACTAL_DATA", self.data())
            .output()
            .expect("index");
        assert!(
            out.status.success(),
            "index: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// `data` of a successful command, asserting the exit code.
    fn ok(&self, args: &[&str]) -> Value {
        let (code, line) = self.run(args);
        assert_eq!(code, Some(0), "{args:?}: {line}");
        let envelope: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(envelope["ok"], true, "{args:?}: {line}");
        envelope["data"].clone()
    }

    fn run(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = Command::new(BIN)
            .args(args)
            .current_dir(&self.root)
            .env("PHANTOM_FRACTAL_DATA", self.data())
            .output()
            .expect("run");
        let stdout = String::from_utf8(out.stdout).expect("utf-8");
        let line = stdout.strip_suffix('\n').unwrap_or(&stdout).to_owned();
        assert!(!line.contains('\n'), "{line}");
        (out.status.code(), line)
    }

    /// Every component's members, as lists of names.
    fn components(&self, args: &[&str]) -> Vec<Vec<String>> {
        let data = self.ok(args);
        data["components"]
            .as_array()
            .expect("components")
            .iter()
            .map(|component| {
                component["nodes"]
                    .as_array()
                    .expect("nodes")
                    .iter()
                    .map(|node| node.as_str().expect("name").to_owned())
                    .collect()
            })
            .collect()
    }
}

/// The witness edges of the first component, as `(src, dst)` pairs.
fn witnesses(data: &Value) -> Vec<(String, String)> {
    data["components"][0]["edges"]
        .as_array()
        .expect("edges")
        .iter()
        .map(|edge| {
            (
                edge["src"].as_str().expect("src").to_owned(),
                edge["dst"].as_str().expect("dst").to_owned(),
            )
        })
        .collect()
}

/// G1-1: two names in one Go `var` spec share the spec's byte span, so the
/// pair is still one AST node's worth of text.
#[test]
fn g1_1_go_multi_name_spec_shares_one_byte_span() {
    let tree = Tree::new("g1-go-spans").go().file(
        "main.go",
        "package main\n\nvar a, b = 1, 2\n\nfunc main() { _, _ = a, b }\n",
    );
    tree.index();
    let data = tree.ok(&["facts", "--kind", "items", "--lang", "go"]);
    let rows: Vec<&Value> = data["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|row| row["name"] == "a" || row["name"] == "b")
        .collect();
    assert_eq!(rows.len(), 2, "{data}");
    assert_eq!(rows[0]["line"], rows[1]["line"], "{data}");
}

/// G1-2: one file can hold two inline modules that import each other, and
/// they stay two nodes: collapsing them to the file's module hides the
/// cycle entirely.
#[test]
fn g1_2_rust_inline_modules_keep_distinct_nodes() {
    let tree = Tree::new("g1-inline").rust().file(
        "src/lib.rs",
        "pub mod a {\n    pub mod b {\n        use super::up;\n        pub fn leaf() { up(); }\n    }\n    use b::leaf;\n    pub fn up() { leaf(); }\n}\n",
    );
    tree.index();
    let data = tree.ok(&["cycles", "--kind", "imports"]);
    assert_eq!(data["count"], 1, "{data}");
    assert_eq!(
        tree.components(&["cycles", "--kind", "imports"]),
        vec![vec!["crate::a".to_owned(), "crate::a::b".to_owned()]],
        "{data}"
    );
    assert_eq!(
        witnesses(&data),
        vec![
            ("crate::a".to_owned(), "crate::a::b".to_owned()),
            ("crate::a::b".to_owned(), "crate::a".to_owned()),
        ],
        "{data}"
    );
}

/// G1-3: two files that import each other are one component of two modules.
/// A two-crate workspace where each crate has a module whose path is
/// `crate`. A graph keyed by that name would fuse the two unrelated modules
/// into one node and report a cycle that is not there; keyed by the stored
/// id they stay two nodes and the answer is no cycle.
#[test]
fn two_crates_with_a_module_named_crate_are_not_a_cycle() {
    let tree = Tree::new("g1-two-crates")
        .file(
            "alpha/Cargo.toml",
            "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .file("alpha/src/lib.rs", "pub fn alpha() -> u8 {\n    1\n}\n")
        .file(
            "beta/Cargo.toml",
            "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .file("beta/src/lib.rs", "pub fn beta() -> u8 {\n    2\n}\n");
    tree.index();
    let data = tree.ok(&["cycles", "--kind", "imports"]);
    assert_eq!(
        data["count"], 0,
        "two same-named modules are not a cycle: {data}"
    );
    assert_eq!(
        data["nodes"].as_u64(),
        Some(2),
        "both `crate` modules are nodes of their own: {data}"
    );
}

/// A path two crates share prints with its package, so the reply never shows
/// two nodes that read alike.
#[test]
fn a_shared_module_path_is_named_with_its_package() {
    let tree = Tree::new("g1-shared-path")
        .file(
            "alpha/Cargo.toml",
            "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .file("alpha/src/lib.rs", "pub mod a;\npub mod b;\n")
        .file(
            "alpha/src/a.rs",
            "use crate::b::leaf;\npub fn top() { leaf(); }\n",
        )
        .file(
            "alpha/src/b.rs",
            "use crate::a::top;\npub fn leaf() { top(); }\n",
        )
        .file(
            "beta/Cargo.toml",
            "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .file("beta/src/lib.rs", "pub fn beta() -> u8 {\n    2\n}\n");
    tree.index();
    let data = tree.ok(&["cycles", "--kind", "imports"]);
    let nodes: Vec<String> = data["components"]
        .as_array()
        .expect("components")
        .iter()
        .flat_map(|component| {
            component["nodes"]
                .as_array()
                .expect("nodes")
                .iter()
                .map(|node| node.as_str().unwrap_or_default().to_owned())
                .collect::<Vec<String>>()
        })
        .collect();
    assert_eq!(nodes.len(), 2, "{data}");
    assert!(
        nodes.iter().any(|node| node.contains("crate::a")),
        "the cycle inside alpha is found: {data}"
    );
    // A path only one package holds stays bare, so a single-crate tree reads
    // exactly as it did.
    assert!(
        !nodes.iter().any(|node| node.contains('@')),
        "no package qualifier is needed here: {data}"
    );
}

#[test]
fn g1_3_rust_cross_file_import_cycle() {
    let tree = Tree::new("g1-rust-xfile")
        .rust()
        .file("src/lib.rs", "pub mod one;\npub mod two;\n")
        .file(
            "src/one.rs",
            "use crate::two::beta;\npub fn alpha() { beta(); }\n",
        )
        .file(
            "src/two.rs",
            "use crate::one::alpha;\npub fn beta() { alpha(); }\n",
        );
    tree.index();
    assert_eq!(
        tree.components(&["cycles", "--kind", "imports"]),
        vec![vec!["crate::one".to_owned(), "crate::two".to_owned()]]
    );
}

/// G1-4: two TypeScript files that import each other are one component, and
/// the nodes are the modules, not the symbols the imports name.
#[test]
fn g1_4_ts_module_import_cycle() {
    let tree = Tree::new("g1-ts-cycle")
        .ts()
        .file(
            "a.ts",
            "import { b } from \"./b\";\nexport function a() { return b(); }\n",
        )
        .file(
            "b.ts",
            "import { a } from \"./a\";\nexport function b() { return a(); }\n",
        );
    tree.index();
    let data = tree.ok(&["cycles", "--kind", "imports"]);
    assert_eq!(data["count"], 1, "{data}");
    let components = tree.components(&["cycles", "--kind", "imports"]);
    assert_eq!(components.len(), 1, "{components:?}");
    assert_eq!(components[0].len(), 2, "{components:?}");
}

/// G1-5: a TypeScript `import type` is a type-only edge, so it is not in the
/// import graph. A type-only pair therefore reports no cycle, and the doc
/// says so rather than leaving it to be rediscovered.
#[test]
fn g1_5_ts_import_type_is_not_an_import_edge() {
    let tree = Tree::new("g1-ts-type")
        .ts()
        .file(
            "a.ts",
            "import type { B } from \"./b\";\nexport interface A { b: B }\n",
        )
        .file(
            "b.ts",
            "import type { A } from \"./a\";\nexport interface B { a: A }\n",
        );
    tree.index();
    let data = tree.ok(&["cycles", "--kind", "imports"]);
    assert_eq!(data["count"], 0, "{data}");
    assert_eq!(data["edges"], 0, "{data}");
    assert_eq!(data["components"], serde_json::json!([]), "{data}");
}

/// G1-6: Go forbids an import cycle, so a two-package tree reports none.
/// The assertion is explicit, so an empty reply is a result and not a bug.
#[test]
fn g1_6_go_imports_report_no_cycle() {
    let tree = Tree::new("g1-go-imports")
        .go()
        .file(
            "main.go",
            "package main\n\nimport \"example.com/probe/lib\"\n\nfunc main() { lib.Use() }\n",
        )
        .file("lib/lib.go", "package lib\n\nfunc Use() {}\n");
    tree.index();
    let data = tree.ok(&["cycles", "--kind", "imports"]);
    assert_eq!(data["count"], 0, "{data}");
    assert_eq!(
        data["components"],
        serde_json::json!([]),
        "an empty reply is the answer: {data}"
    );
}

/// G1-7: Go permits mutual recursion, so the call graph has a real cycle.
#[test]
fn g1_7_go_mutual_recursion_is_a_call_cycle() {
    let tree = Tree::new("g1-go-calls").go().file(
        "lib/lib.go",
        "package lib\n\nfunc Ping(n int) int {\n\tif n == 0 {\n\t\treturn 0\n\t}\n\treturn Pong(n - 1)\n}\n\nfunc Pong(n int) int {\n\tif n == 0 {\n\t\treturn 0\n\t}\n\treturn Ping(n - 1)\n}\n",
    );
    tree.index();
    let data = tree.ok(&["cycles", "--kind", "calls"]);
    assert_eq!(data["count"], 1, "{data}");
    let components = tree.components(&["cycles", "--kind", "calls"]);
    assert_eq!(components.len(), 1, "{components:?}");
    assert_eq!(components[0].len(), 2, "{components:?}");
}

/// G1-8: `impl` and `embeds` are their own edge kinds. A Go interface that
/// embeds a type it also declares produces them; neither may enter the
/// import projection.
#[test]
fn g1_8_impl_and_embeds_never_enter_the_import_graph() {
    let tree = Tree::new("g1-embeds").go().file(
        "lib/lib.go",
        "package lib\n\ntype Inner struct{}\n\nfunc (Inner) Go() {}\n\ntype Outer interface {\n\tInner\n}\n",
    );
    tree.index();
    let facts = tree.ok(&["facts", "--kind", "import-edges"]);
    assert!(
        facts["import_edges"].as_array().expect("rows").is_empty(),
        "no import edge in this tree: {facts}"
    );
    let data = tree.ok(&["cycles", "--kind", "imports"]);
    assert_eq!(data["count"], 0, "{data}");
}

/// G1-10: `cycles` reads only. The repo tree and the index are byte- and
/// mtime-identical after a run.
#[test]
fn g1_10_cycles_writes_nothing() {
    let tree = Tree::new("g1-readonly")
        .rust()
        .file("src/lib.rs", "pub mod one;\npub mod two;\n")
        .file(
            "src/one.rs",
            "use crate::two::beta;\npub fn alpha() { beta(); }\n",
        )
        .file(
            "src/two.rs",
            "use crate::one::alpha;\npub fn beta() { alpha(); }\n",
        );
    tree.index();
    let before_tree = snapshot(&tree.root);
    let before_db = support::database(tree.data());
    for args in [
        &["cycles"][..],
        &["cycles", "--kind", "imports"],
        &["cycles", "--kind", "calls"],
        &["cycles", "--kind", "imports", "--limit", "1"],
        &["cycles", "--kind", "calls", "--exclude-tests"],
    ] {
        tree.ok(args);
    }
    assert_eq!(snapshot(&tree.root), before_tree, "cycles wrote the tree");
    assert_eq!(
        support::database(tree.data()),
        before_db,
        "cycles wrote the index"
    );
}

/// The limit caps the list and says so, and `--max-tokens` fits the reply.
#[test]
fn the_limit_and_the_token_budget_are_reported() {
    let tree = Tree::new("g1-limit")
        .rust()
        .file("src/lib.rs", "pub mod one;\npub mod two;\n")
        .file(
            "src/one.rs",
            "use crate::two::beta;\npub fn alpha() { beta(); }\n",
        )
        .file(
            "src/two.rs",
            "use crate::one::alpha;\npub fn beta() { alpha(); }\n",
        );
    tree.index();
    let over = tree.ok(&["cycles", "--limit", "500"]);
    assert_eq!(over["count"], 1, "{over}");
    let (_, line) = tree.run(&["cycles", "--limit", "500"]);
    let envelope: Value = serde_json::from_str(&line).expect("json");
    assert_eq!(
        envelope["meta"]["limit"],
        serde_json::json!({ "asked": 500, "used": 100 }),
        "{line}"
    );
    // A budget too small for even one component is a named failure, not a
    // silently empty reply.
    let (code, line) = tree.run(&["cycles", "--max-tokens", "1"]);
    assert_eq!(code, Some(1), "{line}");
    let envelope: Value = serde_json::from_str(&line).expect("json");
    let message = envelope["error"]["message"].as_str().expect("message");
    assert!(message.starts_with("budget_too_small"), "{line}");
}

/// An unknown kind is a usage envelope from the handler. A value the
/// argument parser rejects never reaches it: the command exits 1, prints no
/// envelope, and says why on standard error.
#[test]
fn bad_arguments_are_usage_errors_that_run_nothing() {
    let tree = Tree::new("g1-usage")
        .rust()
        .file("src/lib.rs", "pub fn a() {}\n");
    tree.index();
    let (code, line) = tree.run(&["cycles", "--kind", "graph"]);
    assert_eq!(code, Some(1), "{line}");
    let envelope: Value = serde_json::from_str(&line).expect("json");
    assert_eq!(envelope["error"]["kind"], "usage", "{line}");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .is_some_and(|text| text.contains("imports or calls")),
        "{line}"
    );

    for args in [
        &["cycles", "--limit", "0"][..],
        &["cycles", "--max-tokens", "0"],
        &["cycles", "--min-confidence", "2"],
        &["cycles", "--kind", "graph", "--limit", "0"],
    ] {
        let out = Command::new(BIN)
            .args(args)
            .current_dir(&tree.root)
            .env("PHANTOM_FRACTAL_DATA", tree.data())
            .output()
            .expect("run");
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?} printed an envelope");
        assert!(
            !out.stderr.is_empty(),
            "{args:?} printed no reason on stderr"
        );
    }
}
