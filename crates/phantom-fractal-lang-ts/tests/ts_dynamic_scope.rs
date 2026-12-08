//! Scoped TypeScript dynamic calls: optional chaining is static, the
//! global and computed sentinels are apart, a name read as a value is a
//! value reference, and the impact reasons follow from them.

use std::error::Error;
use std::fmt::Debug;
use std::fs;

use phantom_fractal_analyze::{CompletenessReason, Impact, ImpactOptions, impact};
use phantom_fractal_extract::index;
use phantom_fractal_lang::{Extract, Language, RefKind};
use phantom_fractal_lang_ts::TsLanguage;
use phantom_fractal_store::Store;
use tempfile::{TempDir, tempdir};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const GLOBAL: &str = "__ts_dynamic_global__";
const COMPUTED: &str = "__ts_dynamic_computed__";

fn check_eq<T: Debug + PartialEq<U>, U: Debug>(got: &T, want: &U, ctx: &str) -> TestResult {
    if got != want {
        return Err(format!("{ctx}: got {got:?}, want {want:?}").into());
    }
    Ok(())
}

fn extract(path: &str, source: &str) -> TestResult<Extract> {
    Ok(TsLanguage::new().extract_path(path, source)?)
}

/// `(kind, last_segment, text)` of every reference.
fn refs(source: &str) -> TestResult<Vec<(RefKind, String, String)>> {
    Ok(extract("a.ts", source)?
        .refs
        .into_iter()
        .map(|r| (r.kind, r.last_segment, r.text))
        .collect())
}

fn segments(source: &str) -> TestResult<Vec<String>> {
    Ok(refs(source)?
        .into_iter()
        .map(|(_, segment, _)| segment)
        .collect())
}

fn value_refs(path: &str, source: &str) -> TestResult<Vec<String>> {
    Ok(extract(path, source)?
        .refs
        .into_iter()
        .filter(|r| r.kind == RefKind::ValueRef)
        .map(|r| r.last_segment)
        .collect())
}

#[test]
fn static_optional_calls_are_method_calls_by_name() -> TestResult {
    for (source, segment, text) in [
        ("obj?.m();", "m", "obj.m"),
        (
            "globalThis.performance?.now();",
            "now",
            "globalThis.performance.now",
        ),
        ("a?.b?.c();", "c", "a.b.c"),
        ("a?.b?.();", "b", "a.b"),
    ] {
        let calls: Vec<_> = refs(source)?
            .into_iter()
            .filter(|(kind, _, _)| *kind != RefKind::ValueRef)
            .collect();
        check_eq(
            &calls,
            &[(RefKind::MethodCall, segment.to_owned(), text.to_owned())],
            source,
        )?;
    }
    let private = extract(
        "a.ts",
        "class K { #c?: AbortController; stop() { this.#c?.abort(); } }",
    )?;
    let abort = private
        .refs
        .iter()
        .find(|r| r.kind == RefKind::MethodCall)
        .ok_or("missing abort method call")?;
    check_eq(&abort.last_segment, &"abort", "abort segment")?;
    check_eq(
        &abort.receiver.as_deref(),
        &Some("this.#c"),
        "abort receiver",
    )?;
    check_eq(
        &refs("fn?.();")?,
        &[(RefKind::Call, "fn".to_owned(), "fn".to_owned())],
        "fn?.()",
    )
}

#[test]
fn computed_and_global_callees_take_their_own_sentinels() -> TestResult {
    for (source, sentinel) in [
        ("obj[k]();", COMPUTED),
        ("obj?.[k]();", COMPUTED),
        ("obj[\"m\"]();", COMPUTED),
        ("(a?.b)();", COMPUTED),
        ("new obj[k]();", COMPUTED),
        ("eval(\"x\");", GLOBAL),
        ("window[\"eval\"]();", GLOBAL),
        ("new Function(\"x\");", GLOBAL),
        ("import(spec);", GLOBAL),
        ("require(spec);", GLOBAL),
        ("require();", GLOBAL),
    ] {
        let segs = segments(source)?;
        if !segs.iter().any(|s| s == sentinel) {
            return Err(format!("{source}: missing {sentinel} in {:?}", refs(source)?).into());
        }
        let other = if sentinel == GLOBAL { COMPUTED } else { GLOBAL };
        if segs.iter().any(|s| s == other) {
            return Err(format!("{source}: unexpected {other}").into());
        }
    }
    check_eq(&segments("new Thing();")?, &["Thing"], "new Thing")?;
    check_eq(&segments("plain();")?, &["plain"], "plain")
}

#[test]
fn a_module_level_name_read_as_a_value_is_a_value_reference() -> TestResult {
    for source in [
        "const t = { m };",
        "const t = { fn: m };",
        "const t = [m];",
        "const f = m;",
        "let f; f = m;",
        "let f; f ||= m;",
        "run(m);",
        "m.call(null);",
        "m.apply(null, []);",
        "m.bind(null);",
        "export default m;",
        "const f = c ? m : n;",
        "const f = a ?? m;",
        "function g() { return m; }",
        "const g = () => m;",
        "const t = [...m];",
        "const f = (m);",
        "const f = (0, m);",
        "const f = m as F;",
        "const f = m satisfies F;",
        "const f = m!;",
        "@m class C {}",
        "const g = (cb = m) => cb;",
        "function g(cb = m) { return cb; }",
        "const { a = m } = o;",
        "class C { h = m; }",
    ] {
        if !value_refs("a.ts", source)?.iter().any(|s| s == "m") {
            return Err(format!("{source}: missing value ref in {:?}", refs(source)?).into());
        }
    }
    if !value_refs("a.tsx", "const x = <A on={m} />;")?
        .iter()
        .any(|s| s == "m")
    {
        return Err("missing jsx value ref".into());
    }
    Ok(())
}

#[test]
fn calls_bindings_locals_and_plain_reads_are_not_value_references() -> TestResult {
    for source in [
        "m();",
        "const m = 1;",
        "let m; m = 1;",
        "function f(m) { run(m); }",
        "function f() { const m = g; return [m]; }",
        "const f = (m) => run(m);",
        "function f() { const m = 1; return { m }; }",
        "typeof m;",
        "!m;",
        "m.x;",
        "import { m } from \"./m\";",
        "export { m } from \"./m\";",
        "const t = { m: 1 };",
    ] {
        if value_refs("a.ts", source)?.iter().any(|s| s == "m") {
            return Err(format!("{source}: unexpected value ref in {:?}", refs(source)?).into());
        }
    }
    Ok(())
}

const PACKAGE: &str = r#"{"name":"scope","private":true}"#;

fn indexed(package: &str, files: &[(&str, &str)]) -> TestResult<(TempDir, Store)> {
    let dir = tempdir()?;
    let root = dir.path().join("repo");
    fs::create_dir_all(&root)?;
    fs::write(root.join("package.json"), package)?;
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"moduleResolution":"bundler"}}"#,
    )?;
    for (rel, content) in files {
        let path = root.join(rel);
        let parent = path.parent().ok_or("missing parent directory")?;
        fs::create_dir_all(parent)?;
        fs::write(path, content)?;
    }
    let mut store = Store::open(&dir.path().join("graph.db"))?;
    index(&root, &mut store)?;
    Ok((dir, store))
}

fn symbol_impact(store: &Store, query: &str) -> TestResult<Impact> {
    let hits = store.symbols_matching(query)?;
    check_eq(&hits.len(), &1, query)?;
    let id = hits.first().ok_or("missing hit")?.id;
    Ok(impact(store, id, &ImpactOptions::default())?)
}

/// `(exact, intra_repo_exact, reasons)` of the one symbol `query` names.
fn verdict(store: &Store, query: &str) -> TestResult<(bool, bool, Vec<&'static str>)> {
    let got = symbol_impact(store, query)?;
    let reasons = got.reasons.iter().map(|r| r.reason.as_str()).collect();
    Ok((got.exact, got.intra_repo_exact, reasons))
}

const MERGE: &str = "export const mergeHeaders = (a: string) => a;\n";

#[test]
fn a_public_library_function_with_no_gaps_is_exact_inside_the_tree() -> TestResult {
    let files = [
        ("src/merge.ts", MERGE),
        (
            "src/ky.ts",
            "import { mergeHeaders } from \"./merge\";\nexport function go() { return mergeHeaders(\"x\"); }\n",
        ),
    ];
    let (_dir, private) = indexed(PACKAGE, &files)?;
    check_eq(
        &verdict(&private, "mergeHeaders")?,
        &(true, true, vec![]),
        "private",
    )?;
    let (_dir, public) = indexed(r#"{"name":"scope","private":false}"#, &files)?;
    check_eq(
        &verdict(&public, "mergeHeaders")?,
        &(false, true, vec!["external_users_possible"]),
        "public",
    )
}

#[test]
fn types_and_constants_are_never_exact() -> TestResult {
    let (_dir, store) = indexed(
        PACKAGE,
        &[(
            "src/keys.ts",
            "export const KEY = \"x\";\nexport type Alias = string;\nexport interface Shape {}\n",
        )],
    )?;
    for name in ["KEY", "Alias", "Shape"] {
        let (exact, intra, reasons) = verdict(&store, name)?;
        if exact || intra || !reasons.contains(&"value_reference") {
            return Err(format!("{name}: exact={exact} intra={intra} {reasons:?}").into());
        }
    }
    Ok(())
}

#[test]
fn optional_chaining_does_not_poison_unrelated_functions() -> TestResult {
    let (_dir, store) = indexed(
        PACKAGE,
        &[
            ("src/merge.ts", MERGE),
            (
                "src/ky.ts",
                "export class Ky {\n  #c?: AbortController;\n  stop() { this.#c?.abort(); globalThis.performance?.now(); }\n}\n",
            ),
        ],
    )?;
    check_eq(
        &verdict(&store, "mergeHeaders")?,
        &(true, true, vec![]),
        "optional chain",
    )
}

#[test]
fn a_computed_call_marks_methods_but_not_a_standalone_function() -> TestResult {
    let (_dir, store) = indexed(
        PACKAGE,
        &[
            ("src/merge.ts", MERGE),
            (
                "src/ky.ts",
                "export class Ky {\n  json() { return 1; }\n  read(r: Record<string, () => number>, k: string) { return r?.[k]() ?? r[k](); }\n}\n",
            ),
        ],
    )?;
    check_eq(
        &verdict(&store, "mergeHeaders")?,
        &(true, true, vec![]),
        "mergeHeaders",
    )?;
    let (exact, intra, reasons) = verdict(&store, "Ky.json")?;
    if exact || intra || !reasons.contains(&"typescript_dynamic_import") {
        return Err(format!("Ky.json: exact={exact} intra={intra} {reasons:?}").into());
    }
    Ok(())
}

#[test]
fn evaluation_and_runtime_modules_mark_every_function() -> TestResult {
    for dynamic in [
        "eval(\"x\");",
        "new Function(\"x\");",
        "const s = \"./m\"; import(s);",
        "const s = \"./m\"; require(s);",
    ] {
        let (_dir, store) = indexed(PACKAGE, &[("src/merge.ts", MERGE), ("src/dyn.ts", dynamic)])?;
        check_eq(
            &verdict(&store, "mergeHeaders")?,
            &(false, false, vec!["typescript_dynamic_import"]),
            dynamic,
        )?;
    }
    Ok(())
}

#[test]
fn a_computed_call_reaches_a_namespace_imported_function() -> TestResult {
    let (_dir, store) = indexed(
        PACKAGE,
        &[
            ("src/merge.ts", MERGE),
            ("src/u.ts", "export function run() { return 1; }\n"),
            (
                "src/a.ts",
                "import * as ns from \"./u\";\nexport function go(k: \"run\") { return ns[k](); }\n",
            ),
        ],
    )?;
    check_eq(
        &verdict(&store, "run")?,
        &(false, false, vec!["typescript_dynamic_import"]),
        "run",
    )?;
    check_eq(
        &verdict(&store, "mergeHeaders")?,
        &(true, true, vec![]),
        "mergeHeaders",
    )
}

#[test]
fn a_function_in_a_dispatch_table_is_never_exact() -> TestResult {
    for table in ["const t = { m };", "const t = { fn: m };", "const t = [m];"] {
        let source = format!(
            "export function m() {{ return 1; }}\n{table}\nexport function go(k: number) {{ return (t as any)[k](); }}\n"
        );
        let (_dir, store) = indexed(PACKAGE, &[("src/merge.ts", MERGE), ("src/t.ts", &source)])?;
        let (exact, intra, reasons) = verdict(&store, "m")?;
        if exact || intra || !reasons.contains(&"value_reference") {
            return Err(format!("{table}: exact={exact} intra={intra} {reasons:?}").into());
        }
        check_eq(
            &verdict(&store, "mergeHeaders")?,
            &(true, true, vec![]),
            table,
        )?;
    }
    Ok(())
}

#[test]
fn completeness_reason_names_are_stable() {
    assert_eq!(
        CompletenessReason::TypeScriptDynamicImport.as_str(),
        "typescript_dynamic_import"
    );
}
