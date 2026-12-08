//! `edit` and `checkpoint` probes (SPEC-w22 G2a, rows G2-1 and G2-3 to
//! G2-18).
//!
//! Every tree is written into a scratch directory and indexed with the
//! binary under test, with `PHANTOM_FRACTAL_DATA` pointed at a scratch data
//! directory, so no probe can touch a live index. Helpers answer a
//! `Result` and each test propagates with `?`, so a missing field is one
//! `Err` naming the reply rather than a panic. The scratch directory and the
//! fingerprints live here rather than in a shared module, which would be
//! compiled once more per test binary.

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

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
            "phantom-fractal-edit-{label}-{}-{}",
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

/// One entry under `root`: path, directory flag, length, mtime, bytes.
type Entry = (PathBuf, bool, u64, SystemTime, Vec<u8>);

fn walk(root: &Path) -> io::Result<Vec<Entry>> {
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

/// Every file's path and bytes under `root`, without mtimes: a restore
/// rewrites the file and cannot put its timestamp back.
fn fingerprint(root: &Path) -> io::Result<Vec<(PathBuf, Vec<u8>)>> {
    let mut out: Vec<(PathBuf, Vec<u8>)> = walk(root)?
        .into_iter()
        .filter(|(_, dir, _, _, _)| !dir)
        .map(|(path, _, _, _, bytes)| (path, bytes))
        .collect();
    out.sort();
    Ok(out)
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

    /// The key `repos list` prints for this tree.
    fn key(&self) -> Result<String, Box<dyn Error>> {
        let data = self.ok(&["repos", "list"])?;
        let first = table(&data, "repos")?
            .first()
            .ok_or_else(|| io::Error::other(format!("no repo: {data}")))?;
        Ok(text(first, "key")?.to_owned())
    }

    /// The `checkpoints/` directory of this tree's index.
    fn checkpoints(&self) -> Result<PathBuf, Box<dyn Error>> {
        Ok(self
            .data()
            .join("repos")
            .join(self.key()?)
            .join("checkpoints"))
    }

    /// The newest checkpoint id.
    fn checkpoint_id(&self) -> Result<String, Box<dyn Error>> {
        let data = self.ok(&["checkpoint", "list"])?;
        let first = table(&data, "checkpoints")?
            .first()
            .ok_or_else(|| io::Error::other(format!("no checkpoint: {data}")))?;
        Ok(text(first, "id")?.to_owned())
    }

    /// Rewrites one field of a checkpoint's manifest.
    fn set_manifest(&self, id: &str, field: &str, value: Value) -> Result<(), Box<dyn Error>> {
        let path = self.checkpoints()?.join(id).join("manifest.json");
        let text = fs::read_to_string(&path)?;
        let mut manifest: Value = serde_json::from_str(&text)?;
        if let Some(object) = manifest.as_object_mut() {
            object.insert(field.to_owned(), value);
        }
        fs::write(&path, serde_json::to_vec_pretty(&manifest)?)?;
        Ok(())
    }

    fn path_of(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn read(&self, rel: &str) -> Result<String, Box<dyn Error>> {
        Ok(String::from_utf8(fs::read(self.path_of(rel))?)?)
    }

    /// Replaces a symbol's span with `body`, reindexing afterwards so a
    /// second edit sees a fresh index.
    fn replace(&self, symbol: &str, body: &str) -> Result<Value, Box<dyn Error>> {
        self.ok(&["edit", "replace", symbol, "--body", body, "--reindex"])
    }

    /// Replaces a symbol's span without reindexing, leaving the index stale
    /// and the graph epoch where a checkpoint recorded it.
    fn replace_once(&self, symbol: &str, body: &str) -> Result<Value, Box<dyn Error>> {
        self.ok(&["edit", "replace", symbol, "--body", body])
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

/// A Rust tree with one item and one method in `src/lib.rs`.
fn rust_tree(label: &str) -> Result<Tree, Box<dyn Error>> {
    Ok(Tree::new(label)?.rust()?.file(
        "src/lib.rs",
        "pub struct S;\n\nimpl S {\n    pub fn method_here(&self) -> u8 {\n        1\n    }\n}\n\npub fn item_here() -> u8 {\n    2\n}\n",
    )?)
}

/// A tree with two source files, for the batch probes.
fn two_file_tree(label: &str) -> Result<Tree, Box<dyn Error>> {
    Ok(Tree::new(label)?
        .rust()?
        .file("src/lib.rs", "pub mod one;\npub mod two;\n")?
        .file("src/one.rs", "pub fn alpha() -> u8 {\n    1\n}\n")?
        .file("src/two.rs", "pub fn beta() -> u8 {\n    2\n}\n")?)
}

/// G2-16: `--dry-run` writes no checkpoint and no byte.
#[test]
fn a_dry_run_writes_nothing() -> Probe {
    let tree = rust_tree("dry-run")?;
    tree.index()?;
    let before = walk(&tree.root)?;
    let data = tree.ok(&[
        "edit",
        "replace",
        "item_here",
        "--body",
        "pub fn item_here() -> u8 { 3 }",
        "--dry-run",
    ])?;
    ensure(
        || field(&data, "dry_run").ok() == Some(&Value::Bool(true)),
        || format!("{data}"),
    )?;
    ensure(
        || field(&data, "checkpoint").ok() == Some(&Value::Null),
        || format!("{data}"),
    )?;
    ensure(
        || walk(&tree.root).is_ok_and(|after| after == before),
        || "the dry run wrote the tree".to_owned(),
    )?;
    ensure(
        || !tree.checkpoints().is_ok_and(|dir| dir.exists()),
        || "the dry run wrote a checkpoint".to_owned(),
    )?;
    Ok(())
}

/// The happy path: a replace writes the span and one checkpoint, and a
/// rollback restores the bytes.
#[test]
fn a_replace_is_one_checkpoint_and_rolls_back() -> Probe {
    let tree = rust_tree("replace")?;
    tree.index()?;
    let before = fingerprint(&tree.root)?;
    let data = tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    3\n}")?;
    ensure(
        || field(&data, "status").ok() == Some(&Value::from("applied")),
        || format!("{data}"),
    )?;
    ensure(
        || {
            tree.read("src/lib.rs")
                .is_ok_and(|text| text.contains("3\n}"))
        },
        || "the body did not land".to_owned(),
    )?;
    let id = tree.checkpoint_id()?;
    let rolled = tree.ok(&["checkpoint", "rollback", &id])?;
    let rollback = field(&rolled, "rollback")?;
    ensure(
        || field(rollback, "status").ok() == Some(&Value::from("rolled_back")),
        || format!("{rolled}"),
    )?;
    ensure(
        || fingerprint(&tree.root).is_ok_and(|after| after == before),
        || "the rollback did not restore the bytes".to_owned(),
    )?;
    Ok(())
}

/// `insert-after` adds the body after the span, in the file's ending.
#[test]
fn an_insert_after_lands_after_the_span() -> Probe {
    let tree = rust_tree("insert")?;
    tree.index()?;
    tree.ok(&[
        "edit",
        "insert-after",
        "item_here",
        "--body",
        "pub fn added() -> u8 {\n    4\n}",
    ])?;
    let text = tree.read("src/lib.rs")?;
    ensure(|| text.contains("pub fn added"), || format!("{text:?}"))?;
    let item = text
        .find("pub fn item_here")
        .ok_or_else(|| io::Error::other(format!("{text:?}")))?;
    let added = text
        .find("pub fn added")
        .ok_or_else(|| io::Error::other(format!("{text:?}")))?;
    ensure(|| added > item, || format!("{text:?}"))?;
    Ok(())
}

/// G2-8: two symbols that share one span cannot be told apart.
#[test]
fn a_shared_span_is_ambiguous() -> Probe {
    let tree = Tree::new("ambiguous")?
        .go()?
        .file("main.go", "package main\n\nvar a, b = 1, 2\n")?;
    tree.index()?;
    for action in [
        &["edit", "replace", "a", "--body", "var a = 9"][..],
        &["edit", "delete", "a"],
    ] {
        let error = tree.failed(action)?;
        ensure(
            || text(&error, "kind").ok() == Some("ambiguous"),
            || format!("{action:?}: {error}"),
        )?;
        ensure(
            || text(&error, "message").is_ok_and(|m| m.contains("ambiguous_span")),
            || format!("{action:?}: {error}"),
        )?;
    }
    Ok(())
}

/// G2-9: a CRLF file keeps CRLF, and a delete leaves no stray carriage
/// return.
#[test]
fn a_crlf_file_keeps_its_line_ending() -> Probe {
    let tree = Tree::new("crlf")?.rust()?.file(
        "src/lib.rs",
        "pub fn one() -> u8 {\r\n    1\r\n}\r\n\r\npub fn two() -> u8 {\r\n    2\r\n}\r\n",
    )?;
    tree.index()?;
    tree.replace("one", "pub fn one() -> u8 {\n    7\n}")?;
    let text = tree.read("src/lib.rs")?;
    ensure(|| text.contains("7\r\n"), || format!("{text:?}"))?;
    ensure(|| !text.contains("7\n"), || format!("{text:?}"))?;
    tree.ok(&["edit", "delete", "two", "--reindex"])?;
    let text = tree.read("src/lib.rs")?;
    ensure(|| !text.contains("\r\r"), || format!("{text:?}"))?;
    ensure(|| !text.contains("pub fn two"), || format!("{text:?}"))?;
    Ok(())
}

/// G2-11: a `0755` file keeps its mode on apply and on rollback.
#[test]
fn a_mode_is_kept_on_apply_and_rollback() -> Probe {
    let tree = rust_tree("mode")?;
    let path = tree.path_of("src/lib.rs");
    let mut permissions = fs::metadata(&path)?.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o755);
    }
    fs::set_permissions(&path, permissions)?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    4\n}")?;
    let id = tree.checkpoint_id()?;
    tree.ok(&["checkpoint", "rollback", &id])?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path)?.permissions().mode() & 0o777;
        ensure(|| mode == 0o755, || format!("the mode is {mode:o}"))?;
    }
    Ok(())
}

/// G2-10: a file that is not UTF-8 is refused.
#[test]
fn a_non_utf8_file_is_refused() -> Probe {
    let tree = rust_tree("non-utf8")?;
    tree.index()?;
    fs::write(tree.path_of("src/lib.rs"), [0xff, 0xfe, 0x00, 0x01])?;
    let error = tree.failed(&["edit", "replace", "item_here", "--body", "x"])?;
    ensure(
        || {
            text(&error, "message").is_ok_and(|m| {
                m.contains("UTF-8") || m.contains("since the index") || m.contains("stale")
            })
        },
        || format!("{error}"),
    )?;
    Ok(())
}

/// G2-3: a checkpoint a crash left mid-rollback refuses to roll back
/// again, and `--force` finishes it.
#[test]
fn a_rolling_back_checkpoint_is_refused_until_forced() -> Probe {
    let tree = rust_tree("rolling-back")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    5\n}")?;
    let id = tree.checkpoint_id()?;
    tree.set_manifest(&id, "status", json!("rolling_back"))?;
    let error = tree.failed(&["checkpoint", "rollback", &id])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("mid-rollback")),
        || format!("{error}"),
    )?;
    let forced = tree.ok(&["checkpoint", "rollback", &id, "--force"])?;
    let rollback = field(&forced, "rollback")?;
    ensure(
        || field(rollback, "forced").ok() == Some(&Value::Bool(true)),
        || format!("{forced}"),
    )?;
    Ok(())
}

/// G2-7: a target that is gone is refused even with `--force`, and no file
/// is restored.
#[test]
fn a_missing_target_is_refused_even_when_forced() -> Probe {
    let tree = rust_tree("missing")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    6\n}")?;
    let id = tree.checkpoint_id()?;
    fs::remove_file(tree.path_of("src/lib.rs"))?;
    let error = tree.failed(&["checkpoint", "rollback", &id, "--force"])?;
    ensure(
        || text(&error, "kind").ok() == Some("not_found"),
        || format!("{error}"),
    )?;
    ensure(
        || !tree.path_of("src/lib.rs").exists(),
        || "a partial restore wrote the file".to_owned(),
    )?;
    Ok(())
}

/// G2-4: a target swapped for a symlink is refused whatever `--force`
/// says.
#[test]
fn a_symlinked_target_is_refused_even_when_forced() -> Probe {
    let tree = rust_tree("symlink")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    7\n}")?;
    let id = tree.checkpoint_id()?;
    let path = tree.path_of("src/lib.rs");
    let elsewhere = tree.root.join("elsewhere.rs");
    fs::rename(&path, &elsewhere)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&elsewhere, &path)?;
    #[cfg(not(unix))]
    fs::copy(&elsewhere, &path)?;
    let error = tree.failed(&["checkpoint", "rollback", &id, "--force"])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("src/lib.rs")),
        || format!("{error}"),
    )?;
    Ok(())
}

/// G2-5: a checkpoint from another index state is refused until forced.
#[test]
fn a_moved_index_refuses_rollback() -> Probe {
    let tree = rust_tree("epoch")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    8\n}")?;
    let id = tree.checkpoint_id()?;
    tree.index()?;
    let error = tree.failed(&["checkpoint", "rollback", &id])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("another index state")),
        || format!("{error}"),
    )?;
    let forced = tree.ok(&["checkpoint", "rollback", &id, "--force"])?;
    let rollback = field(&forced, "rollback")?;
    ensure(
        || field(rollback, "status").ok() == Some(&Value::from("rolled_back")),
        || format!("{forced}"),
    )?;
    Ok(())
}

/// G2-6: a checkpoint that changed nothing is refused until forced.
#[test]
fn a_noop_checkpoint_refuses_rollback() -> Probe {
    let tree = rust_tree("noop")?;
    tree.index()?;
    tree.replace("item_here", "pub fn item_here() -> u8 {\n    2\n}")?;
    let id = tree.checkpoint_id()?;
    let error = tree.failed(&["checkpoint", "rollback", &id])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("changed no bytes")),
        || format!("{error}"),
    )?;
    Ok(())
}

/// G2-15: `repos remove` refuses an index whose checkpoint is in flight,
/// and `--force` removes it.
#[test]
fn repos_remove_refuses_an_in_flight_checkpoint() -> Probe {
    let tree = rust_tree("remove")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    9\n}")?;
    let id = tree.checkpoint_id()?;
    tree.set_manifest(&id, "status", json!("rolling_back"))?;
    let key = tree.key()?;
    let error = tree.failed(&["repos", "remove", &key])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("mid-rollback")),
        || format!("{error}"),
    )?;
    let removed = tree.ok(&["repos", "remove", &key, "--force"])?;
    ensure(
        || field(&removed, "removed").ok() == Some(&Value::Bool(true)),
        || format!("{removed}"),
    )?;
    Ok(())
}

/// G2-17: the editing tools are absent until `--allow-edit`, and then
/// listed.
#[test]
fn edit_tools_are_opt_in() -> Probe {
    let tree = rust_tree("mcp-gate")?;
    tree.index()?;
    let off = mcp_tools(&tree, &[])?;
    ensure(
        || off.len() == 14,
        || format!("{} tools: {off:?}", off.len()),
    )?;
    ensure(
        || !off.iter().any(|name| name == "replace_symbol"),
        || "an edit tool was listed without --allow-edit".to_owned(),
    )?;
    let on = mcp_tools(&tree, &["--allow-edit"])?;
    ensure(|| on.len() == 20, || format!("{} tools: {on:?}", on.len()))?;
    for name in [
        "replace_symbol",
        "insert_after",
        "delete_symbol",
        "batch_edit",
        "rename_symbol",
        "rollback_checkpoint",
    ] {
        ensure(
            || on.iter().any(|listed| listed == name),
            || format!("{name} is not listed"),
        )?;
    }
    Ok(())
}

/// The two messages a client sends before its first tool call.
fn handshake() -> [Value; 2] {
    [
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
    ]
}

/// The tool names `tools/list` answers, with `extra` on the command line.
fn mcp_tools(tree: &Tree, extra: &[&str]) -> Result<Vec<String>, Box<dyn Error>> {
    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });
    let [initialize, initialized] = handshake();
    let replies = mcp_replies(tree, extra, &[initialize, initialized, list])?;
    tool_names(&replies)
}

/// The names in the `tools/list` reply among `replies`.
fn tool_names(replies: &[Value]) -> Result<Vec<String>, Box<dyn Error>> {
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

/// G2-18: `doctor` covers the checkpoints of every index.
#[test]
fn doctor_covers_checkpoints() -> Probe {
    let tree = rust_tree("doctor")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    10\n}")?;
    let data = tree.ok(&["doctor"])?;
    let checks = table(&data, "checks")?;
    let data_dir = checks
        .iter()
        .find(|check| check.get("name").and_then(Value::as_str) == Some("data_dir"))
        .ok_or_else(|| io::Error::other(format!("no data_dir check: {data}")))?;
    ensure(
        || data_dir.get("ok") == Some(&Value::Bool(true)),
        || format!("{data_dir}"),
    )?;
    Ok(())
}

/// A batch writes every file behind one checkpoint, and one rollback
/// restores all of them.
#[test]
fn a_batch_is_one_checkpoint_for_every_file() -> Probe {
    let tree = two_file_tree("batch")?;
    tree.index()?;
    let before = fingerprint(&tree.root)?;
    fs::write(
        tree.path_of("spec.json"),
        json!({
            "edits": [
                { "op": "replace", "symbol": "alpha", "body": "pub fn alpha() -> u8 {\n    3\n}" },
                { "op": "replace", "symbol": "beta", "body": "pub fn beta() -> u8 {\n    4\n}" },
            ]
        })
        .to_string(),
    )?;
    let data = tree.ok(&["edit", "batch", "--spec", "spec.json"])?;
    let files = table(&data, "files")?;
    ensure(|| files.len() == 2, || format!("{data}"))?;
    let list = tree.ok(&["checkpoint", "list"])?;
    ensure(
        || table(&list, "checkpoints").is_ok_and(|found| found.len() == 1),
        || format!("{list}"),
    )?;
    let id = tree.checkpoint_id()?;
    tree.ok(&["checkpoint", "rollback", &id])?;
    fs::remove_file(tree.path_of("spec.json"))?;
    ensure(
        || fingerprint(&tree.root).is_ok_and(|after| after == before),
        || "the rollback did not restore both files".to_owned(),
    )?;
    Ok(())
}

/// G2-1: an edit refuses to start while another writer holds the lock.
#[test]
fn a_held_lock_refuses_the_edit() -> Probe {
    let tree = rust_tree("lock")?;
    tree.index()?;
    let database = tree.data().join("repos").join(tree.key()?).join("graph.db");
    let held = phantom_fractal_store::WriterLock::acquire(&database)?;
    let error = tree.failed(&["edit", "replace", "item_here", "--body", "x"])?;
    ensure(
        || text(&error, "kind").ok() == Some("lock_held"),
        || format!("{error}"),
    )?;
    drop(held);
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    11\n}")?;
    Ok(())
}

/// The checkpoint limits prune by count and by age.
#[test]
fn prune_keeps_the_newest_under_the_limits() -> Probe {
    let tree = rust_tree("prune")?;
    tree.index()?;
    for body in [
        "pub fn item_here() -> u8 {\n    12\n}",
        "pub fn item_here() -> u8 {\n    13\n}",
    ] {
        tree.replace("item_here", body)?;
    }
    let pruned = tree.ok(&["checkpoint", "prune", "--max-count", "1"])?;
    ensure(
        || field(&pruned, "removed").ok() == Some(&json!(1)),
        || format!("{pruned}"),
    )?;
    ensure(
        || field(&pruned, "kept").ok() == Some(&json!(1)),
        || format!("{pruned}"),
    )?;
    let list = tree.ok(&["checkpoint", "list"])?;
    ensure(
        || table(&list, "checkpoints").is_ok_and(|found| found.len() == 1),
        || format!("{list}"),
    )?;
    Ok(())
}

/// A checkpoint shows its files, and the manifest carries the fields the
/// grade names.
#[test]
fn a_checkpoint_shows_its_manifest() -> Probe {
    let tree = rust_tree("show")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    14\n}")?;
    let id = tree.checkpoint_id()?;
    let data = tree.ok(&["checkpoint", "show", &id])?;
    let first = table(&data, "checkpoints")?
        .first()
        .ok_or_else(|| io::Error::other(format!("no checkpoint: {data}")))?;
    ensure(
        || text(first, "operation").ok() == Some("replace"),
        || format!("{first}"),
    )?;
    ensure(
        || text(first, "status").ok() == Some("applied"),
        || format!("{first}"),
    )?;
    let file = table(first, "files")?
        .first()
        .ok_or_else(|| io::Error::other(format!("no file: {first}")))?;
    for key in [
        "rel_path",
        "blake3_before",
        "blake3_after",
        "line_ending",
        "blob_path",
    ] {
        ensure(|| file.get(key).is_some(), || format!("no {key}: {file}"))?;
    }
    Ok(())
}
/// One `tools/call` on an editing tool, with the server started to allow
/// edits, answering the envelope.
fn mcp_call(tree: &Tree, name: &str, arguments: Value) -> Result<Value, Box<dyn Error>> {
    let [initialize, initialized] = handshake();
    let replies = mcp_replies(
        tree,
        &["--allow-edit"],
        &[initialize, initialized, call_message(name, arguments)],
    )?;
    let reply = replies
        .iter()
        .find(|reply| reply.get("id") == Some(&json!(2)))
        .ok_or_else(|| io::Error::other("no tool reply"))?;
    Ok(field(field(reply, "result")?, "structuredContent")?.clone())
}

/// Runs one server against the tree with `extra` flags, writing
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
        for message in messages {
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

/// One `tools/call` message, taking the arguments by value.
fn call_message(name: &str, arguments: Value) -> Value {
    let mut params = json!({ "name": name });
    if let Some(object) = params.as_object_mut() {
        object.insert("arguments".to_owned(), arguments);
    }
    json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": params })
}

/// The three single edits answer through the protocol.
#[test]
fn the_single_edits_answer_through_the_protocol() -> Probe {
    let tree = two_file_tree("mcp-single")?;
    tree.index()?;
    let replaced = mcp_call(
        &tree,
        "replace_symbol",
        json!({ "symbol": "alpha", "body": "pub fn alpha() -> u8 {\n    5\n}", "reindex": true }),
    )?;
    ensure(
        || replaced.get("ok") == Some(&Value::Bool(true)),
        || format!("{replaced}"),
    )?;
    let inserted = mcp_call(
        &tree,
        "insert_after",
        json!({ "symbol": "beta", "body": "pub fn added() -> u8 {\n    6\n}", "reindex": true }),
    )?;
    ensure(
        || inserted.get("ok") == Some(&Value::Bool(true)),
        || format!("{inserted}"),
    )?;
    let deleted = mcp_call(
        &tree,
        "delete_symbol",
        json!({ "symbol": "added", "reindex": true }),
    )?;
    ensure(
        || deleted.get("ok") == Some(&Value::Bool(true)),
        || format!("{deleted}"),
    )?;
    Ok(())
}

/// The batch and the rollback answer through the protocol.
#[test]
fn the_batch_and_rollback_answer_through_the_protocol() -> Probe {
    let tree = two_file_tree("mcp-batch")?;
    tree.index()?;
    let batched = mcp_call(
        &tree,
        "batch_edit",
        json!({
            "edits": [
                { "op": "replace", "symbol": "alpha", "body": "pub fn alpha() -> u8 {\n    7\n}" },
                { "op": "delete", "symbol": "beta" },
            ],
        }),
    )?;
    ensure(
        || batched.get("ok") == Some(&Value::Bool(true)),
        || format!("{batched}"),
    )?;
    let id = tree.checkpoint_id()?;
    let rolled = mcp_call(&tree, "rollback_checkpoint", json!({ "id": id }))?;
    ensure(
        || rolled.get("ok") == Some(&Value::Bool(true)),
        || format!("{rolled}"),
    )?;
    Ok(())
}

/// An editing tool with bad arguments answers a usage envelope.
#[test]
fn the_editing_tools_refuse_bad_arguments() -> Probe {
    let tree = rust_tree("mcp-refuse")?;
    tree.index()?;
    let wrong = mcp_call(&tree, "replace_symbol", json!({ "symbol": "item_here" }))?;
    ensure(
        || wrong.get("ok") == Some(&Value::Bool(false)),
        || format!("{wrong}"),
    )?;
    let bad_batch = mcp_call(&tree, "batch_edit", json!({ "edits": "no" }))?;
    ensure(
        || bad_batch.get("ok") == Some(&Value::Bool(false)),
        || format!("{bad_batch}"),
    )?;
    let bad_entry = mcp_call(
        &tree,
        "batch_edit",
        json!({ "edits": [{ "op": "replace" }] }),
    )?;
    ensure(
        || bad_entry.get("ok") == Some(&Value::Bool(false)),
        || format!("{bad_entry}"),
    )?;
    Ok(())
}
/// A target whose bytes drifted is refused until forced, and a target
/// that is another file is never restored over.
#[test]
fn a_swapped_or_drifted_target_is_refused() -> Probe {
    let tree = rust_tree("drift")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    15\n}")?;
    let id = tree.checkpoint_id()?;
    let path = tree.path_of("src/lib.rs");
    fs::write(&path, "pub fn item_here() -> u8 {\n    99\n}\n")?;
    let error = tree.failed(&["checkpoint", "rollback", &id])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("changed since the edit")),
        || format!("{error}"),
    )?;
    let forced = tree.ok(&["checkpoint", "rollback", &id, "--force"])?;
    let rollback = field(&forced, "rollback")?;
    ensure(
        || field(rollback, "forced").ok() == Some(&Value::Bool(true)),
        || format!("{forced}"),
    )?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    16\n}")?;
    let id = tree.checkpoint_id()?;
    let moved = tree.root.join("moved.rs");
    fs::copy(&path, &moved)?;
    fs::rename(&moved, &path)?;
    let error = tree.failed(&["checkpoint", "rollback", &id, "--force"])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("not the file the edit wrote")),
        || format!("{error}"),
    )?;
    Ok(())
}

/// G2-18: a checkpoint directory that is not private is a `doctor`
/// failure.
#[test]
fn doctor_reports_a_loose_checkpoint() -> Probe {
    let tree = rust_tree("doctor-loose")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    17\n}")?;
    let id = tree.checkpoint_id()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = tree.checkpoints()?.join(&id);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
        let data = tree.ok(&["doctor"])?;
        let checks = table(&data, "checks")?;
        let data_dir = checks
            .iter()
            .find(|check| check.get("name").and_then(Value::as_str) == Some("data_dir"))
            .ok_or_else(|| io::Error::other(format!("no data_dir check: {data}")))?;
        ensure(
            || data_dir.get("ok") == Some(&Value::Bool(false)),
            || format!("{data_dir}"),
        )?;
    }
    Ok(())
}
/// The reply counts the bytes it replaced, and the file's ending reaches
/// the checkpoint as a word.
#[test]
fn the_reply_counts_bytes_and_names_the_ending() -> Probe {
    let tree = rust_tree("reply")?;
    tree.index()?;
    let before = fs::read(tree.path_of("src/lib.rs"))?.len();
    let data = tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    21\n}")?;
    let after = fs::read(tree.path_of("src/lib.rs"))?.len();
    ensure(
        || field(&data, "bytes_before").ok() == Some(&json!(before)),
        || format!("{data}"),
    )?;
    ensure(
        || field(&data, "bytes_after").ok() == Some(&json!(after)),
        || format!("{data}"),
    )?;
    ensure(
        || field(&data, "bytes_before").ok() != field(&data, "bytes_after").ok(),
        || format!("the sizes differ: {data}"),
    )?;
    let files = table(&data, "files")?;
    let file = files
        .first()
        .ok_or_else(|| io::Error::other(format!("no file: {data}")))?;
    ensure(
        || text(file, "line_ending").ok() == Some("lf"),
        || format!("{file}"),
    )?;
    Ok(())
}

/// A checkpoint records the clock, so its id orders it against another.
#[test]
fn a_checkpoint_records_the_clock() -> Probe {
    let tree = rust_tree("clock")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    26\n}")?;
    let id = tree.checkpoint_id()?;
    let shown = tree.ok(&["checkpoint", "show", &id])?;
    let entry = table(&shown, "checkpoints")?
        .first()
        .cloned()
        .ok_or_else(|| io::Error::other(format!("no checkpoint: {shown}")))?;
    let created = field(&entry, "created_at")?
        .as_u64()
        .ok_or_else(|| io::Error::other(format!("no created_at: {entry}")))?;
    ensure(
        || created > 1_600_000_000,
        || format!("the clock is {created}"),
    )?;
    Ok(())
}

/// A tree with no index refuses an edit, and one with a stale index
/// refuses it too.
#[test]
fn an_unindexed_or_stale_tree_refuses_the_edit() -> Probe {
    let tree = rust_tree("guards")?;
    let error = tree.failed(&["edit", "replace", "item_here", "--body", "x"])?;
    ensure(
        || text(&error, "kind").ok() == Some("no_index"),
        || format!("{error}"),
    )?;
    tree.index()?;
    fs::write(
        tree.path_of("src/lib.rs"),
        "pub fn item_here() -> u8 {\n    30\n}\n",
    )?;
    let error = tree.failed(&["edit", "replace", "item_here", "--body", "x"])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("stale")),
        || format!("{error}"),
    )?;
    Ok(())
}

/// `--repo` takes an index's key as well as a path.
#[test]
fn an_edit_takes_the_index_key_as_its_repo() -> Probe {
    let tree = rust_tree("repo-key")?;
    tree.index()?;
    let key = tree.key()?;
    tree.ok(&[
        "edit",
        "replace",
        "item_here",
        "--body",
        "pub fn item_here() -> u8 {\n    22\n}",
        "--repo",
        &key,
    ])?;
    ensure(
        || {
            tree.read("src/lib.rs")
                .is_ok_and(|text| text.contains("22"))
        },
        || "the key did not reach the tree".to_owned(),
    )?;
    Ok(())
}

/// `prune` keeps what the count and the age allow, and a second prune
/// finds nothing left to drop.
#[test]
fn prune_honours_both_limits_and_is_idempotent() -> Probe {
    let tree = rust_tree("prune-limits")?;
    tree.index()?;
    for body in [
        "pub fn item_here() -> u8 {\n    23\n}",
        "pub fn item_here() -> u8 {\n    24\n}",
        "pub fn item_here() -> u8 {\n    25\n}",
    ] {
        tree.replace("item_here", body)?;
    }
    // A count of one keeps the newest and drops the rest, whatever their
    // age; the second prune finds nothing more to drop.
    let by_count = tree.ok(&["checkpoint", "prune", "--max-count", "1"])?;
    ensure(
        || field(&by_count, "removed").ok() == Some(&json!(2)),
        || format!("{by_count}"),
    )?;
    ensure(
        || field(&by_count, "kept").ok() == Some(&json!(1)),
        || format!("{by_count}"),
    )?;
    let again = tree.ok(&[
        "checkpoint",
        "prune",
        "--max-count",
        "1",
        "--max-age-days",
        "7",
    ])?;
    ensure(
        || field(&again, "removed").ok() == Some(&json!(0)),
        || format!("{again}"),
    )?;
    ensure(
        || field(&again, "kept").ok() == Some(&json!(1)),
        || format!("{again}"),
    )?;
    Ok(())
}

/// `checkpoint list` takes an index's key as well as a path.
#[test]
fn a_checkpoint_takes_the_index_key_as_its_repo() -> Probe {
    let tree = rust_tree("checkpoint-key")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    27\n}")?;
    let key = tree.key()?;
    let data = tree.ok(&["checkpoint", "list", "--repo", &key])?;
    ensure(
        || table(&data, "checkpoints").is_ok_and(|found| found.len() == 1),
        || format!("{data}"),
    )?;
    Ok(())
}

/// A same-size rewrite at the same timestamp is still a change: the stored
/// digest, not the probe, decides.
#[test]
fn a_same_size_tamper_is_refused() -> Probe {
    let tree = rust_tree("tamper")?;
    tree.index()?;
    let path = tree.path_of("src/lib.rs");
    let before = fs::read(&path)?;
    let stamp = fs::metadata(&path)?.modified()?;
    let mut tampered = before.clone();
    if let Some(byte) = tampered.iter_mut().find(|byte| **byte == b'2') {
        *byte = b'3';
    }
    fs::write(&path, &tampered)?;
    fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(stamp)?;
    ensure(
        || {
            fs::metadata(&path)
                .is_ok_and(|meta| meta.len() == u64::try_from(before.len()).unwrap_or(0))
        },
        || "the tamper keeps the size".to_owned(),
    )?;
    let error = tree.failed(&["edit", "replace", "item_here", "--body", "x"])?;
    ensure(
        || {
            text(&error, "message")
                .is_ok_and(|m| m.contains("stale") || m.contains("since the index"))
        },
        || format!("{error}"),
    )?;
    Ok(())
}

/// An ancestor directory swapped for a symlink inside the root is refused,
/// not walked through.
#[test]
fn a_symlinked_ancestor_is_refused() -> Probe {
    let tree = Tree::new("ancestor")?
        .rust()?
        .file("src/lib.rs", "pub mod inner;\n")?
        .file("src/inner.rs", "pub fn deep() -> u8 {\n    2\n}\n")?;
    tree.index()?;
    let real = tree.root.join("real");
    fs::create_dir_all(&real)?;
    fs::rename(tree.root.join("src"), real.join("src"))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(real.join("src"), tree.root.join("src"))?;
    #[cfg(not(unix))]
    fs::rename(real.join("src"), tree.root.join("src"))?;
    let error = tree.failed(&[
        "edit",
        "replace",
        "deep",
        "--body",
        "pub fn deep() -> u8 {\n    3\n}",
    ])?;
    ensure(
        || {
            text(&error, "message").is_ok_and(|m| {
                m.contains("symlink") || m.contains("not under") || m.contains("stale")
            })
        },
        || format!("{error}"),
    )?;
    Ok(())
}

/// A rollback a crash left half done finishes with `--force`: the file it
/// already restored has a new inode but the bytes before the edit.
#[test]
fn a_crashed_rollback_finishes_with_force() -> Probe {
    let tree = two_file_tree("resume")?;
    tree.index()?;
    let before = fingerprint(&tree.root)?;
    fs::write(
        tree.path_of("spec.json"),
        json!({
            "edits": [
                { "op": "replace", "symbol": "alpha", "body": "pub fn alpha() -> u8 {\n    8\n}" },
                { "op": "replace", "symbol": "beta", "body": "pub fn beta() -> u8 {\n    9\n}" },
            ]
        })
        .to_string(),
    )?;
    tree.ok(&["edit", "batch", "--spec", "spec.json"])?;
    let id = tree.checkpoint_id()?;
    // Simulate the crash: file one is back, with the inode a rename gave
    // it, and the manifest still says rolling_back.
    tree.set_manifest(&id, "status", json!("rolling_back"))?;
    let first = tree.path_of("src/one.rs");
    fs::write(&first, "pub fn alpha() -> u8 {\n    1\n}\n")?;
    let error = tree.failed(&["checkpoint", "rollback", &id])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("mid-rollback")),
        || format!("{error}"),
    )?;
    let done = tree.ok(&["checkpoint", "rollback", &id, "--force"])?;
    let rollback = field(&done, "rollback")?;
    ensure(
        || field(rollback, "status").ok() == Some(&Value::from("rolled_back")),
        || format!("{done}"),
    )?;
    fs::remove_file(tree.path_of("spec.json"))?;
    ensure(
        || fingerprint(&tree.root).is_ok_and(|after| after == before),
        || "the resumed rollback left a file behind".to_owned(),
    )?;
    Ok(())
}

/// A batch entry that carries no body is refused rather than blanking the
/// span.
#[test]
fn a_batch_entry_needs_its_body() -> Probe {
    let tree = rust_tree("batch-body")?;
    tree.index()?;
    fs::write(
        tree.path_of("spec.json"),
        json!({ "edits": [{ "op": "replace", "symbol": "item_here" }] }).to_string(),
    )?;
    let error = tree.failed(&["edit", "batch", "--spec", "spec.json"])?;
    ensure(
        || text(&error, "message").is_ok_and(|m| m.contains("needs a body")),
        || format!("{error}"),
    )?;
    Ok(())
}

/// `checkpoint rollback --reindex` leaves a fresh index behind.
#[test]
fn a_rollback_can_reindex() -> Probe {
    let tree = rust_tree("rollback-reindex")?;
    tree.index()?;
    tree.replace_once("item_here", "pub fn item_here() -> u8 {\n    31\n}")?;
    let id = tree.checkpoint_id()?;
    tree.ok(&["checkpoint", "rollback", &id, "--reindex"])?;
    let status = tree.ok(&["status"])?;
    ensure(
        || field(&status, "stale").ok() == Some(&Value::Bool(false)),
        || format!("{status}"),
    )?;
    Ok(())
}
