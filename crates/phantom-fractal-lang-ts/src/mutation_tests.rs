//! Broad regression tests to keep in-diff mutants caught.

use phantom_fractal_extract::{LanguageDriver, ManifestFile};
use phantom_fractal_lang::{
    CallRef, ExtractError, ItemKind, Language, LinkKind, Module, RefKind, ResolveInput, Resolver,
    Symbol, SymbolKind, Target, TargetKind, UseBinding,
};

use crate::{TsLanguage, TsResolver, load_tsconfig_program, parse_package_json};
use phantom_fractal_extract::TsDriver;

#[test]
fn resolver_returns_empty_edges() {
    let (edges, counts) = TsResolver::new().resolve(&ResolveInput::default());
    assert!(edges.is_empty());
    assert_eq!(counts.edges, 0);
    assert_eq!(counts.unresolved, 0);
    assert_eq!(TsResolver::new().name(), "ts");
}

#[test]
fn driver_manifest_and_method_owners() {
    let d = TsDriver::new();
    assert_eq!(
        d.manifest_names(),
        &["package.json", "tsconfig.json", "tsconfig.build.json"]
    );
    assert!(d.method_owners(&ResolveInput::default()).is_none());
    let _ = d.language().name();
    let _ = d.resolver().name();
    assert!(!d.prune_rule()(
        std::path::Path::new("/tmp"),
        "node_modules",
        0
    ));
}

#[test]
fn build_graph_skips_bad_and_builds_packages() {
    let d = TsDriver::new();
    let manifests = vec![
        ManifestFile {
            path: "apps/a/package.json".to_owned(),
            text: r#"{"name":"@acme/a","private":true,"workspaces":["packages/*"]}"#.to_owned(),
        },
        ManifestFile {
            path: "broken.json".to_owned(),
            text: "not-json".to_owned(),
        },
    ];
    let g = d.build_graph(&manifests, &[]);
    assert_eq!(g.packages.len(), 1);
    assert_eq!(g.packages[0].name, "@acme/a");
    assert_eq!(g.targets.len(), 1);
    assert!(g.packages[0].workspace_private == Some(true));
}

#[test]
fn package_json_exports_and_workspace_string() {
    let pkg = parse_package_json(
        r#"{"name":"solo","workspaces":"packages/*","exports":{"./x":"./x.ts"}}"#,
    )
    .unwrap();
    assert_eq!(pkg.workspaces, vec!["packages/*".to_owned()]);
    assert!(matches!(
        pkg.exports,
        crate::package_json::ExportsField::Map(_)
    ));
}

#[test]
fn jsonc_comment_and_url() {
    assert!(matches!(
        crate::jsonc::strip_jsonc(r#"{"a":"broken\"}"#),
        Err(crate::jsonc::JsoncError::UnterminatedString)
    ));
    assert!(matches!(
        crate::jsonc::strip_jsonc("/* no end"),
        Err(crate::jsonc::JsoncError::UnterminatedComment)
    ));
    let s = crate::jsonc::strip_jsonc(r#"{"url":"http://x.test","a":1,}"#).unwrap();
    let v: serde_json::Value = serde_json::from_str(&s).unwrap();
    assert_eq!(v["url"], "http://x.test");
}

#[test]
fn tsconfig_loads_primary_over_build() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("tsconfig.json"), r#"{"include":["src"]}"#).unwrap();
    std::fs::write(root.join("tsconfig.build.json"), r#"{"include":["dist"]}"#).unwrap();
    let prog = load_tsconfig_program(root, root).unwrap();
    assert_eq!(prog.include, vec!["src".to_owned()]);
}

#[test]
fn extract_declarations_imports_and_refs() {
    let lang = TsLanguage::new();
    let src = r#"
export interface Port { id: string }
export class Svc { run() {} }
import { z } from "zod";
const r = require("node:path");
export function top() { return run(); }
const ref = obj.fn;
"#;
    let out = lang.extract_path("lib.ts", src).unwrap();
    assert!(out.items.iter().any(|i| i.kind == ItemKind::Interface));
    assert!(out.items.iter().any(|i| i.kind == ItemKind::Class));
    assert!(out.imports.iter().any(|i| i.path == "zod"));
    assert!(out.refs.iter().any(|r| r.kind == RefKind::Call));
    assert!(out.refs.iter().any(|r| r.kind == RefKind::ValueRef));
}

#[test]
fn dynamic_import_literal_and_export_from() {
    let lang = TsLanguage::new();
    let out = lang
        .extract_path(
            "m.ts",
            "export {x} from \"./peer\";\nvoid import(\"./dyn\");\n",
        )
        .unwrap();
    assert_eq!(out.imports.len(), 2);
    let star = lang
        .extract_path("b.ts", "export * from \"./peer\";\n")
        .unwrap();
    assert!(star.imports.iter().any(|i| i.glob && i.path == "./peer"));
    let named = lang
        .extract_path("c.ts", "export { x } from \"./peer\";\n")
        .unwrap();
    assert!(named.imports.iter().any(|i| !i.glob && i.path == "./peer"));
}

#[test]
fn grammar_unsupported_extension_and_tsx_calls() {
    let lang = TsLanguage::new();
    assert!(matches!(
        lang.extract_path("x.js", "export {}"),
        Err(ExtractError::Parse)
    ));
    let tsx = lang
        .extract_path("c.tsx", "const n = <Bar></Bar>;\n")
        .unwrap();
    assert!(!tsx.refs.is_empty());
}

#[test]
fn detail_helpers_cover_end_line() {
    let lang = TsLanguage::new();
    let out = lang
        .extract_path("a.ts", "function a() {\n  return 1;\n}\n")
        .unwrap();
    let item = out.items.iter().find(|i| i.name == "a").unwrap();
    assert!(item.end_line >= item.start_line);
}

#[test]
fn language_metadata_and_parse_health() {
    let lang = TsLanguage::new();
    assert_eq!(lang.name(), "ts");
    assert_eq!(lang.extensions(), &["ts", "tsx", "mts", "cts"]);
    assert_eq!(lang.qualifier_separator(), "::");
    assert!(!lang.has_parse_errors_path(
        "ok.ts",
        "export const x = 1;
"
    ));
}

#[test]
fn jsonc_preserves_single_quoted_literal() {
    let out = crate::jsonc::strip_jsonc(r#"{ tag: ok, }"#).unwrap();
    assert!(out.contains("ok"));
    assert!(out.contains("tag"));
}

#[test]
fn build_graph_two_packages_increments_targets() {
    let d = TsDriver::new();
    let manifests = vec![
        ManifestFile {
            path: "a/package.json".into(),
            text: r#"{"name":"a"}"#.into(),
        },
        ManifestFile {
            path: "b/package.json".into(),
            text: r#"{"name":"b"}"#.into(),
        },
    ];
    let g = d.build_graph(&manifests, &[]);
    assert_eq!(g.packages.len(), 2);
    assert_eq!(g.targets.len(), 2);
    assert_eq!(g.targets[1].id, 2);
    assert!(g.modules.is_empty());
}

#[test]
fn package_json_string_exports() {
    let pkg = parse_package_json(r#"{"name":"m","exports":"./dist/index.js"}"#).unwrap();
    assert!(matches!(
        pkg.exports,
        crate::package_json::ExportsField::String(s) if s == "./dist/index.js"
    ));
}

#[test]
fn tsconfig_reads_compiler_options() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("tsconfig.json"),
        r#"{"compiler_options":{"module_resolution":"node","paths":{"@z/*":["z/*"]}},"include":["app"]}"#,
    )
    .unwrap();
    let prog = load_tsconfig_program(root, root).unwrap();
    assert_eq!(
        prog.compiler_options.module_resolution.as_deref(),
        Some("node")
    );
    assert!(!prog.compiler_options.paths.is_empty());
    assert_eq!(prog.include, vec!["app".to_owned()]);
}

#[test]
fn declare_module_namespace_and_decl_kinds() {
    let lang = TsLanguage::new();
    let out = lang
        .extract_path(
            "a.ts",
            "declare module Outer { export type Alias = number; export enum E { A } export const c = 1; }",
        )
        .unwrap();
    assert!(out.mod_decls.iter().any(|m| m.name == "Outer"));
    assert!(out.items.iter().any(|i| i.kind == ItemKind::TypeAlias));
    assert!(out.items.iter().any(|i| i.kind == ItemKind::Enum));
    assert!(out.items.iter().any(|i| i.kind == ItemKind::Var));
}

#[test]
fn method_call_receiver_and_segments() {
    let lang = TsLanguage::new();
    let out = lang.extract_path("a.ts", "svc.run();\n").unwrap();
    let call = out
        .refs
        .iter()
        .find(|r| r.kind == RefKind::MethodCall)
        .unwrap();
    assert_eq!(call.receiver.as_deref(), Some("svc"));
    assert_eq!(call.last_segment, "run");
    let plain = lang.extract_path("a.ts", "pkg();\n").unwrap();
    let c = plain.refs.iter().find(|r| r.kind == RefKind::Call).unwrap();
    assert_eq!(c.last_segment, "pkg");
}

#[test]
fn jsx_opening_only_for_tsx_extension() {
    let lang = TsLanguage::new();
    let ts = lang
        .extract_path("f.ts", "const x = <Zed></Zed>;\n")
        .unwrap();
    assert!(ts.refs.is_empty());
    let tsx = lang
        .extract_path("f.tsx", "const x = <Zed></Zed>;\n")
        .unwrap();
    assert_eq!(tsx.refs[0].last_segment, "Zed");
}

#[test]
fn detail_line_numbers_start_at_one() {
    let lang = TsLanguage::new();
    let out = lang
        .extract_path("a.ts", "const pad = 0;\nexport function lineTwo() {}\n")
        .unwrap();
    let f = out.items.iter().find(|i| i.name == "lineTwo").unwrap();
    assert_eq!(f.start_line, 2);
    assert_eq!(f.end_line, 2);
}

#[test]
fn jsonc_strips_line_comment_prefix_exact() {
    let stripped = crate::jsonc::strip_jsonc("//c\n{\"a\":1}").unwrap();
    assert_eq!(stripped.trim(), "{\"a\":1}");
    let with_sq = crate::jsonc::strip_jsonc(r#"{'k':'v'}"#).unwrap();
    assert!(with_sq.contains("'k'"));
    assert!(with_sq.contains("'v'"));
}

#[test]
fn package_json_exports_map_skips_non_strings() {
    let pkg =
        parse_package_json(r#"{"name":"p","exports":{"./a":"./a.ts","./bad":42,"./b":"./b.ts"}}"#)
            .unwrap();
    let crate::package_json::ExportsField::Map(pairs) = pkg.exports else {
        panic!("map exports");
    };
    assert_eq!(pairs.len(), 2);
    assert!(pairs.iter().any(|(k, _)| k == "./a"));
}

#[test]
fn jsonc_escape_and_block_edges() {
    let ok = crate::jsonc::strip_jsonc(r#"{"m":"ok\\x"}"#).unwrap();
    assert!(ok.contains("ok"));
    assert!(matches!(
        crate::jsonc::strip_jsonc("/*"),
        Err(crate::jsonc::JsoncError::UnterminatedComment)
    ));
    let arr = crate::jsonc::strip_jsonc("[1,\n\t]").unwrap();
    assert!(arr.starts_with("[1"));
    assert!(!arr.contains(','));
}

#[test]
fn scan_banned_subscript_and_eval_patterns() {
    let lang = TsLanguage::new();
    let out = lang.extract_path("a.ts", "x[1](); y.eval(); z();").unwrap();
    assert_eq!(out.refs.len(), 3);
    assert!(out.refs.iter().any(|r| r.last_segment == "z"));
}

#[test]
fn items_nested_module_scope_joins() {
    let lang = TsLanguage::new();
    let out = lang
        .extract_path(
            "a.ts",
            "declare module A { declare module B { export function inner() {} } }",
        )
        .unwrap();
    assert!(out.mod_decls.iter().any(|m| m.name == "B"));
    assert!(out.items.iter().any(|i| i.name == "inner"));
}

#[test]
fn class_field_and_method_members() {
    let lang = TsLanguage::new();
    let out = lang
        .extract_path("a.ts", "export class Unit { value = 1; step() {} }")
        .unwrap();
    assert!(
        out.methods
            .iter()
            .any(|m| m.owner == "Unit" && m.name == "step")
    );
}

#[test]
fn visit_cap_triggers_scan_budget() {
    let lang = TsLanguage::new();
    let body = "f();\n".repeat(500);
    let hit = crate::extract::with_test_scan_limits(20, 50_000, || {
        matches!(
            lang.extract_path("a.ts", &format!("function g() {{ {body} }}")),
            Err(ExtractError::ScanBudgetExceeded)
        )
    });
    assert!(hit);
}

#[test]
fn jsonc_newline_escape_in_string() {
    let stripped = crate::jsonc::strip_jsonc(r#"{"k":"a\nb"}"#).unwrap();
    let v: serde_json::Value = serde_json::from_str(&stripped).unwrap();
    assert_eq!(v["k"], "a\nb");
}

#[test]
fn class_static_block_not_extracted_as_member() {
    let lang = TsLanguage::new();
    let out = lang
        .extract_path("a.ts", "export class C { m() {} static { helper(); } }")
        .unwrap();
    assert_eq!(out.methods.len(), 1);
    assert_eq!(out.methods[0].name, "m");
    assert!(!out.methods.iter().any(|m| m.name == "helper"));
}

#[test]
fn bracket_indexed_call_callee_is_banned() {
    let lang = TsLanguage::new();
    let out = lang
        .extract_path("a.ts", "data[idx](); tags[0](); obj[prop]();\n")
        .unwrap();
    assert_eq!(out.refs.len(), 3);
}

#[test]
fn literal_dynamic_import_does_not_emit_call_ref() {
    let lang = TsLanguage::new();
    let out = lang.extract_path("a.ts", r#"import("pkg");"#).unwrap();
    assert_eq!(out.imports.len(), 1);
    assert!(out.refs.is_empty());
}

#[test]
fn eval_call_short_circuits_before_fallback_push() {
    let lang = TsLanguage::new();
    let out = lang
        .extract_path("a.ts", r#"eval("x"); require("./a"); import("pkg");"#)
        .unwrap();
    assert_eq!(out.refs.len(), 1);
    assert_eq!(out.refs[0].text, "eval");
    assert_eq!(out.imports.len(), 2);
}

#[test]
fn optional_chain_short_circuits_separate_from_banned_predicate() {
    let lang = TsLanguage::new();
    let plain = lang.extract_path("a.ts", "plain();\n").unwrap();
    let chained = lang.extract_path("a.ts", "obj?.m();\n").unwrap();
    assert_eq!(plain.refs.len(), 1);
    assert_eq!(chained.refs.len(), 1);
    assert!(!plain.refs[0].text.contains("?."));
    let named: Vec<_> = chained
        .refs
        .iter()
        .map(|r| (r.text.as_str(), r.last_segment.as_str()))
        .collect();
    assert_eq!(named, [("obj.m", "m")]);
}

#[test]
fn member_value_ref_when_parent_is_not_call() {
    let lang = TsLanguage::new();
    let out = lang.extract_path("a.ts", "const x = obj.prop;\n").unwrap();
    assert_eq!(out.refs.len(), 1);
    assert_eq!(out.refs[0].kind, RefKind::ValueRef);
    assert_eq!(out.refs[0].last_segment, "prop");
}

#[test]
fn member_value_ref_and_call_callee_distinct() {
    let lang = TsLanguage::new();
    let out = lang
        .extract_path("a.ts", "const v = obj.prop; obj.m();\n")
        .unwrap();
    assert_eq!(out.refs.len(), 2);
    assert!(
        out.refs
            .iter()
            .any(|r| r.kind == phantom_fractal_lang::RefKind::ValueRef && r.last_segment == "prop")
    );
    assert!(
        out.refs.iter().any(|r| {
            r.kind == phantom_fractal_lang::RefKind::MethodCall && r.last_segment == "m"
        })
    );
}
fn twin_method_input() -> ResolveInput {
    ResolveInput {
        targets: vec![Target {
            id: 1,
            package: "p".into(),
            name: "p".into(),
            kind: TargetKind::Lib,
            root: "a.ts".into(),
        }],
        modules: vec![Module {
            id: 1,
            target: 1,
            parent: None,
            path: "a.ts".into(),
            file: "a.ts".into(),
            scope: String::new(),
        }],
        symbols: vec![
            Symbol {
                id: 10,
                kind: SymbolKind::Method,
                name: "m".into(),
                owner: Some("Base".into()),
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 11,
                kind: SymbolKind::Method,
                name: "m".into(),
                owner: Some("Sub".into()),
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 12,
                kind: SymbolKind::Function,
                name: "caller".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
        ],
        uses: vec![],
        refs: vec![CallRef {
            id: 1,
            from: Some(12),
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            kind: RefKind::MethodCall,
            text: "this.m".into(),
            receiver: Some("this".into()),
            receiver_type: None,
            shadowed: false,
        }],
        deps: vec![],
    }
}

#[test]
fn ambiguous_twin_methods_stays_unresolved() {
    let input = twin_method_input();
    let (edges, counts) = TsResolver::new().resolve(&input);
    assert!(edges.is_empty());
    assert!(counts.unresolved >= 1);
}

#[test]
fn glob_import_link_is_inexact() {
    let input = ResolveInput {
        targets: vec![Target {
            id: 1,
            package: "p".into(),
            name: "p".into(),
            kind: TargetKind::Lib,
            root: "a.ts".into(),
        }],
        modules: vec![
            Module {
                id: 1,
                target: 1,
                parent: None,
                path: "a.ts".into(),
                file: "a.ts".into(),
                scope: String::new(),
            },
            Module {
                id: 2,
                target: 1,
                parent: None,
                path: "barrel.ts".into(),
                file: "barrel.ts".into(),
                scope: String::new(),
            },
        ],
        symbols: vec![],
        uses: vec![UseBinding {
            id: 1,
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            path: "./barrel.ts".into(),
            alias: None,
            glob: true,
        }],
        refs: vec![],
        deps: vec![],
    };
    let graph = TsResolver::new().resolve_graph(&input);
    assert_eq!(graph.links.len(), 1);
    assert_eq!(graph.links[0].kind, LinkKind::Import);
    assert!(graph.links[0].confidence < 1.0);
}

#[test]
fn import_resolves_module_by_file_path() {
    let input = ResolveInput {
        targets: vec![Target {
            id: 1,
            package: "p".into(),
            name: "p".into(),
            kind: TargetKind::Lib,
            root: "dep.ts".into(),
        }],
        modules: vec![
            Module {
                id: 1,
                target: 1,
                parent: None,
                path: "a.ts".into(),
                file: "a.ts".into(),
                scope: String::new(),
            },
            Module {
                id: 2,
                target: 1,
                parent: None,
                path: "dep.ts".into(),
                file: "dep.ts".into(),
                scope: String::new(),
            },
        ],
        symbols: vec![],
        uses: vec![UseBinding {
            id: 1,
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            path: "dep.ts".into(),
            alias: None,
            glob: false,
        }],
        refs: vec![],
        deps: vec![],
    };
    let graph = TsResolver::new().resolve_graph(&input);
    assert_eq!(graph.links.len(), 1);
    assert!((graph.links[0].confidence - 1.0).abs() < f64::EPSILON);
}

#[test]
fn twin_method_resolve_counts_exact() {
    let input = twin_method_input();
    let (_, counts) = TsResolver::new().resolve(&input);
    assert_eq!(counts.unresolved, 1);
    assert_eq!(counts.edges, 0);
    assert_eq!(counts.no_source, 0);
    assert_eq!(counts.method_calls, 1);
}
