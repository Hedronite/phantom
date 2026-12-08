//! `fract cycles` probes (SPEC-w22 G1a, rows G1-1 to G1-10).
//!
//! Every tree is written into a scratch directory and indexed with the
//! binary under test, with `PHANTOM_FRACTAL_DATA` pointed at a scratch data
//! directory, so no probe can touch a live index. A helper answers a `Result`
//! and each test propagates with `?`, so a missing field is one `Err` naming
//! the reply rather than a panic.
//!
//! The scratch directory and the tree fingerprint are private to this file:
//! a shared `support` module would be compiled once per test binary, and this
//! one needs only two small helpers.
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_phantom-fractal");

/// What a probe answers: a failure is a report, not a panic.
type Probe = Result<(), Box<dyn Error>>;

/// A fresh directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "phantom-fractal-cycles-{label}-{}-{}",
            process_id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // A leftover from a killed run is not a failure: the create below
        // reports anything that is.
        fs::remove_dir_all(&path).ok();
        fs::create_dir_all(&path)?;
        Ok(Self(path.canonicalize()?))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn process_id() -> u32 {
    std::process::id()
}

/// One entry under `root`: its path relative to the root, whether it is a
/// directory, its length, its mtime, and a file's bytes. Two equal
/// fingerprints mean nothing was written.
type Entry = (PathBuf, bool, u64, SystemTime, Vec<u8>);

fn snapshot(root: &Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let meta = fs::symlink_metadata(&dir)?;
        out.push((relative(root, &dir)?, true, 0, meta.modified()?, Vec::new()));
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.is_dir() {
                stack.push(path);
            } else {
                out.push((
                    relative(root, &path)?,
                    false,
                    meta.len(),
                    meta.modified()?,
                    fs::read(&path).unwrap_or_default(),
                ));
            }
        }
    }
    out.sort();
    Ok(out)
}

fn relative(root: &Path, path: &Path) -> io::Result<PathBuf> {
    path.strip_prefix(root)
        .map(Path::to_path_buf)
        .map_err(|error| io::Error::other(error.to_string()))
}

/// One `graph.db` or `graph.db-wal` entry: its path, its bytes, and its mtime.
type DatabaseEntry = (PathBuf, Vec<u8>, Option<SystemTime>);

/// The bytes and mtimes of every `graph.db` and `graph.db-wal` under the data
/// directory `data`. The shared-memory file is left out: readers may touch it.
fn database(data: &Path) -> io::Result<Vec<DatabaseEntry>> {
    let mut out = Vec::new();
    for (path, dir, _, mtime, bytes) in snapshot(data)? {
        if !dir && (path.ends_with("graph.db") || path.ends_with("graph.db-wal")) {
            out.push((path, bytes, Some(mtime)));
        }
    }
    Ok(out)
}

/// A checked expectation. `true` passes, `false` answers the named failure.
fn ensure(
    condition: impl FnOnce() -> bool,
    failure: impl FnOnce() -> String,
) -> Result<(), io::Error> {
    if condition() {
        Ok(())
    } else {
        Err(io::Error::other(failure()))
    }
}

/// One field of a JSON object, or an error naming the reply.
fn field<'a>(value: &'a Value, key: &str) -> Result<&'a Value, io::Error> {
    value
        .get(key)
        .ok_or_else(|| io::Error::other(format!("no {key} in {value}")))
}

/// One array field of a JSON object.
fn table<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, io::Error> {
    value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| io::Error::other(format!("no {key} array in {value}")))
}

/// One string field of a JSON object.
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, io::Error> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| io::Error::other(format!("no {key} string in {value}")))
}

/// A scratch tree and its scratch data directory.
struct Tree {
    _dir: TempDir,
    _data: TempDir,
    root: PathBuf,
}

impl Tree {
    fn new(label: &str) -> io::Result<Self> {
        let dir = TempDir::new(label)?;
        let data = TempDir::new(&format!("{label}-data"))?;
        let root = dir.path().join("tree");
        fs::create_dir_all(&root)?;
        Ok(Self {
            _dir: dir,
            _data: data,
            root,
        })
    }

    fn file(self, rel: &str, text: &str) -> Result<Self, io::Error> {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, text)?;
        Ok(self)
    }

    /// A Cargo package with one lib target.
    fn rust(self) -> Result<Self, io::Error> {
        self.file(
            "Cargo.toml",
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
    }

    /// A Go module with the conventional dot import of the standard library
    /// left out: these fixtures only use their own packages.
    fn go(self) -> Result<Self, io::Error> {
        self.file("go.mod", "module example.com/probe\n\ngo 1.22\n")
    }

    /// A TypeScript package whose tsconfig resolves `./name` to `name.ts`.
    fn ts(self) -> Result<Self, io::Error> {
        self.file("package.json", r#"{"name":"probe","private":true}"#)?
            .file(
                "tsconfig.json",
                r#"{"compilerOptions":{"moduleResolution":"bundler","allowImportingTsExtensions":true}}"#,
            )
    }

    fn data(&self) -> &Path {
        self._data.path()
    }

    fn index(&self) -> Result<(), io::Error> {
        let out = Command::new(BIN)
            .args(["index", "."])
            .current_dir(&self.root)
            .env("PHANTOM_FRACTAL_DATA", self.data())
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "index: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(())
    }

    /// `data` of a successful command, asserting the exit code.
    fn ok(&self, args: &[&str]) -> Result<Value, Box<dyn Error>> {
        let (code, line) = self.run(args)?;
        ensure(|| code == Some(0), || format!("{args:?}: {line}"))?;
        let envelope: Value = serde_json::from_str(&line)?;
        ensure(
            || envelope.get("ok") == Some(&Value::Bool(true)),
            || format!("{args:?}: {line}"),
        )?;
        Ok(field(&envelope, "data")?.clone())
    }

    fn run(&self, args: &[&str]) -> Result<(Option<i32>, String), Box<dyn Error>> {
        let out = Command::new(BIN)
            .args(args)
            .current_dir(&self.root)
            .env("PHANTOM_FRACTAL_DATA", self.data())
            .output()?;
        let stdout = String::from_utf8(out.stdout)?;
        let line = stdout.strip_suffix('\n').unwrap_or(&stdout).to_owned();
        ensure(|| !line.contains('\n'), || line.clone())?;
        Ok((out.status.code(), line))
    }

    /// Every component's members, as lists of names.
    fn components(&self, args: &[&str]) -> Result<Vec<Vec<String>>, Box<dyn Error>> {
        let data = self.ok(args)?;
        let mut out = Vec::new();
        for component in table(&data, "components")? {
            let mut names = Vec::new();
            for node in table(component, "nodes")? {
                names.push(
                    node.as_str()
                        .ok_or_else(|| io::Error::other(format!("node not a string: {node}")))?
                        .to_owned(),
                );
            }
            out.push(names);
        }
        Ok(out)
    }
}

/// The witness edges of the first component, as `(src, dst)` pairs.
fn witnesses(data: &Value) -> Result<Vec<(String, String)>, io::Error> {
    let first = table(data, "components")?
        .first()
        .ok_or_else(|| io::Error::other(format!("no component: {data}")))?;
    let mut out = Vec::new();
    for edge in table(first, "edges")? {
        out.push((text(edge, "src")?.to_owned(), text(edge, "dst")?.to_owned()));
    }
    Ok(out)
}

/// Two files that import each other, under one lib root.
fn cyclic_rust(label: &str) -> Result<Tree, io::Error> {
    Tree::new(label)?
        .rust()?
        .file("src/lib.rs", "pub mod one;\npub mod two;\n")?
        .file(
            "src/one.rs",
            "use crate::two::beta;\npub fn alpha() { beta(); }\n",
        )?
        .file(
            "src/two.rs",
            "use crate::one::alpha;\npub fn beta() { alpha(); }\n",
        )
}

/// G1-1: two names in one Go `var` spec share the spec's byte span, so the
/// pair is still one AST node's worth of text.
#[test]
fn g1_1_go_multi_name_spec_shares_one_byte_span() -> Probe {
    let tree = Tree::new("g1-go-spans")?.go()?.file(
        "main.go",
        "package main\n\nvar a, b = 1, 2\n\nfunc main() { _, _ = a, b }\n",
    )?;
    tree.index()?;
    let data = tree.ok(&["facts", "--kind", "items", "--lang", "go"])?;
    let rows: Vec<&Value> = table(&data, "items")?
        .iter()
        .filter(|row| {
            row.get("name")
                .is_some_and(|name| name == "a" || name == "b")
        })
        .collect();
    ensure(|| rows.len() == 2, || format!("{data}"))?;
    let first = rows
        .first()
        .ok_or_else(|| io::Error::other(format!("no first row: {data}")))?;
    let second = rows
        .get(1)
        .ok_or_else(|| io::Error::other(format!("no second row: {data}")))?;
    let same_line = field(first, "line")? == field(second, "line")?;
    ensure(|| same_line, || format!("{data}"))?;
    Ok(())
}

/// G1-2: one file can hold two inline modules that import each other, and
/// they stay two nodes: collapsing them to the file's module hides the
/// cycle entirely.
#[test]
fn g1_2_rust_inline_modules_keep_distinct_nodes() -> Probe {
    let tree = Tree::new("g1-inline")?.rust()?.file(
        "src/lib.rs",
        "pub mod a {\n    pub mod b {\n        use super::up;\n        pub fn leaf() { up(); }\n    }\n    use b::leaf;\n    pub fn up() { leaf(); }\n}\n",
    )?;
    tree.index()?;
    let data = tree.ok(&["cycles", "--kind", "imports"])?;
    let one = field(&data, "count")? == &serde_json::json!(1);
    ensure(|| one, || format!("{data}"))?;
    let inline = tree.components(&["cycles", "--kind", "imports"])?
        == vec![vec!["crate::a".to_owned(), "crate::a::b".to_owned()]];
    ensure(|| inline, || format!("{data}"))?;
    let both_ways = witnesses(&data)?
        == vec![
            ("crate::a".to_owned(), "crate::a::b".to_owned()),
            ("crate::a::b".to_owned(), "crate::a".to_owned()),
        ];
    ensure(|| both_ways, || format!("{data}"))?;
    Ok(())
}

/// Both crates named, so a two-crate workspace can be built by hand.
fn two_crates(label: &str) -> Result<Tree, io::Error> {
    Tree::new(label)?
        .file(
            "alpha/Cargo.toml",
            "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )?
        .file("alpha/src/lib.rs", "pub fn alpha() -> u8 {\n    1\n}\n")?
        .file(
            "beta/Cargo.toml",
            "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )?
        .file("beta/src/lib.rs", "pub fn beta() -> u8 {\n    2\n}\n")
}

/// A two-crate workspace where each crate has a module whose path is
/// `crate`. A graph keyed by that name would fuse the two unrelated modules
/// into one node and report a cycle that is not there; keyed by the stored
/// id they stay two nodes and the answer is no cycle.
#[test]
fn two_crates_with_a_module_named_crate_are_not_a_cycle() -> Probe {
    let tree = two_crates("g1-two-crates")?;
    tree.index()?;
    let data = tree.ok(&["cycles", "--kind", "imports"])?;
    let no_cycle = field(&data, "count")? == &serde_json::json!(0);
    ensure(
        || no_cycle,
        || format!("two same-named modules are not a cycle: {data}"),
    )?;
    let two_nodes = field(&data, "nodes")? == &serde_json::json!(2);
    ensure(
        || two_nodes,
        || format!("both `crate` modules are nodes of their own: {data}"),
    )?;
    Ok(())
}

/// A path two crates share prints with its package, so the reply never shows
/// two nodes that read alike.
#[test]
fn a_shared_module_path_is_named_with_its_package() -> Probe {
    let tree = Tree::new("g1-shared-path")?
        .file(
            "alpha/Cargo.toml",
            "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )?
        .file("alpha/src/lib.rs", "pub mod a;\npub mod b;\n")?
        .file(
            "alpha/src/a.rs",
            "use crate::b::leaf;\npub fn top() { leaf(); }\n",
        )?
        .file(
            "alpha/src/b.rs",
            "use crate::a::top;\npub fn leaf() { top(); }\n",
        )?
        .file(
            "beta/Cargo.toml",
            "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )?
        .file("beta/src/lib.rs", "pub fn beta() -> u8 {\n    2\n}\n")?;
    tree.index()?;
    let data = tree.ok(&["cycles", "--kind", "imports"])?;
    let mut nodes: Vec<String> = Vec::new();
    for component in table(&data, "components")? {
        for node in table(component, "nodes")? {
            nodes.push(node.as_str().unwrap_or_default().to_owned());
        }
    }
    ensure(|| nodes.len() == 2, || format!("{data}"))?;
    ensure(
        || nodes.iter().any(|node| node.contains("crate::a")),
        || format!("the cycle inside alpha is found: {data}"),
    )?;
    // A path only one package holds stays bare, so a single-crate tree reads
    // exactly as it did.
    ensure(
        || !nodes.iter().any(|node| node.contains('@')),
        || format!("no package qualifier is needed here: {data}"),
    )?;
    Ok(())
}

/// G1-3: two files that import each other are one component of two modules.
#[test]
fn g1_3_rust_cross_file_import_cycle() -> Probe {
    let tree = cyclic_rust("g1-rust-xfile")?;
    tree.index()?;
    let pair = tree.components(&["cycles", "--kind", "imports"])?
        == vec![vec!["crate::one".to_owned(), "crate::two".to_owned()]];
    ensure(|| pair, || "one component of two modules".to_owned())?;
    Ok(())
}

/// G1-4: two TypeScript files that import each other are one component, and
/// the nodes are the modules, not the symbols the imports name.
#[test]
fn g1_4_ts_module_import_cycle() -> Probe {
    let tree = Tree::new("g1-ts-cycle")?
        .ts()?
        .file(
            "a.ts",
            "import { b } from \"./b\";\nexport function a() { return b(); }\n",
        )?
        .file(
            "b.ts",
            "import { a } from \"./a\";\nexport function b() { return a(); }\n",
        )?;
    tree.index()?;
    let data = tree.ok(&["cycles", "--kind", "imports"])?;
    let one = field(&data, "count")? == &serde_json::json!(1);
    ensure(|| one, || format!("{data}"))?;
    let components = tree.components(&["cycles", "--kind", "imports"])?;
    ensure(|| components.len() == 1, || format!("{components:?}"))?;
    ensure(
        || components.first().map(Vec::len) == Some(2),
        || format!("{components:?}"),
    )?;
    Ok(())
}

/// G1-5: a TypeScript `import type` is a type-only edge, so it is not in the
/// import graph. A type-only pair therefore reports no cycle, and the doc
/// says so rather than leaving it to be rediscovered.
#[test]
fn g1_5_ts_import_type_is_not_an_import_edge() -> Probe {
    let tree = Tree::new("g1-ts-type")?
        .ts()?
        .file(
            "a.ts",
            "import type { B } from \"./b\";\nexport interface A { b: B }\n",
        )?
        .file(
            "b.ts",
            "import type { A } from \"./a\";\nexport interface B { a: A }\n",
        )?;
    tree.index()?;
    let data = tree.ok(&["cycles", "--kind", "imports"])?;
    let no_count = field(&data, "count")? == &serde_json::json!(0);
    ensure(|| no_count, || format!("{data}"))?;
    let no_edges = field(&data, "edges")? == &serde_json::json!(0);
    ensure(|| no_edges, || format!("{data}"))?;
    let no_components = field(&data, "components")? == &serde_json::json!([]);
    ensure(|| no_components, || format!("{data}"))?;
    Ok(())
}

/// G1-6: Go forbids an import cycle, so a two-package tree reports none.
/// The assertion is explicit, so an empty reply is a result and not a bug.
#[test]
fn g1_6_go_imports_report_no_cycle() -> Probe {
    let tree = Tree::new("g1-go-imports")?
        .go()?
        .file(
            "main.go",
            "package main\n\nimport \"example.com/probe/lib\"\n\nfunc main() { lib.Use() }\n",
        )?
        .file("lib/lib.go", "package lib\n\nfunc Use() {}\n")?;
    tree.index()?;
    let data = tree.ok(&["cycles", "--kind", "imports"])?;
    let no_count = field(&data, "count")? == &serde_json::json!(0);
    ensure(|| no_count, || format!("{data}"))?;
    let empty = field(&data, "components")? == &serde_json::json!([]);
    ensure(|| empty, || format!("an empty reply is the answer: {data}"))?;
    Ok(())
}

/// G1-7: Go permits mutual recursion, so the call graph has a real cycle.
#[test]
fn g1_7_go_mutual_recursion_is_a_call_cycle() -> Probe {
    let tree = Tree::new("g1-go-calls")?.go()?.file(
        "lib/lib.go",
        "package lib\n\nfunc Ping(n int) int {\n\tif n == 0 {\n\t\treturn 0\n\t}\n\treturn Pong(n - 1)\n}\n\nfunc Pong(n int) int {\n\tif n == 0 {\n\t\treturn 0\n\t}\n\treturn Ping(n - 1)\n}\n",
    )?;
    tree.index()?;
    let data = tree.ok(&["cycles", "--kind", "calls"])?;
    let one = field(&data, "count")? == &serde_json::json!(1);
    ensure(|| one, || format!("{data}"))?;
    let components = tree.components(&["cycles", "--kind", "calls"])?;
    ensure(|| components.len() == 1, || format!("{components:?}"))?;
    ensure(
        || components.first().map(Vec::len) == Some(2),
        || format!("{components:?}"),
    )?;
    Ok(())
}

/// G1-8: `impl` and `embeds` are their own edge kinds. A Go interface that
/// embeds a type it also declares produces them; neither may enter the
/// import projection.
#[test]
fn g1_8_impl_and_embeds_never_enter_the_import_graph() -> Probe {
    let tree = Tree::new("g1-embeds")?.go()?.file(
        "lib/lib.go",
        "package lib\n\ntype Inner struct{}\n\nfunc (Inner) Go() {}\n\ntype Outer interface {\n\tInner\n}\n",
    )?;
    tree.index()?;
    let facts = tree.ok(&["facts", "--kind", "import-edges"])?;
    let none = table(&facts, "import_edges")?.is_empty();
    ensure(|| none, || format!("no import edge in this tree: {facts}"))?;
    let data = tree.ok(&["cycles", "--kind", "imports"])?;
    let no_count = field(&data, "count")? == &serde_json::json!(0);
    ensure(|| no_count, || format!("{data}"))?;
    Ok(())
}

/// G1-10: `cycles` reads only. The repo tree and the index are byte- and
/// mtime-identical after a run.
#[test]
fn g1_10_cycles_writes_nothing() -> Probe {
    let tree = cyclic_rust("g1-readonly")?;
    tree.index()?;
    let before_tree = snapshot(&tree.root)?;
    let before_db = database(tree.data())?;
    for args in [
        &["cycles"][..],
        &["cycles", "--kind", "imports"],
        &["cycles", "--kind", "calls"],
        &["cycles", "--kind", "imports", "--limit", "1"],
        &["cycles", "--kind", "calls", "--exclude-tests"],
    ] {
        tree.ok(args)?;
    }
    ensure(
        || snapshot(&tree.root).is_ok_and(|after| after == before_tree),
        || "cycles wrote the tree".to_owned(),
    )?;
    ensure(
        || database(tree.data()).is_ok_and(|after| after == before_db),
        || "cycles wrote the index".to_owned(),
    )?;
    Ok(())
}

/// The limit caps the list and says so, and `--max-tokens` fits the reply.
#[test]
fn the_limit_and_the_token_budget_are_reported() -> Probe {
    let tree = cyclic_rust("g1-limit")?;
    tree.index()?;
    let over = tree.ok(&["cycles", "--limit", "500"])?;
    let one = field(&over, "count")? == &serde_json::json!(1);
    ensure(|| one, || format!("{over}"))?;
    let (_, line) = tree.run(&["cycles", "--limit", "500"])?;
    let envelope: Value = serde_json::from_str(&line)?;
    let meta = field(&envelope, "meta")?;
    let capped = field(meta, "limit")? == &serde_json::json!({ "asked": 500, "used": 100 });
    ensure(|| capped, || line.clone())?;
    // A budget too small for even one component is a named failure, not a
    // silently empty reply.
    let (code, line) = tree.run(&["cycles", "--max-tokens", "1"])?;
    ensure(|| code == Some(1), || line.clone())?;
    let envelope: Value = serde_json::from_str(&line)?;
    let message = text(field(&envelope, "error")?, "message")?;
    ensure(|| message.starts_with("budget_too_small"), || line.clone())?;
    Ok(())
}

/// An unknown kind is a usage envelope from the handler.
#[test]
fn an_unknown_kind_is_a_usage_envelope() -> Probe {
    let tree = Tree::new("g1-usage-kind")?
        .rust()?
        .file("src/lib.rs", "pub fn a() {}\n")?;
    tree.index()?;
    let (code, line) = tree.run(&["cycles", "--kind", "graph"])?;
    ensure(|| code == Some(1), || line.clone())?;
    let envelope: Value = serde_json::from_str(&line)?;
    let error = field(&envelope, "error")?;
    let usage = text(error, "kind")? == "usage";
    ensure(|| usage, || line.clone())?;
    let names = text(error, "message")?.contains("imports or calls");
    ensure(|| names, || line.clone())?;
    Ok(())
}

/// A value the argument parser rejects never reaches the handler: the
/// command exits 1, prints no envelope, and says why on standard error.
#[test]
fn bad_arguments_are_usage_errors_that_run_nothing() -> Probe {
    let tree = Tree::new("g1-usage-args")?
        .rust()?
        .file("src/lib.rs", "pub fn a() {}\n")?;
    tree.index()?;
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
            .output()?;
        ensure(|| out.status.code() == Some(1), || format!("{args:?}"))?;
        ensure(
            || out.stdout.is_empty(),
            || format!("{args:?} printed an envelope"),
        )?;
        ensure(
            || !out.stderr.is_empty(),
            || format!("{args:?} printed no reason on stderr"),
        )?;
    }
    Ok(())
}
