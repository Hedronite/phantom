//! A Go file that reaches the scan backstop must leave `impact` inexact with
//! `parse_skipped_files`, through the real `fract` binary: on an incremental
//! reindex and on a full rebuild (SPEC-w17 G3 F1). A shorter chain of the same
//! shape, under the backstop, stays exactly answerable.
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use support::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_fract");
/// `x==i||` per link; the scan holds two frames per link, so ~55k links stay
/// under the 131,072-frame backstop and ~80k links pass it.
const UNDER: usize = 55_000;
const OVER: usize = 80_000;
const APP: &str = "package p\n\nimport \"example.com/budget/internal/core\"\n\nfunc Call() int {\n\treturn core.Leaf()\n}\n";

/// A tree whose `app.go` calls `internal/core`'s `Leaf`.
struct Tree {
    tmp: TempDir,
    repo: PathBuf,
}

impl Tree {
    fn new(label: &str) -> Self {
        let tmp = TempDir::new(label);
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join("internal/core")).expect("repo");
        fs::write(
            repo.join("go.mod"),
            "module example.com/budget\n\ngo 1.26\n",
        )
        .expect("go.mod");
        fs::write(
            repo.join("internal/core/core.go"),
            "package core\n\nfunc Leaf() int { return 1 }\n",
        )
        .expect("core");
        fs::write(repo.join("app.go"), APP).expect("app");
        Self { tmp, repo }
    }

    fn data_dir(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    fn command(&self, data: &Path) -> Command {
        let mut command = Command::new(BIN);
        command
            .current_dir(&self.repo)
            .env("PHANTOM_FRACTAL_DATA", data);
        command
    }

    /// The `data` of the JSON envelope of one successful run.
    fn data(&self, args: &[&str], data: &Path) -> Value {
        let out = self.command(data).args(args).output().expect("run");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let envelope: Value = serde_json::from_slice(&out.stdout).expect("JSON envelope");
        assert_eq!(envelope["ok"], true, "{args:?}: {envelope}");
        envelope["data"].clone()
    }

    fn index(&self, data: &Path) {
        self.data(&["index", "."], data);
    }

    /// `impact core.Leaf`, as the `(exact, named reasons)` pair QA reads.
    fn impact(&self, data: &Path) -> (bool, Vec<String>) {
        let body = self.data(&["impact", "core.Leaf"], data);
        let exact = body["exact"].as_bool().expect("exact");
        let reasons = body["reasons"]
            .as_array()
            .expect("reasons")
            .iter()
            .map(|row| row["reason"].as_str().expect("reason").to_owned())
            .collect();
        (exact, reasons)
    }
}

/// `APP` with `Call` kept and a `||` chain of `terms` links in `Wide`.
fn chained(terms: usize) -> String {
    let mut body = String::from(
        "package p\n\nimport \"example.com/budget/internal/core\"\n\nfunc Call() int {\n\treturn core.Leaf()\n}\n\nfunc Wide(x int) bool {\n\treturn ",
    );
    for i in 0..terms {
        if i > 0 {
            body.push_str("||");
        }
        body.push_str(&format!("x=={i}"));
    }
    body.push_str("\n}\n");
    body
}

fn assert_parse_skipped(label: &str, (exact, reasons): (bool, Vec<String>)) {
    assert!(!exact, "{label}: a budget-skipped file must not be exact");
    assert!(
        reasons.iter().any(|reason| reason == "parse_skipped_files"),
        "{label}: expected parse_skipped_files, got {reasons:?}"
    );
}

#[test]
fn scan_budget_sources_make_impact_inexact() {
    let tree = Tree::new("go-scan-budget-impact");
    let data = tree.data_dir("data");
    let control = tree.data_dir("control");
    tree.index(&data);
    assert_eq!(
        tree.impact(&data),
        (true, Vec::new()),
        "the clean index must be exactly answerable"
    );

    fs::write(tree.repo.join("app.go"), chained(UNDER)).expect("grow app.go");
    tree.index(&data);
    assert_eq!(
        tree.impact(&data),
        (true, Vec::new()),
        "a chain under the backstop must stay exact"
    );
    tree.index(&control);
    assert_eq!(
        tree.impact(&control),
        (true, Vec::new()),
        "the same chain on a fresh index must stay exact"
    );

    fs::write(tree.repo.join("app.go"), chained(OVER)).expect("grow past the backstop");
    tree.index(&data);
    assert_parse_skipped("incremental reindex", tree.impact(&data));

    fs::remove_dir_all(&data).expect("wipe data");
    tree.index(&data);
    assert_parse_skipped("full rebuild", tree.impact(&data));

    fs::write(tree.repo.join("app.go"), APP).expect("restore app.go");
    tree.index(&data);
    assert_eq!(
        tree.impact(&data),
        (true, Vec::new()),
        "a file under the backstop again must clear the reason"
    );
}
