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

#[test]
fn default_impact_source_ts_module_uses_returns_none() {
    use phantom_fractal_analyze::ImpactSource;
    use phantom_fractal_store::{CallHit, StoreError, SymbolFacts};

    struct Minimal;

    impl ImpactSource for Minimal {
        fn callers(&self, _id: i64) -> Result<Vec<CallHit>, StoreError> {
            Ok(Vec::new())
        }

        fn facts(&self, _id: i64) -> Result<Option<SymbolFacts>, StoreError> {
            Ok(None)
        }

        fn unresolved_named(&self, _name: &str) -> Result<i64, StoreError> {
            Ok(0)
        }

        fn macro_args_named(&self, _name: &str) -> Result<i64, StoreError> {
            Ok(0)
        }

        fn rs_skipped(&self) -> Result<Option<u64>, StoreError> {
            Ok(Some(0))
        }
    }

    assert_eq!(Minimal.ts_module_uses().expect("default"), None);
}

fn impact_for(store: &Store, name: &str) -> phantom_fractal_analyze::Impact {
    use phantom_fractal_analyze::{ImpactOptions, impact};

    let id = store
        .symbols_matching(name)
        .expect("match")
        .first()
        .expect("hit")
        .id;
    impact(store, id, &ImpactOptions::default()).expect("impact")
}

#[test]
fn store_ts_module_uses_scopes_computed_calls() {
    use phantom_fractal_analyze::CompletenessReason;

    let tmp =
        TempDir(std::env::temp_dir().join(format!("phantom-ts-store-uses-{}", process::id())));
    let repo = tmp.0.join("repo");
    fs::create_dir_all(repo.join("src")).expect("mkdir");
    for (rel, body) in [
        ("package.json", r#"{"name":"scope","private":true}"#),
        (
            "tsconfig.json",
            r#"{"compilerOptions":{"moduleResolution":"bundler"}}"#,
        ),
        (
            "src/merge.ts",
            "export const mergeHeaders = (a: string) => a;\n",
        ),
        ("src/u.ts", "export function run() { return 1; }\n"),
        (
            "src/a.ts",
            "import * as ns from \"./u\";\nexport function go(k: \"run\") { return ns[k](); }\n",
        ),
    ] {
        fs::write(repo.join(rel), body).expect(rel);
    }
    let mut store = Store::open(&tmp.0.join("graph.db")).expect("open");
    index(&repo, &mut store).expect("index");

    let merge = impact_for(&store, "mergeHeaders");
    assert!(merge.exact && merge.intra_repo_exact);
    let run = impact_for(&store, "run");
    assert!(!run.exact && !run.intra_repo_exact);
    assert!(
        run.reasons
            .iter()
            .any(|r| r.reason == CompletenessReason::TypeScriptDynamicImport)
    );
}
