//! `edit rename` probes (SPEC-w22 G3a, rows G3-1 to G3-10).
//!
//! Every tree is written into a scratch directory and indexed with the
//! binary under test, with `PHANTOM_FRACTAL_DATA` pointed at a scratch data
//! directory, so no probe can touch a live index. Helpers answer a `Result`
//! and each test propagates with `?`. The scratch directory lives here
//! rather than in a shared module, which would be compiled once more per
//! test binary.

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_phantom-fractal");

/// What a probe answers.
type Probe = Result<(), Box<dyn Error>>;

/// A checked expectation. `true` passes, `false` answers the named failure.
fn ensure(condition: impl FnOnce() -> bool, failure: impl FnOnce() -> String) -> io::Result<()> {
    if condition() {
        Ok(())
    } else {
        Err(io::Error::other(failure()))
    }
}

/// A fresh directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "phantom-fractal-rename-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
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

/// A scratch tree and its scratch data directory.
struct Tree {
    _dir: TempDir,
    _data: TempDir,
    root: PathBuf,
}

impl Tree {
    fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        let dir = TempDir::new(label)?;
        let data = TempDir::new(&format!("{label}-data"))?;
        let root = dir.path().join("tree");
        Ok(Self {
            _dir: dir,
            _data: data,
            root,
        })
    }

    fn file(self, rel: &str, text: &str) -> io::Result<Self> {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, text)?;
        Ok(self)
    }

    /// A Cargo package with one lib target.
    fn rust(self) -> io::Result<Self> {
        self.file(
            "Cargo.toml",
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
    }

    /// A Go module.
    fn go(self) -> io::Result<Self> {
        self.file("go.mod", "module example.com/probe\n\ngo 1.22\n")
    }

    /// A TypeScript package whose tsconfig resolves `./name` to `name.ts`.
    fn ts(self) -> io::Result<Self> {
        self.file("package.json", r#"{"name":"probe","private":true}"#)?
            .file(
                "tsconfig.json",
                r#"{"compilerOptions":{"moduleResolution":"bundler","allowImportingTsExtensions":true}}"#,
            )
    }

    fn data(&self) -> &Path {
        self._data.path()
    }

    fn index(&self) -> Result<(), Box<dyn Error>> {
        let (code, line) = self.run(&["index", "."])?;
        ensure(|| code == Some(0), || line.clone())?;
        Ok(())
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

    /// The `data` of a successful command.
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

    /// The envelope's `error` of a command that must fail.
    fn failed(&self, args: &[&str]) -> Result<Value, Box<dyn Error>> {
        let (code, line) = self.run(args)?;
        ensure(|| code != Some(0), || format!("{args:?} succeeded: {line}"))?;
        let envelope: Value = serde_json::from_str(&line)?;
        Ok(field(&envelope, "error")?.clone())
    }

    fn read(&self, rel: &str) -> Result<String, Box<dyn Error>> {
        Ok(String::from_utf8(fs::read(self.root.join(rel))?)?)
    }

    /// How many checkpoints the store holds.
    fn checkpoints(&self) -> Result<usize, Box<dyn Error>> {
        let data = self.ok(&["checkpoint", "list"])?;
        Ok(data
            .get("checkpoints")
            .and_then(Value::as_array)
            .map_or(0, Vec::len))
    }

    /// The newest checkpoint id, if any.
    fn checkpoint_id(&self) -> Result<Option<String>, Box<dyn Error>> {
        let data = self.ok(&["checkpoint", "list"])?;
        Ok(table(&data, "checkpoints")?
            .first()
            .map(|entry| text(entry, "id"))
            .transpose()?
            .map(str::to_owned))
    }
}

/// One field of a JSON object.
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

/// The completeness reasons a reply names.
fn reasons(data: &Value) -> Result<Vec<String>, io::Error> {
    let list = field(field(data, "completeness")?, "reasons")?
        .as_array()
        .ok_or_else(|| io::Error::other("no reasons array"))?;
    let mut out = Vec::with_capacity(list.len());
    for reason in list {
        out.push(
            reason
                .as_str()
                .ok_or_else(|| io::Error::other(format!("not a reason: {reason}")))?
                .to_owned(),
        );
    }
    Ok(out)
}

/// The `kind`s of the sites in `list`.
fn kinds(list: &[Value]) -> Result<Vec<String>, io::Error> {
    let mut out = Vec::with_capacity(list.len());
    for site in list {
        out.push(text(site, "kind")?.to_owned());
    }
    Ok(out)
}

/// A Rust tree where `alpha` is called from another module.
fn rust_tree(label: &str) -> Result<Tree, Box<dyn Error>> {
    Ok(Tree::new(label)?
        .rust()?
        .file("src/lib.rs", "pub mod one;\npub mod two;\n")?
        .file("src/one.rs", "pub fn alpha() -> u8 {\n    1\n}\n")?
        .file(
            "src/two.rs",
            "use crate::one::alpha;\npub fn beta() -> u8 {\n    alpha()\n}\n",
        )?)
}

/// A preview is the default: no checkpoint, no byte changed.
#[test]
fn a_rename_previews_by_default() -> Probe {
    let tree = rust_tree("preview")?;
    tree.index()?;
    let before = tree.read("src/one.rs")?;
    let checkpoints = tree.checkpoints()?;
    let data = tree.ok(&["edit", "rename", "alpha", "gamma"])?;
    ensure(
        || field(&data, "applied").ok() == Some(&Value::Bool(false)),
        || format!("{data}"),
    )?;
    ensure(
        || field(&data, "checkpoint").ok() == Some(&Value::Null),
        || format!("{data}"),
    )?;
    ensure(
        || tree.read("src/one.rs").is_ok_and(|after| after == before),
        || "the preview wrote the tree".to_owned(),
    )?;
    ensure(
        || tree.checkpoints().is_ok_and(|now| now == checkpoints),
        || "the preview wrote a checkpoint".to_owned(),
    )?;
    let high = table(&data, "high")?;
    ensure(|| high.len() == 3, || format!("{data}"))?;
    ensure(
        || kinds(high).is_ok_and(|kinds| kinds.iter().any(|kind| kind == "definition")),
        || format!("{data}"),
    )?;
    Ok(())
}

/// G3-10: one checkpoint for every file, and one rollback restores them.
#[test]
fn an_applied_rename_is_one_checkpoint() -> Probe {
    let tree = rust_tree("apply")?;
    tree.index()?;
    let one = tree.read("src/one.rs")?;
    let two = tree.read("src/two.rs")?;
    tree.ok(&["edit", "rename", "alpha", "gamma", "--apply"])?;
    ensure(
        || {
            tree.read("src/one.rs")
                .is_ok_and(|t| t.contains("fn gamma"))
        },
        || tree.read("src/one.rs").unwrap_or_default(),
    )?;
    ensure(
        || tree.read("src/two.rs").is_ok_and(|t| t.contains("gamma")),
        || tree.read("src/two.rs").unwrap_or_default(),
    )?;
    ensure(
        || !tree.read("src/two.rs").is_ok_and(|t| t.contains("alpha")),
        || "a site was left behind".to_owned(),
    )?;
    let id = tree
        .checkpoint_id()?
        .ok_or_else(|| io::Error::other("no checkpoint"))?;
    tree.ok(&["checkpoint", "rollback", &id])?;
    ensure(
        || tree.read("src/one.rs").is_ok_and(|t| t == one),
        || "file one was not restored".to_owned(),
    )?;
    ensure(
        || tree.read("src/two.rs").is_ok_and(|t| t == two),
        || "file two was not restored".to_owned(),
    )?;
    Ok(())
}

/// G3-1: an aliased import renames only the imported name.
#[test]
fn an_aliased_import_renames_only_the_imported_name() -> Probe {
    let tree = Tree::new("alias")?
        .ts()?
        .file("a.ts", "export function foo() { return 1; }\n")?
        .file(
            "b.ts",
            "import { foo as bar } from \"./a\";\nexport function use() { return bar(); }\n",
        )?;
    tree.index()?;
    tree.ok(&["edit", "rename", "foo", "qux", "--apply"])?;
    let a = tree.read("a.ts")?;
    ensure(|| a.contains("function qux"), || a.clone())?;
    let b = tree.read("b.ts")?;
    ensure(
        || b.contains("import { qux as bar }"),
        || format!("the specifier did not change: {b}"),
    )?;
    ensure(
        || b.contains("bar()"),
        || format!("the alias site was rewritten: {b}"),
    )?;
    Ok(())
}

/// G3-2: a Go multi-name spec renames only the chosen identifier.
#[test]
fn a_go_multi_name_spec_renames_one_name() -> Probe {
    let tree = Tree::new("go-names")?
        .go()?
        .file("main.go", "package main\n\nvar a, b = 1, 2\n")?;
    tree.index()?;
    tree.ok(&["edit", "rename", "a", "x", "--apply"])?;
    let text = tree.read("main.go")?;
    ensure(|| text.contains("var x, b = 1, 2"), || text.clone())?;
    Ok(())
}

/// G3-3: a Go leading-case change needs permission.
#[test]
fn a_go_visibility_flip_needs_permission() -> Probe {
    let tree = Tree::new("go-vis")?.go()?.file(
        "lib.go",
        "package lib\n\nfunc alpha() int {\n\treturn 1\n}\n",
    )?;
    tree.index()?;
    let error = tree.failed(&["edit", "rename", "alpha", "Alpha"])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("exportedness")),
        || format!("{error}"),
    )?;
    tree.ok(&[
        "edit",
        "rename",
        "alpha",
        "Alpha",
        "--allow-visibility-change",
        "--apply",
    ])?;
    ensure(
        || tree.read("lib.go").is_ok_and(|t| t.contains("func Alpha")),
        || tree.read("lib.go").unwrap_or_default(),
    )?;
    Ok(())
}

/// G3-4: the new name is judged against the target file's language.
#[test]
fn a_keyword_in_the_target_language_is_refused() -> Probe {
    let rusty = Tree::new("kw-rust")?
        .rust()?
        .file("src/lib.rs", "pub fn rusty() -> u8 {\n    1\n}\n")?;
    rusty.index()?;
    let error = rusty.failed(&["edit", "rename", "rusty", "match"])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("keyword")),
        || format!("{error}"),
    )?;
    let go = Tree::new("kw-go")?.go()?.file(
        "main.go",
        "package main\n\nfunc moor() int {\n\treturn 2\n}\n",
    )?;
    go.index()?;
    let error = go.failed(&["edit", "rename", "moor", "type"])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("keyword")),
        || format!("{error}"),
    )?;
    let ts = Tree::new("kw-ts")?
        .ts()?
        .file("a.ts", "export function typed() { return 1; }\n")?;
    ts.index()?;
    let error = ts.failed(&["edit", "rename", "typed", "async"])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("keyword")),
        || format!("{error}"),
    )?;
    Ok(())
}

/// G3-5: a multibyte line before a site does not shift the edit.
#[test]
fn a_multibyte_line_does_not_shift_a_site() -> Probe {
    let tree = Tree::new("bytes")?
        .rust()?
        .file("src/lib.rs", "// é 日本語\npub fn alpha() -> u8 {\n    1\n}\n\npub fn use_it() -> u8 {\n    alpha()\n}\n")?;
    tree.index()?;
    tree.ok(&["edit", "rename", "alpha", "gamma", "--apply"])?;
    let text = tree.read("src/lib.rs")?;
    ensure(|| text.contains("fn gamma"), || text.clone())?;
    ensure(|| text.contains("gamma()"), || text.clone())?;
    ensure(
        || !text.contains("gammalpha"),
        || format!("a site was spliced wrongly: {text}"),
    )?;
    ensure(
        || text.contains("é 日本語"),
        || "the comment was damaged".to_owned(),
    )?;
    Ok(())
}

/// G3-6: a shorthand property is a lexical match, and is not applied
/// without `--include-text`.
#[test]
fn a_shorthand_property_is_low_only() -> Probe {
    let text = "export const foo = 1;\nexport function use() { return { foo }; }\n";
    let preview = Tree::new("shorthand")?.ts()?.file("a.ts", text)?;
    preview.index()?;
    let data = preview.ok(&["edit", "rename", "foo", "qux"])?;
    ensure(
        || !table(&data, "low").is_ok_and(|low| low.is_empty()),
        || format!("no lexical site was reported: {data}"),
    )?;
    ensure(
        || field(&data, "completeness").is_ok_and(|c| c.get("exact") == Some(&Value::Bool(false))),
        || format!("{data}"),
    )?;
    preview.ok(&["edit", "rename", "foo", "qux", "--apply"])?;
    ensure(
        || preview.read("a.ts").is_ok_and(|t| t.contains("{ foo }")),
        || {
            format!(
                "a lexical site was written without --include-text: {}",
                preview.read("a.ts").unwrap_or_default()
            )
        },
    )?;

    let applied = Tree::new("shorthand-text")?.ts()?.file("a.ts", text)?;
    applied.index()?;
    applied.ok(&["edit", "rename", "foo", "qux", "--include-text", "--apply"])?;
    ensure(
        || applied.read("a.ts").is_ok_and(|t| t.contains("{ qux }")),
        || {
            format!(
                "--include-text did not rewrite the shorthand: {}",
                applied.read("a.ts").unwrap_or_default()
            )
        },
    )?;
    Ok(())
}

/// G3-7: a JSX element is a call reference, so it is a high site.
#[test]
fn a_jsx_element_is_a_high_site() -> Probe {
    let tree = Tree::new("jsx")?.ts()?.file(
        "ui.tsx",
        "export function Comp() { return null; }\nexport function App() { return <Comp />; }\n",
    )?;
    tree.index()?;
    let data = tree.ok(&["edit", "rename", "Comp", "Widget"])?;
    let high = table(&data, "high")?;
    ensure(
        || kinds(high).is_ok_and(|kinds| kinds.iter().any(|kind| kind == "reference")),
        || format!("{data}"),
    )?;
    Ok(())
}

/// G3-8: a stale index is a named reason in a preview, and a refusal when
/// the rename would write.
#[test]
fn a_stale_index_is_named_in_a_preview_and_refused_on_apply() -> Probe {
    let tree = rust_tree("stale")?;
    tree.index()?;
    fs::write(
        tree.root.join("src/one.rs"),
        "pub fn alpha() -> u8 {\n    9\n}\n",
    )?;
    let data = tree.ok(&["edit", "rename", "alpha", "gamma"])?;
    ensure(
        || reasons(&data).is_ok_and(|names| names.iter().any(|name| name == "stale_index")),
        || format!("{data}"),
    )?;
    ensure(
        || field(&data, "applied").ok() == Some(&Value::Bool(false)),
        || format!("{data}"),
    )?;
    let error = tree.failed(&["edit", "rename", "alpha", "gamma", "--apply"])?;
    ensure(
        || text(&error, "message").is_ok_and(|message| message.contains("stale")),
        || format!("{error}"),
    )?;
    Ok(())
}

/// G3-1: an import of another module's same-named symbol is untouched.
#[test]
fn an_unrelated_import_of_the_same_name_is_untouched() -> Probe {
    let tree = rust_tree("unrelated")?.file(
        "src/three.rs",
        "use other::alpha;\npub fn run() -> u8 {\n    alpha()\n}\n",
    )?;
    tree.index()?;
    tree.ok(&["edit", "rename", "alpha", "gamma", "--apply"])?;
    let three = tree.read("src/three.rs")?;
    ensure(
        || three.contains("use other::alpha;"),
        || format!("an unrelated import was rewritten: {three}"),
    )?;
    Ok(())
}

/// G3-5: two occurrences on one line keep the unplaced one, and a multibyte
/// prefix does not shift the placed one.
#[test]
fn a_same_line_collision_keeps_the_local() -> Probe {
    let tree = rust_tree("same-line")?
        .file(
            "src/two.rs",
            "use crate::one::alpha;\npub fn beta() -> u8 {\n    let alpha = 3;\n    alpha + crate::one::alpha()\n}\n",
        )?
        .file(
            "src/four.rs",
            "use crate::one::alpha;\npub fn four() -> u8 {\n    let _ = \"é\"; alpha()\n}\n",
        )?
        .file("src/lib.rs", "pub mod four;\npub mod one;\npub mod two;\n")?
        .file(
            "src/one.rs",
            "pub fn alpha() -> u8 {\n    1\n}\n",
        )?;
    tree.index()?;
    tree.ok(&["edit", "rename", "alpha", "gamma", "--apply"])?;
    let two = tree.read("src/two.rs")?;
    ensure(
        || two.contains("let alpha = 3;"),
        || format!("the local was renamed: {two}"),
    )?;
    ensure(
        || two.contains("crate::one::gamma()"),
        || format!("the placed call was not renamed: {two}"),
    )?;
    ensure(
        || two.contains("alpha + "),
        || format!("the local read was renamed: {two}"),
    )?;
    let four = tree.read("src/four.rs")?;
    ensure(
        || four.contains("gamma()"),
        || format!("a multibyte prefix shifted the site: {four}"),
    )?;
    Ok(())
}

/// G3-6: a comment that mentions the name is a lexical site.
#[test]
fn a_comment_mentioning_the_name_is_low_only() -> Probe {
    let text = "// alpha is called here\npub fn alpha() -> u8 {\n    1\n}\n";
    let preview = Tree::new("comment")?.rust()?.file("src/lib.rs", text)?;
    preview.index()?;
    let data = preview.ok(&["edit", "rename", "alpha", "gamma"])?;
    let low = table(&data, "low")?;
    ensure(
        || low.iter().any(|site| site.get("line") == Some(&json!(1))),
        || format!("the comment is not a lexical site: {data}"),
    )?;
    preview.ok(&["edit", "rename", "alpha", "gamma", "--apply"])?;
    ensure(
        || {
            preview
                .read("src/lib.rs")
                .is_ok_and(|now| now.contains("// alpha is called here"))
        },
        || "a lexical site was written without --include-text".to_owned(),
    )?;

    let applied = Tree::new("comment-text")?
        .rust()?
        .file("src/lib.rs", text)?;
    applied.index()?;
    applied.ok(&[
        "edit",
        "rename",
        "alpha",
        "gamma",
        "--include-text",
        "--apply",
    ])?;
    ensure(
        || {
            applied
                .read("src/lib.rs")
                .is_ok_and(|now| now.contains("// gamma is called here"))
        },
        || "--include-text did not rewrite the comment".to_owned(),
    )?;
    Ok(())
}

/// G3-4: a keyword only refuses when a file that would be written speaks
/// the language that reserves it.
#[test]
fn a_keyword_in_an_unapplied_language_does_not_refuse() -> Probe {
    let tree = Tree::new("keyword-scope")?
        .rust()?
        .file(
            "main.go",
            "package main\n\n// alpha does the work.\nfunc run() int {\n\treturn 1\n}\n",
        )?
        .file("src/lib.rs", "pub fn alpha() -> u8 {\n    1\n}\n")?;
    tree.index()?;
    let data = tree.ok(&["edit", "rename", "alpha", "func"])?;
    ensure(
        || field(&data, "high").is_ok_and(|high| !high.is_null()),
        || format!("{data}"),
    )?;
    Ok(())
}

/// G3-8: a lexical site inside a macro argument is named as one, so the
/// answer cannot claim to be exact.
#[test]
fn a_macro_argument_is_a_named_reason() -> Probe {
    let tree = Tree::new("macro")?.rust()?.file(
        "src/lib.rs",
        "pub fn alpha() -> u8 {\n    1\n}\npub fn run() {\n    let _ = probe!(alpha);\n}\n",
    )?;
    tree.index()?;
    let data = tree.ok(&["edit", "rename", "alpha", "gamma"])?;
    ensure(
        || reasons(&data).is_ok_and(|reasons| reasons.iter().any(|r| r == "macro_arg")),
        || format!("{data}"),
    )?;
    Ok(())
}

/// G3-8: a shorthand property and a dynamic import are named reasons.
#[test]
fn a_value_reference_and_a_dynamic_import_are_named() -> Probe {
    let tree = Tree::new("reasons")?.ts()?.file(
        "a.ts",
        "export const alpha = 1;\nexport const m = import(\"alpha\");\nexport function use() { return { alpha }; }\n",
    )?;
    tree.index()?;
    let data = tree.ok(&["edit", "rename", "alpha", "gamma"])?;
    let reasons = reasons(&data)?;
    for expected in ["value_reference", "typescript_dynamic_import"] {
        ensure(
            || reasons.iter().any(|reason| reason == expected),
            || format!("{expected} is missing from {reasons:?}"),
        )?;
    }
    Ok(())
}

/// G3-8: every resolved call below `--min-confidence` is dropped *and*
/// named.
#[test]
fn a_call_below_the_threshold_is_named() -> Probe {
    let tree = rust_tree("threshold")?;
    tree.index()?;
    let data = tree.ok(&[
        "edit",
        "rename",
        "alpha",
        "gamma",
        "--min-confidence",
        "1.0",
    ])?;
    ensure(
        || reasons(&data).is_ok_and(|r| r.iter().any(|reason| reason == "dynamic_call")),
        || format!("{data}"),
    )?;
    ensure(
        || {
            !table(&data, "high")
                .is_ok_and(|high| kinds(high).is_ok_and(|k| k.iter().any(|k| k == "reference")))
        },
        || format!("a call below the threshold stayed high: {data}"),
    )?;
    Ok(())
}

/// `--reindex` alone refreshes a stale tree and writes nothing.
#[test]
fn reindex_refreshes_without_applying() -> Probe {
    let tree = rust_tree("reindex-only")?;
    tree.index()?;
    fs::write(
        tree.root.join("src/one.rs"),
        "pub fn alpha() -> u8 {\n    9\n}\n",
    )?;
    let data = tree.ok(&["edit", "rename", "alpha", "gamma", "--reindex"])?;
    ensure(
        || field(&data, "reindexed").ok() == Some(&Value::Bool(true)),
        || format!("{data}"),
    )?;
    ensure(
        || field(&data, "applied").ok() == Some(&Value::Bool(false)),
        || format!("{data}"),
    )?;
    let again = tree.ok(&["edit", "rename", "alpha", "gamma"])?;
    ensure(
        || reasons(&again).is_ok_and(|names| !names.iter().any(|name| name == "stale_index")),
        || format!("the tree is still stale: {again}"),
    )?;
    Ok(())
}

/// `--apply` without `--reindex` says it did not reindex.
#[test]
fn apply_without_reindex_reports_no_reindex() -> Probe {
    let tree = rust_tree("apply-no-reindex")?;
    tree.index()?;
    let data = tree.ok(&["edit", "rename", "alpha", "gamma", "--apply"])?;
    ensure(
        || field(&data, "reindexed").ok() == Some(&Value::Bool(false)),
        || format!("{data}"),
    )?;
    Ok(())
}

/// `--reindex` rescues a stale index instead of refusing the rename.
#[test]
fn reindex_rescues_a_stale_index() -> Probe {
    let tree = rust_tree("rescue")?;
    tree.index()?;
    fs::write(
        tree.root.join("src/one.rs"),
        "pub fn alpha() -> u8 {\n    9\n}\n",
    )?;
    let data = tree.ok(&["edit", "rename", "alpha", "gamma", "--reindex"])?;
    ensure(
        || field(&data, "reindexed").ok() == Some(&Value::Bool(true)),
        || format!("{data}"),
    )?;
    Ok(())
}

/// The MCP tool is opt-in, previews by default, and writes only when
/// asked.
#[test]
fn the_rename_tool_is_opt_in_and_previews() -> Probe {
    let tree = rust_tree("mcp")?;
    tree.index()?;
    let off = mcp_tools(&tree, &[])?;
    ensure(
        || !off.iter().any(|name| name == "rename_symbol"),
        || "rename_symbol was listed without --allow-edit".to_owned(),
    )?;
    let on = mcp_tools(&tree, &["--allow-edit"])?;
    ensure(
        || on.iter().any(|name| name == "rename_symbol"),
        || format!("{on:?}"),
    )?;
    let preview = mcp_call(
        &tree,
        "rename_symbol",
        &json!({ "symbol": "alpha", "new_name": "gamma" }),
    )?;
    ensure(
        || field(&preview, "applied").ok() == Some(&Value::Bool(false)),
        || format!("{preview}"),
    )?;
    Ok(())
}

/// The tool names `tools/list` answers, with `extra` on the command line.
fn mcp_tools(tree: &Tree, extra: &[&str]) -> Result<Vec<String>, Box<dyn Error>> {
    let replies = mcp_replies(
        tree,
        extra,
        &[json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })],
    )?;
    let reply = replies
        .iter()
        .find(|reply| reply.get("id") == Some(&json!(2)))
        .ok_or_else(|| io::Error::other("no tools/list reply"))?;
    let tools = table(field(reply, "result")?, "tools")?;
    Ok(tools
        .iter()
        .filter_map(|tool| tool.get("name").and_then(Value::as_str))
        .map(str::to_owned)
        .collect())
}

/// One `tools/call` on an editing tool, answering its envelope.
fn mcp_call(tree: &Tree, name: &str, arguments: &Value) -> Result<Value, Box<dyn Error>> {
    let call = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    let replies = mcp_replies(tree, &["--allow-edit"], &[call])?;
    let reply = replies
        .iter()
        .find(|reply| reply.get("id") == Some(&json!(2)))
        .ok_or_else(|| io::Error::other("no tool reply"))?;
    let structured = field(field(reply, "result")?, "structuredContent")?;
    Ok(structured.get("data").unwrap_or(structured).clone())
}

/// Runs one server against the tree, after the handshake, writing
/// `messages`, and answers the replies it printed.
fn mcp_replies(
    tree: &Tree,
    extra: &[&str],
    messages: &[Value],
) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut args = vec!["mcp", "--root", "."];
    args.extend_from_slice(extra);
    let mut child = Command::new(BIN)
        .args(&args)
        .current_dir(&tree.root)
        .env("PHANTOM_FRACTAL_DATA", tree.data())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    {
        use std::io::Write;
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::other("no stdin"))?;
        let handshake = [
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": { "name": "probe", "version": "0" },
                },
            }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        ];
        for message in handshake.iter().chain(messages) {
            stdin.write_all(message.to_string().as_bytes())?;
            stdin.write_all(b"\n")?;
        }
    }
    let output = child.wait_with_output()?;
    let stdout = String::from_utf8(output.stdout)?;
    Ok(stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect())
}
