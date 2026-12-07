//! `const` arrow functions and constants index under their own names, and
//! calls into them resolve across `../` imports and from inside arrow bodies.
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

use std::fs;

use phantom_fractal_extract::index;
use phantom_fractal_store::{CallHit, Store, SymbolMatch};
use tempfile::{TempDir, tempdir};

const FILES: &[(&str, &str)] = &[
    (
        "src/utils/merge.ts",
        "type Eq = (a: string, b: string) => Promise<boolean>;\n\
         export const mergeHeaders = (a: string, b: string) => a + b;\n\
         export const timingSafeEqual: Eq = async (\n  a,\n  b,\n) => a === b;\n\
         export const SUBSCRIPTION_ID_META_KEY = 'subscription';\n\
         export const wrapped = ((x: number) => x) as (x: number) => number;\n",
    ),
    (
        "src/core/Ky.ts",
        "import {mergeHeaders, timingSafeEqual, wrapped} from '../utils/merge.js';\n\
         export class Ky {\n  constructor() {\n    mergeHeaders('a', 'b');\n  }\n}\n\
         export const caller = async () => {\n  await timingSafeEqual('a', 'b');\n  return wrapped(1);\n};\n",
    ),
    (
        "src/core/local.ts",
        "export const callee = () => 1;\nexport const caller2 = () => {\n  return callee();\n};\n",
    ),
    (
        "src/middleware/compress/index.ts",
        "import { mergeHeaders } from '../../utils/merge'\n\
         export function compress() {\n  return mergeHeaders('x', 'y')\n}\n",
    ),
    (
        "src/middleware/basic-auth/index.ts",
        "import { timingSafeEqual } from '../../utils/merge'\n\
         export const basicAuth = (o: { u: string }) => {\n  \
         return async function basicAuth(ctx: { u: string }) {\n    \
         await Promise.all([timingSafeEqual(o.u, ctx.u)])\n  }\n}\n",
    ),
];

fn indexed() -> (TempDir, Store) {
    let dir = tempdir().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("package.json"),
        r#"{"name":"consts","private":true}"#,
    )
    .unwrap();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"moduleResolution":"bundler"}}"#,
    )
    .unwrap();
    for (rel, content) in FILES {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let mut store = Store::open(&dir.path().join("graph.db")).expect("open store");
    index(&root, &mut store).expect("index");
    (dir, store)
}

fn one(store: &Store, name: &str) -> SymbolMatch {
    let hits = store.symbols_matching(name).expect("symbols_matching");
    assert_eq!(hits.len(), 1, "`{name}` -> {hits:?}");
    hits.into_iter().next().unwrap()
}

fn callers(store: &Store, name: &str) -> Vec<CallHit> {
    store.callers(one(store, name).id).expect("callers")
}

fn sites(hits: &[CallHit]) -> Vec<(String, Option<i64>, String)> {
    hits.iter()
        .map(|h| (h.file.clone(), h.line, h.reason.clone()))
        .collect()
}

#[test]
fn const_items_carry_their_names_and_kinds() {
    let (_dir, store) = indexed();
    for (name, kind, line) in [
        ("mergeHeaders", "function", 2),
        ("timingSafeEqual", "function", 3),
        ("SUBSCRIPTION_ID_META_KEY", "var", 7),
        ("wrapped", "function", 8),
    ] {
        let hit = one(&store, name);
        assert_eq!((hit.kind.as_str(), hit.line), (kind, Some(line)), "{name}");
        assert_eq!(hit.file, "src/utils/merge.ts", "{name}");
    }
    assert!(store.symbols_matching("default").unwrap().is_empty());
}

#[test]
fn calls_resolve_through_parent_dir_imports() {
    let (_dir, store) = indexed();
    let hits = callers(&store, "mergeHeaders");
    assert_eq!(
        sites(&hits),
        vec![
            ("src/core/Ky.ts".to_owned(), Some(4), "use-alias".to_owned()),
            (
                "src/middleware/compress/index.ts".to_owned(),
                Some(3),
                "use-alias".to_owned()
            ),
        ]
    );
    assert!(
        hits.iter()
            .all(|h| (h.confidence - 1.0).abs() < f64::EPSILON)
    );
}

#[test]
fn calls_from_arrow_bodies_name_the_arrow() {
    let (_dir, store) = indexed();
    let caller = one(&store, "caller").id;
    let hits = callers(&store, "wrapped");
    assert_eq!(
        sites(&hits),
        vec![("src/core/Ky.ts".to_owned(), Some(9), "use-alias".to_owned())]
    );
    assert_eq!(hits[0].symbol, caller);
    let local = callers(&store, "callee");
    assert_eq!(
        sites(&local),
        vec![("src/core/local.ts".to_owned(), Some(3), "local".to_owned())]
    );
    assert_eq!(local[0].symbol, one(&store, "caller2").id);
}

#[test]
fn calls_in_a_returned_closure_stay_with_the_factory() {
    let (_dir, store) = indexed();
    let hits = callers(&store, "timingSafeEqual");
    assert_eq!(
        sites(&hits),
        vec![
            ("src/core/Ky.ts".to_owned(), Some(8), "use-alias".to_owned()),
            (
                "src/middleware/basic-auth/index.ts".to_owned(),
                Some(4),
                "use-alias".to_owned()
            ),
        ]
    );
    assert_eq!(hits[0].symbol, one(&store, "caller").id);
    assert_eq!(hits[1].symbol, one(&store, "basicAuth").id);
}
