//! `fract graph`: the shared snapshot, its exact edges, dispatch tiers,
//! aggregation, focus, truncation, staleness, determinism, and the shared
//! type's own deserializer.
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicU32, Ordering};
mod support;
const BIN: &str = env!("CARGO_BIN_EXE_fract");
/// A fresh directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);
impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "phantom-fractal-graph-{label}-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path.canonicalize().expect("canonical temp dir"))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
/// One exit code and stdout.
struct Run {
    code: Option<i32>,
    stdout: String,
}
impl Run {
    /// The one envelope line, parsed.
    fn envelope(&self) -> Value {
        let line = self.stdout.strip_suffix('\n').expect("one line");
        assert!(!line.contains('\n'), "{line}");
        serde_json::from_str(line).expect("envelope")
    }
    /// The success `data`.
    fn data(&self) -> Value {
        assert_eq!(self.code, Some(0), "{}", self.stdout);
        let envelope = self.envelope();
        assert_eq!(envelope["ok"], true, "{envelope}");
        envelope["data"].clone()
    }
}
/// A tree and the data directory it is indexed into.
struct World {
    tree: TempDir,
    data: TempDir,
}
impl World {
    /// A package with `files` written under the tree, then indexed.
    fn new(label: &str, files: &[(&str, &str)]) -> Self {
        let world = Self {
            tree: TempDir::new(label),
            data: TempDir::new("data"),
        };
        for (path, text) in files {
            let target = world.tree.path().join(path);
            fs::create_dir_all(target.parent().expect("parent")).expect("create dir");
            fs::write(&target, text).expect("write file");
        }
        let run = world.run(&["index", "."]);
        assert_eq!(run.code, Some(0), "{}", run.stdout);
        world
    }
    fn run(&self, args: &[&str]) -> Run {
        run_in(self.tree.path(), self.data.path(), args)
    }
    fn graph(&self, args: &[&str]) -> Value {
        let mut full = vec!["graph"];
        full.extend_from_slice(args);
        self.run(&full).data()
    }
}
fn run_in(cwd: &Path, data: &Path, args: &[&str]) -> Run {
    let output = Command::new(BIN)
        .args(args)
        .current_dir(cwd)
        .env("PHANTOM_FRACTAL_DATA", data)
        .output()
        .expect("run binary");
    Run {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).expect("utf-8 stdout"),
    }
}
/// The node ids of `data.nodes`.
fn node_ids(data: &Value) -> Vec<String> {
    data["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|node| node["id"].as_str().expect("id").to_owned())
        .collect()
}
/// The edge whose `src` and `dst` both contain `from` and `to`.
fn edge<'a>(data: &'a Value, from: &str, to: &str) -> &'a Value {
    data["edges"]
        .as_array()
        .expect("edges")
        .iter()
        .find(|edge| {
            let src = edge["src"].as_str().expect("src");
            let dst = edge["dst"].as_str().expect("dst");
            src.contains(from) && dst.contains(to)
        })
        .unwrap_or_else(|| panic!("no edge {from} -> {to}: {}", data["edges"]))
}
/// The `reasons` names of a reply.
fn reason_names(data: &Value) -> Vec<String> {
    data["reasons"]
        .as_array()
        .expect("reasons")
        .iter()
        .map(|reason| reason["reason"].as_str().expect("reason").to_owned())
        .collect()
}

/// A bin package whose focused symbols make calls the index never placed: a
/// `dyn` trait call with two impls, a full-path trait call, and a call in a
/// const initialiser. No symbol is `pub`, so nothing reports external users.
fn rust_unplaced() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "Cargo.toml",
            "[package]\nname = \"unplaced\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        (
            "src/main.rs",
            "mod tr;\nmod caller;\nmod ufcs;\nmod a;\nmod init;\n\nfn main() {\n    caller::amb(&tr::A);\n}\n",
        ),
        (
            "src/tr.rs",
            "pub(crate) trait Tr {\n    fn m(&self);\n}\npub(crate) struct A;\nimpl Tr for A {\n    fn m(&self) {}\n}\npub(crate) struct B;\nimpl Tr for B {\n    fn m(&self) {}\n}\n",
        ),
        (
            "src/caller.rs",
            "use crate::tr::Tr;\n\npub(crate) fn amb(x: &dyn Tr) {\n    x.m();\n    x.nope();\n}\n",
        ),
        (
            "src/ufcs.rs",
            "use crate::tr::{A, Tr};\n\npub(crate) fn via_path() {\n    let s = A;\n    crate::tr::Tr::m(&s);\n}\n",
        ),
        ("src/a.rs", "pub(crate) fn k() -> i32 {\n    1\n}\n"),
        ("src/init.rs", "const C: i32 = crate::a::k();\n"),
    ]
}

/// Macro-token callers at 0.99 for graph/impact honesty (W17 P2).
fn rust_macro_honesty() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "Cargo.toml",
            "# Macro-token honesty (W17 P2). Never built or run.\n[package]\nname = \"macro-honesty\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        ),
        (
            "src/lib.rs",
            "mod a;\nmod mac;\n\npub fn drive() {\n    mac::mac();\n}\n",
        ),
        (
            "src/a.rs",
            "pub(crate) fn x() -> i32 {\n    1\n}\n\npub(crate) fn y() -> i32 {\n    2\n}\n",
        ),
        (
            "src/mac.rs",
            "macro_rules! ignore {\n    ($($t:tt)*) => {};\n}\n\npub(crate) fn mac() {\n    ignore!(crate::a::y());\n    let _ = stringify!(crate::a::x());\n}\n",
        ),
    ]
}

/// A Go package whose focused function calls an anonymous interface method
/// that the index never placed.
fn go_unplaced() -> Vec<(&'static str, &'static str)> {
    vec![
        ("go.mod", "module amb\n\ngo 1.22\n"),
        (
            "amb/amb.go",
            "package amb\n\ntype Shape interface{ Area() int }\n\ntype Sq struct{}\n\nfunc (s Sq) Area() int { return 1 }\n\ntype Ci struct{}\n\nfunc (c Ci) Area() int { return 2 }\n\nfunc Amb2(x interface{ Area() int }) int { return x.Area() }\n",
        ),
    ]
}

/// A bin package whose `main.rs` calls `a.rs` three times, once by a tier
/// below path-exact, and a method through a dispatch tier.
fn rust_calls() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "Cargo.toml",
            "[package]\nname = \"calls\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        (
            "src/main.rs",
            "mod a;\nmod disp;\n\nfn main() {\n    crate::a::x();\n    crate::a::y();\n    a::z();\n    disp::caller(&disp::S);\n}\n",
        ),
        ("src/a.rs", "pub fn x() {}\npub fn y() {}\npub fn z() {}\n"),
        (
            "src/disp.rs",
            "pub struct S;\n\nimpl S {\n    pub fn m(&self) {}\n}\n\npub fn caller(s: &S) {\n    s.m();\n}\n",
        ),
    ]
}
/// A Go module with a local call, and an interface method call.
fn go_calls() -> Vec<(&'static str, &'static str)> {
    vec![
        ("go.mod", "module calls\n\ngo 1.22\n"),
        (
            "shapes/a.go",
            "package shapes\n\nfunc Direct() int { return Helper() }\n",
        ),
        (
            "shapes/b.go",
            "package shapes\n\nfunc Helper() int { return 2 }\n",
        ),
        (
            "shapes/iface.go",
            "package shapes\n\ntype Shape interface{ Area() int }\n\ntype Sq struct{}\n\nfunc (s Sq) Area() int { return 1 }\n\nfunc Use(s Shape) int { return s.Area() }\n",
        ),
    ]
}
/// A bin package whose files call the next one: a -> b -> c -> d. No
/// symbol is `pub` outside the crate, so nothing reports external users.
fn rust_bin_chain() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "Cargo.toml",
            "[package]\nname = \"chain\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        (
            "src/main.rs",
            "mod a;\nmod b;\nmod c;\nmod d;\n\nfn main() {\n    a::f_a();\n}\n",
        ),
        ("src/a.rs", "pub(crate) fn f_a() { crate::b::f_b(); }\n"),
        ("src/b.rs", "pub(crate) fn f_b() { crate::c::f_c(); }\n"),
        ("src/c.rs", "pub(crate) fn f_c() { crate::d::f_d(); }\n"),
        ("src/d.rs", "pub(crate) fn f_d() {}\n"),
    ]
}
/// A lib package whose files call the next one: a -> b -> c -> d.
fn rust_chain() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "Cargo.toml",
            "[package]\nname = \"chain\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\n"),
        ("src/a.rs", "pub fn f_a() { crate::b::f_b(); }\n"),
        ("src/b.rs", "pub fn f_b() { crate::c::f_c(); }\n"),
        ("src/c.rs", "pub fn f_c() { crate::d::f_d(); }\n"),
        ("src/d.rs", "pub fn f_d() {}\n"),
    ]
}

#[test]
fn rust_exact_dispatch_and_file_aggregation() {
    let world = World::new("rust-calls", &rust_calls());
    let symbols = world.graph(&["--kind", "symbol"]);
    let exact = edge(&symbols, "#main#function#0", "#x#function#0");
    assert_eq!(
        exact["exact"], true,
        "a path-exact call is an exact edge: {exact}"
    );
    assert_eq!(exact["confidence"], 1.0);
    assert!(
        exact.get("reasons").is_none(),
        "an exact edge carries no reasons"
    );
    let dispatch = edge(&symbols, "#caller#function#0", "::m#method#0");
    assert_eq!(
        dispatch["exact"], false,
        "a dispatch tier is never exact: {dispatch}"
    );
    assert_eq!(
        dispatch["reasons"],
        serde_json::json!(["typed-method"]),
        "{dispatch}"
    );
    assert!(dispatch["confidence"].as_f64().expect("confidence") < 1.0);

    let files = world.graph(&["--kind", "file"]);
    let bundle = edge(&files, "src/main.rs", "src/a.rs");
    assert_eq!(
        bundle["weight"], 3,
        "three symbol edges between the files: {bundle}"
    );
    assert_eq!(
        bundle["exact"], true,
        "one exact edge makes the bundle exact"
    );
    assert_eq!(bundle["reasons"], serde_json::json!(["local"]));
    let dispatch_file = edge(&files, "src/main.rs", "src/disp.rs");
    assert_eq!(dispatch_file["exact"], false);
    assert_eq!(dispatch_file["weight"], 1);
    assert!(
        dispatch_file.get("confidence").is_none(),
        "a file edge has no one confidence"
    );
}

#[test]
fn go_exact_and_interface_dispatch_edges() {
    let world = World::new("go-calls", &go_calls());
    let symbols = world.graph(&["--kind", "symbol"]);
    let exact = edge(&symbols, "#Direct#function#0", "#Helper#function#0");
    assert_eq!(
        exact["exact"], true,
        "a local call is an exact edge: {exact}"
    );
    assert_eq!(exact["confidence"], 1.0);
    let dispatch = edge(&symbols, "#Use#function#0", "::Area#method#0");
    assert_eq!(
        dispatch["exact"], false,
        "interface dispatch is never exact: {dispatch}"
    );
    assert_eq!(
        dispatch["confidence"], 1.0,
        "the store may still score it 1.0"
    );
    assert_eq!(
        dispatch["reasons"],
        serde_json::json!(["interface-method"]),
        "{dispatch}"
    );
    let files = world.graph(&["--kind", "file"]);
    let bundle = edge(&files, "shapes/a.go", "shapes/b.go");
    assert_eq!(bundle["weight"], 1);
    assert_eq!(bundle["exact"], true);
    assert!(reason_names(&symbols).contains(&"interface_dispatch".to_owned()));
    assert_eq!(symbols["exact"], false);
}

#[test]
fn focus_and_depth_bound_the_neighbourhood() {
    let world = World::new("chain", &rust_chain());
    let one = world.graph(&["--focus", "src/b.rs"]);
    assert_eq!(
        node_ids(&one),
        ["src/a.rs", "src/b.rs", "src/c.rs"],
        "one hop in both directions"
    );
    let pairs: Vec<(String, String)> = one["edges"]
        .as_array()
        .expect("edges")
        .iter()
        .map(|edge| {
            (
                edge["src"].as_str().expect("src").to_owned(),
                edge["dst"].as_str().expect("dst").to_owned(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        [
            ("src/a.rs".to_owned(), "src/b.rs".to_owned()),
            ("src/b.rs".to_owned(), "src/c.rs".to_owned()),
        ],
        "no edge leaves the neighbourhood"
    );
    let two = world.graph(&["--focus", "./src/b.rs", "--depth", "2"]);
    assert_eq!(
        node_ids(&two),
        ["src/a.rs", "src/b.rs", "src/c.rs", "src/d.rs"]
    );
    let far = world.graph(&["--focus", "src/a.rs", "--depth", "1"]);
    assert_eq!(node_ids(&far), ["src/a.rs", "src/b.rs"]);
    let symbols = world.graph(&["--kind", "symbol", "--focus", "f_b", "--depth", "1"]);
    let ids = node_ids(&symbols);
    assert_eq!(ids.len(), 3, "{ids:?}");
    assert!(ids.iter().any(|id| id.contains("#f_a#")));
    assert!(ids.iter().any(|id| id.contains("#f_b#")));
    assert!(ids.iter().any(|id| id.contains("#f_c#")));
    let missing = world.run(&["graph", "--focus", "nope.rs"]);
    assert_eq!(missing.code, Some(3), "a path no index holds is not_found");
    assert_eq!(missing.envelope()["error"]["kind"], "not_found");
}

#[test]
fn truncation_keeps_the_highest_ranked_and_is_inexact() {
    let world = World::new("truncate", &rust_chain());
    let data = world.graph(&["--max-nodes", "2"]);
    assert_eq!(data["truncated"], true);
    assert_eq!(node_ids(&data).len(), 2);
    assert_eq!(data["exact"], false);
    assert!(
        reason_names(&data).contains(&"truncated".to_owned()),
        "{data}"
    );
    let kept = node_ids(&data);
    for edge in data["edges"].as_array().expect("edges") {
        assert!(kept.contains(&edge["src"].as_str().expect("src").to_owned()));
        assert!(kept.contains(&edge["dst"].as_str().expect("dst").to_owned()));
    }
    let whole = world.graph(&[]);
    assert_eq!(whole["truncated"], false);
    assert_eq!(node_ids(&whole).len(), 5, "Cargo.toml and four sources");
    // A cap equal to the node count does not truncate.
    let exact_cap = world.graph(&["--max-nodes", "5"]);
    assert_eq!(exact_cap["truncated"], false);
    assert!(!reason_names(&exact_cap).contains(&"truncated".to_owned()));
    let degrees: Vec<(String, u64)> = whole["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|node| {
            (
                node["id"].as_str().expect("id").to_owned(),
                node["degree"].as_u64().expect("degree"),
            )
        })
        .collect();
    assert_eq!(
        degrees,
        [
            ("src/a.rs".to_owned(), 1),
            ("src/b.rs".to_owned(), 2),
            ("src/c.rs".to_owned(), 2),
            ("src/d.rs".to_owned(), 1),
            ("src/lib.rs".to_owned(), 0),
        ],
        "degree counts the returned edges"
    );
}

#[test]
fn a_stale_index_reports_stale_and_unindexed_changes() {
    let mut script = support::Script::default();
    let files: Vec<(String, String)> = rust_bin_chain()
        .iter()
        .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
        .collect();
    let borrowed: Vec<(&str, String)> = files
        .iter()
        .map(|(path, text)| (path.as_str(), text.clone()))
        .collect();
    script.commit(support::HEAD, &borrowed);
    let repo = support::Repo::new("graph-stale", &script);
    let data = TempDir::new("data");
    let index = run_in(&repo.root, data.path(), &["index", "."]);
    assert_eq!(index.code, Some(0), "{}", index.stdout);
    let before = run_in(&repo.root, data.path(), &["graph"]);
    assert_eq!(before.code, Some(0), "{}", before.stdout);
    assert_eq!(
        before.data()["generated_at"],
        "2025-06-15T15:06:40Z",
        "generated_at is the indexed commit's time"
    );
    assert_eq!(before.data()["exact"], true, "a fresh index is exact");

    // A new symbol in the work tree is a change the index does not hold.
    let lib = repo.root.join("src/d.rs");
    let mut text = fs::read_to_string(&lib).expect("read d.rs");
    text.push_str("pub fn fresh_one() {}\n");
    fs::write(&lib, text).expect("write d.rs");
    let after = run_in(&repo.root, data.path(), &["graph"]);
    assert_eq!(after.code, Some(0), "{}", after.stdout);
    let envelope = after.envelope();
    assert_eq!(envelope["meta"]["stale"], true, "{envelope}");
    let data = after.data();
    assert_eq!(data["exact"], false);
    let reasons = reason_names(&data);
    assert!(reasons.contains(&"stale_index".to_owned()), "{reasons:?}");
    assert!(
        reasons.contains(&"unindexed_changes".to_owned()),
        "{reasons:?}"
    );
}

#[test]
fn the_same_index_gives_the_same_bytes() {
    let world = World::new("determinism", &rust_chain());
    let first = world.run(&["graph", "--kind", "symbol"]);
    let second = world.run(&["graph", "--kind", "symbol"]);
    assert_eq!(first.code, Some(0));
    assert_eq!(
        first.stdout, second.stdout,
        "an unchanged index, the same bytes"
    );
    let data = first.data();
    assert_eq!(data["generated_at"], "1970-01-01T00:00:00Z");
    assert_eq!(
        data["vault"],
        world
            .tree
            .path()
            .file_name()
            .expect("name")
            .to_string_lossy()
            .as_ref()
    );
    let ids = node_ids(&data);
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted, "nodes are sorted by id");
}

#[test]
fn the_reply_data_deserializes_into_the_shared_snapshot() {
    let world = World::new("shared-type", &rust_calls());
    for kind in ["file", "symbol"] {
        let data = world.graph(&["--kind", kind]);
        let snapshot: lapis_graph::GraphSnapshot =
            serde_json::from_value(data.clone()).expect("the shared type reads the reply");
        assert!(!snapshot.nodes.is_empty(), "{kind}");
        assert!(!snapshot.edges.is_empty(), "{kind}");
        assert_eq!(
            snapshot.nodes.len(),
            data["nodes"].as_array().expect("nodes").len()
        );
        assert!(!snapshot.truncated);
        assert!(snapshot.nodes.iter().all(|node| !node.dangling));
    }
}

#[test]
fn a_focus_region_counts_the_calls_its_symbols_make() {
    let world = World::new("unplaced", &rust_unplaced());
    // A `dyn` trait call with two impls: no edge.
    let amb = world.graph(&["--kind", "symbol", "--focus", "amb"]);
    assert_eq!(amb["exact"], false, "{amb}");
    assert!(
        reason_names(&amb).contains(&"unresolved_refs".to_owned()),
        "{amb}"
    );
    // A full-path trait call: no edge, by symbol and by file.
    for args in [
        vec!["--kind", "symbol", "--focus", "via_path"],
        vec!["--focus", "src/ufcs.rs"],
    ] {
        let reply = world.graph(&args);
        assert_eq!(reply["exact"], false, "{args:?}: {reply}");
        assert!(
            reason_names(&reply).contains(&"unresolved_refs".to_owned()),
            "{args:?}: {reply}"
        );
    }
    // A call in a const initialiser: no enclosing symbol, no edge.
    let init = world.graph(&["--focus", "src/init.rs"]);
    assert_eq!(init["exact"], false, "{init}");
    assert_eq!(init["nodes"].as_array().expect("nodes").len(), 1, "{init}");
    assert_eq!(init["edges"], serde_json::json!([]), "{init}");
    assert!(
        reason_names(&init).contains(&"unresolved_refs".to_owned()),
        "{init}"
    );
    // A whole graph counts every unplaced ref, whichever name it calls, and
    // the name side and the origin side merge into one entry.
    let whole = world.graph(&[]);
    assert_eq!(whole["exact"], false, "{whole}");
    let reasons = whole["reasons"].as_array().expect("reasons");
    let unresolved = reasons
        .iter()
        .find(|reason| reason["reason"] == "unresolved_refs")
        .expect("unresolved_refs");
    assert_eq!(unresolved["count"], 4, "{whole}");
    for reason in reasons {
        if reason["reason"] != "unresolved_refs" {
            assert!(reason["count"].is_null(), "no count for {reason}");
        }
    }
    assert_eq!(
        reason_names(&whole),
        ["unresolved_refs", "trait_dispatch"],
        "the merged entry keeps the fixed reason order"
    );
}

#[test]
fn a_go_focus_region_counts_its_unplaced_interface_call() {
    let world = World::new("go-unplaced", &go_unplaced());
    let amb = world.graph(&["--kind", "symbol", "--focus", "Amb2"]);
    assert_eq!(amb["exact"], false, "{amb}");
    assert!(
        reason_names(&amb).contains(&"unresolved_refs".to_owned()),
        "{amb}"
    );
    assert_eq!(amb["edges"], serde_json::json!([]), "{amb}");
    let file = world.graph(&["--focus", "amb/amb.go"]);
    assert_eq!(file["exact"], false, "{file}");
    assert!(
        reason_names(&file).contains(&"unresolved_refs".to_owned()),
        "{file}"
    );
}

#[test]
fn macro_focus_region_marks_placed_macro_token_edges() {
    let world = World::new("macro-honesty", &rust_macro_honesty());
    let mac = world.graph(&["--kind", "symbol", "--focus", "crate::mac::mac"]);
    assert_eq!(mac["exact"], false, "{mac}");
    assert!(
        reason_names(&mac).contains(&"macro_boundary".to_owned()),
        "{mac}"
    );
    let edge = edge(&mac, "mac", "y");
    assert_eq!(edge["exact"], false, "{edge}");
    let whole = world.graph(&[]);
    assert_eq!(whole["exact"], false, "{whole}");
    assert!(
        reason_names(&whole).contains(&"macro_boundary".to_owned()),
        "{whole}"
    );
    let on_y = world.run(&["impact", "y"]).data();
    assert_eq!(on_y["exact"], false, "{on_y}");
    assert!(
        reason_names(&on_y).contains(&"macro_boundary".to_owned()),
        "{on_y}"
    );
}
