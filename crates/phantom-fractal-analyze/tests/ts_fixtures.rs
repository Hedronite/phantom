//! Verifies TypeScript fixtures under `fixtures/ts-*` against EXPECTED.md front matter.
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use phantom_fractal_extract::index;
use phantom_fractal_store::Store;

const FIXTURES_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures");
const FIXTURES: &[&str] = &["ts-basic", "ts-barrels-paths", "ts-classes-jsx"];

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "phantom-ts-fixture-{}-{}",
            process::id(),
            FIXTURES.len()
        )))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn ts_fixtures_have_expected_frontmatter_and_index() {
    for name in FIXTURES {
        let expected = fs::read_to_string(Path::new(FIXTURES_DIR).join(name).join("EXPECTED.md"))
            .expect("EXPECTED.md");
        assert!(expected.starts_with("---"));
        assert!(expected.contains("[[foundry/phantom/specs/SPEC-w18]]"));
    }
    let tmp = TempDir::new();
    let db = tmp.0.join("graph.db");
    let mut store = Store::open(&db).expect("open");
    index(&Path::new(FIXTURES_DIR).join("ts-basic"), &mut store).expect("index ts-basic");
}
