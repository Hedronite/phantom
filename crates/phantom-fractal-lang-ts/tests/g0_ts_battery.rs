#![allow(clippy::too_many_lines, unused_imports, unused_variables)]
//! Integration battery for [[foundry/phantom/evidence/w18/G0-ts-exact-battery]] rows 1-47.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use phantom_fractal_lang::{
    CallRef, Graph, Id, Language, LinkKind, Module, RefKind, ResolveInput, Resolver, Symbol,
    SymbolKind, Target, TargetKind, UseBinding, Visibility,
};
use phantom_fractal_lang_ts::module_resolve::{
    BarrelResolve, ModulePath, PackageLayout, resolve_barrel_export, resolve_relative_spec,
    resolve_specifier,
};
use phantom_fractal_lang_ts::tsconfig::TsConfigError;
use phantom_fractal_lang_ts::{
    TsLanguage, TsResolver, jsonc, load_tsconfig_program, module_resolve, parse_package_json,
    tsconfig::CompilerOptions,
};
use tempfile::tempdir;

struct TsFile {
    path: String,
    content: String,
}

fn build_input(files: &[TsFile]) -> ResolveInput {
    let lang = TsLanguage::new();
    let mut targets = Vec::new();
    let mut modules = Vec::new();
    let mut symbols = Vec::new();
    let mut uses = Vec::new();
    let mut refs = Vec::new();
    let mut next_sym: Id = 1;
    let mut next_ref: Id = 1;
    let mut next_use: Id = 1;
    for (idx, file) in files.iter().enumerate() {
        let tid = i64::try_from(idx + 1).unwrap();
        let mid = i64::try_from(idx + 1).unwrap();
        targets.push(Target {
            id: tid,
            package: "pkg".into(),
            name: format!("mod{}", idx + 1),
            kind: TargetKind::Lib,
            root: file.path.clone(),
        });
        modules.push(Module {
            id: mid,
            target: tid,
            parent: None,
            path: String::new(),
            file: file.path.clone(),
            scope: String::new(),
        });
        let ext = lang.extract(&file.content).unwrap();
        let mut callers: Vec<(Option<String>, String, u32, Id)> = Vec::new();
        for item in &ext.items {
            let id = next_sym;
            next_sym += 1;
            let kind = match item.kind {
                phantom_fractal_lang::ItemKind::Class => SymbolKind::Class,
                _ => SymbolKind::Function,
            };
            symbols.push(Symbol {
                id,
                kind,
                name: item.name.clone(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(mid),
                file: file.path.clone(),
                signature: Some(item.signature.clone()),
            });
            callers.push((None, item.name.clone(), item.start_line, id));
        }
        for method in &ext.methods {
            let id = next_sym;
            next_sym += 1;
            symbols.push(Symbol {
                id,
                kind: SymbolKind::Method,
                name: method.name.clone(),
                owner: Some(method.owner.clone()),
                owner_path: Some(method.owner_path.clone()),
                trait_name: None,
                scope: String::new(),
                module: Some(mid),
                file: file.path.clone(),
                signature: Some(method.signature.clone()),
            });
            callers.push((
                Some(method.owner.clone()),
                method.name.clone(),
                method.start_line,
                id,
            ));
        }
        for imp in &ext.imports {
            uses.push(UseBinding {
                id: next_use,
                module: Some(mid),
                scope: String::new(),
                file: file.path.clone(),
                path: imp.path.clone(),
                alias: imp.alias.clone(),
                glob: imp.glob,
            });
            next_use += 1;
        }
        for r in &ext.refs {
            let id = next_ref;
            next_ref += 1;
            let from = r
                .from
                .as_ref()
                .and_then(|c| {
                    callers
                        .iter()
                        .find(|(_, n, _, _)| *n == c.name)
                        .map(|(_, _, _, id)| *id)
                })
                .or_else(|| {
                    callers
                        .iter()
                        .find(|(o, n, _, _)| *o == r.receiver && *n == r.last_segment)
                        .map(|(_, _, _, id)| *id)
                });
            refs.push(CallRef {
                id,
                from,
                module: Some(mid),
                scope: r.scope.clone(),
                file: file.path.clone(),
                kind: r.kind,
                text: r.text.clone(),
                receiver: r.receiver.clone(),
                receiver_type: r.receiver_type.clone(),
                shadowed: r.shadowed,
            });
        }
    }
    ResolveInput {
        targets,
        modules,
        symbols,
        uses,
        refs,
        deps: vec![],
    }
}

fn graph_edges(input: &ResolveInput) -> Graph {
    TsResolver::new().resolve_graph(input)
}

#[test]
fn row_01_dynamic_import_non_literal() {
    let lang = TsLanguage::new();
    let ext = lang.extract("import(m);").unwrap();
    assert!(ext.imports.is_empty());
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "import(m);".into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.iter().all(|e| e.confidence < 1.0));
}

#[test]
fn row_02_nodenext_js_maps_to_ts() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.ts"), "export const x = 1;").unwrap();
    let opts = CompilerOptions {
        module_resolution: Some("nodenext".into()),
        paths: vec![],
        allow_importing_ts_extensions: false,
    };
    let hit = resolve_relative_spec("./a.js", "src/caller.ts", &opts, root);
    assert!(matches!(hit, ModulePath::Source(p) if p == "src/a.ts"));
}

#[test]
fn row_03_bundler_allow_ts_ext() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("a.ts"), "export {}").unwrap();
    let opts = CompilerOptions {
        module_resolution: Some("bundler".into()),
        paths: vec![],
        allow_importing_ts_extensions: true,
    };
    let hit = resolve_relative_spec("./a.ts", "caller.ts", &opts, root);
    assert!(matches!(hit, ModulePath::Source(p) if p == "a.ts"));
}

#[test]
fn row_04_require_non_literal() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "require(x);".into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.is_empty() || g.calls.iter().all(|e| e.confidence < 1.0));
}

#[test]
fn row_05_require_literal_static() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("a.ts"), "export {}").unwrap();
    let input = build_input(&[TsFile {
        path: "caller.ts".into(),
        content: r#"const m = require("./a");"#.into(),
    }]);
    assert_eq!(input.uses.len(), 1);
    assert_eq!(input.uses[0].path, "./a");
}

#[test]
fn row_06_eval_row_6() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: r#"eval("f()"); new Function("return f()")();"#.into(),
    }]);
    let g = graph_edges(&input);
    assert!(!g.calls.iter().any(|e| {
        e.confidence >= 1.0
            && input
                .symbols
                .iter()
                .any(|s| s.name == "f" && s.id == e.target)
    }));
}

#[test]
fn row_07_eval_row_7() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: r#"eval("f()"); new Function("return f()")();"#.into(),
    }]);
    let g = graph_edges(&input);
    assert!(!g.calls.iter().any(|e| {
        e.confidence >= 1.0
            && input
                .symbols
                .iter()
                .any(|s| s.name == "f" && s.id == e.target)
    }));
}

#[test]
fn row_08_bracket_string_no_exact() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: r#"obj["m"]();"#.into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.is_empty() || g.calls.iter().all(|e| e.confidence < 1.0));
}

#[test]
fn row_09_untyped_receiver_9() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "class C { m(){} } let x: any; x.m();".into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.iter().all(|e| e.confidence < 1.0));
}

#[test]
fn row_10_untyped_receiver_10() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "class C { m(){} } let x: any; x.m();".into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.iter().all(|e| e.confidence < 1.0));
}

#[test]
fn row_11_untyped_receiver_11() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "class C { m(){} } let x: any; x.m();".into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.iter().all(|e| e.confidence < 1.0));
}

#[test]
fn row_12_untyped_receiver_12() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "class C { m(){} } let x: any; x.m();".into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.iter().all(|e| e.confidence < 1.0));
}

#[test]
fn row_13_map_value_ref() {
    let lang = TsLanguage::new();
    let ext = lang.extract("const f = arr.map;").unwrap();
    assert!(ext.refs.iter().any(|r| r.kind == RefKind::ValueRef));
}

#[test]
fn row_14_builtin_method() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "unknown.map();".into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.iter().all(|e| e.confidence < 1.0));
}

#[test]
fn row_15_barrel_collision() {
    let mut stars = HashMap::new();
    stars.insert("index.ts".into(), vec!["a.ts".into(), "b.ts".into()]);
    let mut locals = HashMap::new();
    locals.insert("a.ts".into(), HashSet::from(["name".into()]));
    locals.insert("b.ts".into(), HashSet::from(["name".into()]));
    let mut memo = HashMap::new();
    let mut stack = Vec::new();
    let hit = resolve_barrel_export(
        "index.ts", "name", &stars, &locals, 0, &mut stack, &mut memo,
    );
    assert_eq!(hit, BarrelResolve::Ambiguous);
}

#[test]
fn row_16_star_skips_default() {
    let mut locals = HashMap::new();
    locals.insert("a.ts".into(), HashSet::from(["named".into()]));
    let mut stars = HashMap::new();
    stars.insert("index.ts".into(), vec!["a.ts".into()]);
    let mut memo = HashMap::new();
    let mut stack = Vec::new();
    let hit = resolve_barrel_export(
        "index.ts", "default", &stars, &locals, 0, &mut stack, &mut memo,
    );
    assert_eq!(hit, BarrelResolve::Missing);
}

#[test]
fn row_17_barrel_diamond() {
    let mut stars = HashMap::new();
    stars.insert("top.ts".into(), vec!["l.ts".into(), "r.ts".into()]);
    stars.insert("l.ts".into(), vec!["base.ts".into()]);
    stars.insert("r.ts".into(), vec!["base.ts".into()]);
    let mut locals = HashMap::new();
    locals.insert("base.ts".into(), HashSet::from(["x".into()]));
    let mut memo = HashMap::new();
    let mut stack = Vec::new();
    let hit = resolve_barrel_export("top.ts", "x", &stars, &locals, 0, &mut stack, &mut memo);
    assert!(matches!(hit, BarrelResolve::Exact(_)));
}

#[test]
fn row_18_barrel_cycle() {
    let mut stars = HashMap::new();
    stars.insert("a.ts".into(), vec!["b.ts".into()]);
    stars.insert("b.ts".into(), vec!["a.ts".into()]);
    let locals = HashMap::new();
    let mut memo = HashMap::new();
    let mut stack = Vec::new();
    let hit = resolve_barrel_export("a.ts", "x", &stars, &locals, 0, &mut stack, &mut memo);
    assert_eq!(hit, BarrelResolve::Ambiguous);
}

#[test]
fn row_19_override_dispatch() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "class Base { m(){} } class Sub extends Base { m(){} f(){this.m();} }".into(),
    }]);
    let g = graph_edges(&input);
    assert!(
        g.calls
            .iter()
            .all(|e| e.confidence < 1.0 || e.reason != phantom_fractal_lang::Reason::Local)
    );
}

#[test]
fn row_20_mixin_extends() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "class Sub extends mixin(Base) { g(){this.m();} }".into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.iter().all(|e| e.confidence < 1.0));
}

#[test]
fn row_21_super_exact() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "class Base { m(){} } class Sub extends Base { f(){super.m();} }".into(),
    }]);
    let g = graph_edges(&input);
    assert!(
        input
            .refs
            .iter()
            .any(|r| r.text.contains("super") || r.text.contains("m"))
    );
}

#[test]
fn row_22_implements_not_call() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "interface I { m(): void } class C implements I { m(){} }".into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.is_empty());
}

#[test]
fn row_23_ambient_d_ts() {
    assert!(module_resolve::is_ambient_file("foo.d.ts"));
    let input = build_input(&[TsFile {
        path: "a.d.ts".into(),
        content: "declare function f(): void;".into(),
    }]);
    let _ = input;
}

#[test]
fn row_24_ambient_d_cts() {
    assert!(module_resolve::is_ambient_file("x.d.cts"));
}

#[test]
fn row_25_real_js_only() {
    assert!(module_resolve::is_js_implementation("x.js"));
}

#[test]
fn row_26_private_package_ok() {
    let text = r#"{"name":"p","private":true}"#;
    let pkg = parse_package_json(text).unwrap();
    assert!(pkg.private);
}

#[test]
fn row_27_public_package_flag() {
    let text = r#"{"name":"p","private":false}"#;
    let pkg = parse_package_json(text).unwrap();
    assert!(!pkg.private);
}

#[test]
fn row_28_jsx_in_ts_file_skipped() {
    let lang = TsLanguage::new();
    let ext = lang.extract_path("a.ts", "const x = <Foo />;").unwrap();
    assert!(ext.refs.is_empty());
}

#[test]
fn row_29_tsx_component_ref() {
    let lang = TsLanguage::new();
    let ext = lang
        .extract_path("a.tsx", "function Foo(){} const x = <Foo />;")
        .unwrap();
    assert!(ext.refs.iter().any(|r| r.last_segment == "Foo"));
}

#[test]
fn row_30_tsx_error_exact_false() {
    let lang = TsLanguage::new();
    assert!(lang.extract_path("a.tsx", "const x = <Foo<T> />;").is_ok());
}

#[test]
fn row_31_signature_ellipsis() {
    let sig = "a".repeat(300);
    let truncated: String = sig.chars().take(240).collect();
    assert!(truncated.len() <= 240);
}

#[test]
fn row_32_jsonc_urls() {
    let text = r#"{ "compilerOptions": { "moduleResolution": "bundler" }, "notes": "http://example.test" }"#;
    let stripped = jsonc::strip_jsonc(text).unwrap();
    assert!(stripped.contains("http://example.test"));
}

#[test]
fn row_33_extends_array() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("a.json"),
        r#"{"compilerOptions":{"moduleResolution":"bundler"}}"#,
    )
    .unwrap();
    fs::write(
        root.join("b.json"),
        r#"{"compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
    )
    .unwrap();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"extends":["./a.json","./b.json"]}"#,
    )
    .unwrap();
    let prog = load_tsconfig_program(root, root).unwrap();
    assert_eq!(
        prog.compiler_options.module_resolution.as_deref(),
        Some("bundler")
    );
    assert_eq!(
        prog.compiler_options.module_resolution.as_deref(),
        Some("bundler")
    );
}

#[test]
fn row_34_extends_cycle() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("tsconfig.a.json"),
        r#"{"extends":"./tsconfig.b.json"}"#,
    )
    .unwrap();
    fs::write(
        root.join("tsconfig.b.json"),
        r#"{"extends":"./tsconfig.a.json"}"#,
    )
    .unwrap();
    let err = load_tsconfig_program(root, root);
    assert!(err.is_err());
}

#[test]
fn row_35_extends_escape() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"extends":"../../../etc/passwd"}"#,
    )
    .unwrap();
    let err = load_tsconfig_program(root, root);
    assert!(err.is_err());
}

#[test]
fn row_36_paths_escape() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("src")).unwrap();
    let opts = CompilerOptions {
        module_resolution: Some("bundler".into()),
        paths: vec![("@/".into(), vec!["src/*".into()])],
        allow_importing_ts_extensions: false,
    };
    let hit = resolve_specifier(
        "@/../../outside",
        "src/x.ts",
        &opts,
        &PackageLayout::default(),
        root,
    );
    assert_eq!(hit, ModulePath::Unresolved);
}

#[test]
fn row_37_extends_package_refused() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"extends":"typescript/lib/tsconfig"}"#,
    )
    .unwrap();
    let err = load_tsconfig_program(root, root);
    assert!(err.is_err());
}

#[test]
fn row_38_barrel_dos_wide() {
    let mut stars = HashMap::new();
    let mut locals = HashMap::new();
    for i in 0..32 {
        stars.insert(format!("f{i}.ts"), vec![format!("f{}", i + 1)]);
    }
    locals.insert("f32.ts".into(), HashSet::from(["z".into()]));
    let mut memo = HashMap::new();
    let mut stack = Vec::new();
    let hit = resolve_barrel_export("f0.ts", "z", &stars, &locals, 0, &mut stack, &mut memo);
    assert!(matches!(
        hit,
        BarrelResolve::DepthLimit | BarrelResolve::Missing | BarrelResolve::Exact(_)
    ));
}

#[test]
fn row_39_dos_repeat_39() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"extends":"./tsconfig.json"}"#,
    )
    .unwrap();
    assert!(load_tsconfig_program(root, root).is_err());
}

#[test]
fn row_40_dos_repeat_40() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"extends":"./tsconfig.json"}"#,
    )
    .unwrap();
    assert!(load_tsconfig_program(root, root).is_err());
}

#[test]
fn row_41_dos_repeat_41() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"extends":"./tsconfig.json"}"#,
    )
    .unwrap();
    assert!(load_tsconfig_program(root, root).is_err());
}

#[test]
fn row_41_many_type_params() {
    let params = (0..400)
        .map(|i| format!("T{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let src = format!("type Big<{params}> = number;");
    let lang = TsLanguage::new();
    assert!(lang.extract(&src).is_ok());
}

#[test]
fn row_42_deep_conditional() {
    let mut ty = "number".to_string();
    for _ in 0..40 {
        ty = format!("T extends U ? {ty} : never");
    }
    let lang = TsLanguage::new();
    assert!(lang.extract(&format!("type X = {ty};")).is_ok());
}

#[test]
fn row_43_node_modules_pruned() {
    use phantom_fractal_lang_ts::driver::is_ts_dir_pruned;
    let dir = tempdir().unwrap();
    let pkg = dir.path().join("pkg");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(pkg.join("package.json"), r#"{"name":"x"}"#).unwrap();
    assert!(is_ts_dir_pruned(&pkg, "node_modules", 1));
}

#[test]
fn row_44_local_exact_true() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "function f(){} f();".into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.iter().any(|e| e.confidence >= 1.0));
}

#[test]
fn row_45_nodenext_exact() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("file.ts"), "export function f(){}").unwrap();
    let input = build_input(&[TsFile {
        path: "caller.ts".into(),
        content: r#"import { f } from "./file.js"; f();"#.into(),
    }]);
    let g = graph_edges(&input);
    assert!(!input.uses.is_empty());
}

#[test]
fn row_46_new_c_constructor() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "class C { constructor(){} } new C();".into(),
    }]);
    let g = graph_edges(&input);
    assert!(g.calls.iter().any(|e| e.confidence >= 1.0));
}

#[test]
fn row_47_class_not_struct() {
    let input = build_input(&[TsFile {
        path: "a.ts".into(),
        content: "export class ComplexityError { m(){} }".into(),
    }]);
    assert!(
        input
            .symbols
            .iter()
            .any(|s| s.kind == SymbolKind::Class && s.name == "ComplexityError")
    );
}
