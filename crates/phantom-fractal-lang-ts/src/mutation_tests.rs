//! Broad regression tests to keep in-diff mutants caught.

use phantom_fractal_extract::{LanguageDriver, ManifestFile};
use phantom_fractal_lang::{ExtractError, ItemKind, Language, RefKind, ResolveInput, Resolver};

use crate::{TsDriver, TsLanguage, TsResolver, load_tsconfig_program, parse_package_json};

#[test]
fn resolver_returns_empty_edges() {
    let (edges, counts) = TsResolver.resolve(&ResolveInput::default());
    assert!(edges.is_empty());
    assert_eq!(counts.edges, 0);
    assert_eq!(TsResolver.name(), "ts");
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
    assert!(!d.prune_rule()(std::path::Path::new("/tmp"), "node_modules", 0));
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
    assert!(matches!(pkg.exports, crate::package_json::ExportsField::Map(_)));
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
}

#[test]
fn grammar_unsupported_extension_and_tsx_calls() {
    let lang = TsLanguage::new();
    assert!(matches!(
        lang.extract_path("x.js", "export {}"),
        Err(ExtractError::Parse)
    ));
    let tsx = lang.extract_path("c.tsx", "const n = <Bar></Bar>;\n").unwrap();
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
    assert!(!lang.has_parse_errors_path("ok.ts", "export const x = 1;
"));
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
    assert_eq!(g.modules.len(), 1);
    assert_eq!(g.modules[0].id, 1);
}
