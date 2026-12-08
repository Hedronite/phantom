//! Filesystem-backed TypeScript module resolution for the resolver.
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use phantom_fractal_lang::{ResolveInput, SymbolKind, UseBinding};

use crate::module_resolve::{
    BarrelResolve, ModulePath, PackageLayout, fold_path_under_repo, package_layout_from_manifests,
    resolve_barrel_export, resolve_specifier,
};
use crate::package_json::PackageJson;
use crate::tsconfig::{self, CompilerOptions};
use crate::{load_tsconfig_program, parse_package_json};

use super::context::TsIndex;

pub(crate) const EXPORT_DEFAULT: &str = "__default__";
pub(crate) const EXPORT_NAMESPACE: &str = "__namespace__";
pub(crate) const EXPORT_TYPE_ONLY: &str = "__type__";

pub(crate) struct TsModuleCtx<'a> {
    idx: &'a TsIndex<'a>,
    repo_root: PathBuf,
    layout: PackageLayout,
    options_by_pkg: HashMap<String, CompilerOptions>,
    pub(crate) local_exports: HashMap<String, HashSet<String>>,
    pub(crate) star_edges: HashMap<String, Vec<String>>,
}

pub(crate) fn infer_repo_root(input: &ResolveInput) -> PathBuf {
    let mut files: Vec<&str> = input
        .modules
        .iter()
        .map(|m| m.file.as_str())
        .filter(|f| !f.is_empty())
        .collect();
    files.sort_unstable();
    if files.is_empty() {
        return PathBuf::from(".");
    }
    let first = files[0].as_bytes();
    let mut end = first.len();
    for f in files.iter().skip(1) {
        let b = f.as_bytes();
        let shared = first[..end]
            .iter()
            .zip(b.iter())
            .take_while(|(a, c)| a == c)
            .count();
        end = first[..shared]
            .iter()
            .rposition(|&c| c == b'/')
            .unwrap_or(0);
    }
    if end == 0 {
        PathBuf::from(".")
    } else {
        PathBuf::from(std::str::from_utf8(&first[..end]).unwrap_or("."))
    }
}

fn package_dir_for_file(input: &ResolveInput, file: &str) -> Option<String> {
    input
        .targets
        .iter()
        .map(|t| t.root.trim_end_matches('/'))
        .filter(|root| !root.is_empty())
        .filter(|root| {
            let prefix = format!("{root}/");
            file == *root || file.starts_with(&prefix)
        })
        .max_by_key(|root| root.len())
        .map(|s| s.to_owned())
}

fn canonical_repo_root(repo_root: &Path) -> Option<PathBuf> {
    repo_root.canonicalize().ok()
}

fn is_repo_rel_root(rel: &str) -> bool {
    rel.is_empty() || rel == "."
}

fn confined_join(canon_root: &Path, rel: &str) -> Option<PathBuf> {
    let joined = if is_repo_rel_root(rel) {
        canon_root.to_path_buf()
    } else {
        canon_root.join(rel)
    };
    let canon = joined.canonicalize().ok()?;
    if !canon.starts_with(canon_root) {
        return None;
    }
    Some(canon)
}

pub(crate) fn read_confined_file(canon_root: &Path, rel: &str) -> Option<String> {
    let path = confined_join(canon_root, rel)?;
    if !path.is_file() {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn default_compiler_options() -> CompilerOptions {
    tsconfig::CompilerOptions {
        module_resolution: Some("classic".to_owned()),
        paths: Vec::new(),
        allow_importing_ts_extensions: false,
    }
}

fn manifest_rel_paths(input: &ResolveInput) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for root in std::iter::once(String::new()).chain(input.targets.iter().map(|t| t.root.clone())) {
        let rel = if root.is_empty() {
            "package.json".to_owned()
        } else {
            format!("{root}/package.json")
        };
        if seen.insert(rel.clone()) {
            out.push(rel);
        }
    }
    out
}

fn parse_confined_manifest(canon_root: &Path, rel: &str) -> Option<(String, PackageJson)> {
    let text = read_confined_file(canon_root, rel)?;
    let parsed = parse_package_json(&text).ok()?;
    Some((rel.to_owned(), parsed))
}

fn load_layout(canon_root: &Path, input: &ResolveInput) -> PackageLayout {
    let manifests: Vec<(String, PackageJson)> = manifest_rel_paths(input)
        .iter()
        .filter_map(|rel| parse_confined_manifest(canon_root, rel))
        .collect();
    package_layout_from_manifests(&manifests)
}

fn compiler_options(canon_root: &Path, pkg_dir: &str) -> CompilerOptions {
    let rel = if pkg_dir.is_empty() { "." } else { pkg_dir };
    let Some(dir) = confined_join(canon_root, rel) else {
        return default_compiler_options();
    };
    load_tsconfig_program(canon_root, &dir)
        .map(|p| p.compiler_options)
        .unwrap_or_else(|_| default_compiler_options())
}

impl<'a> TsModuleCtx<'a> {
    pub fn build(input: &'a ResolveInput, idx: &'a TsIndex<'a>) -> Self {
        let repo_root = infer_repo_root(input);
        let canon_root = canonical_repo_root(&repo_root).unwrap_or_else(|| repo_root.clone());
        let layout = load_layout(&canon_root, input);
        let mut options_by_pkg = HashMap::new();
        for t in &input.targets {
            let key = t.root.clone();
            if options_by_pkg.contains_key(&key) {
                continue;
            }
            options_by_pkg.insert(key.clone(), compiler_options(&canon_root, &key));
        }
        if !options_by_pkg.contains_key("") {
            options_by_pkg.insert(String::new(), compiler_options(&canon_root, ""));
        }
        let mut ctx = Self {
            idx,
            repo_root,
            layout,
            options_by_pkg,
            local_exports: HashMap::new(),
            star_edges: HashMap::new(),
        };
        ctx.refresh_barrel_maps(input);
        ctx
    }

    fn refresh_barrel_maps(&mut self, input: &ResolveInput) {
        self.local_exports = collect_local_exports(input);
        self.star_edges = collect_star_edges(input, self);
    }

    fn options_for<'i>(&'i self, from_file: &str, input: &ResolveInput) -> &'i CompilerOptions {
        let pkg = package_dir_for_file(input, from_file).unwrap_or_default();
        self.options_by_pkg
            .get(&pkg)
            .or_else(|| self.options_by_pkg.get(""))
            .expect("default ts options")
    }

    pub fn resolve_specifier_file_input(
        &self,
        spec: &str,
        from_file: &str,
        input: &ResolveInput,
    ) -> Option<String> {
        let opts = self.options_for(from_file, input);
        match resolve_specifier(spec, from_file, opts, &self.layout, &self.repo_root) {
            ModulePath::Source(path) => Some(path),
            ModulePath::Package(_) => None,
            ModulePath::Unresolved => self.fallback_resolve(spec, from_file, opts),
        }
    }

    fn fallback_resolve(
        &self,
        spec: &str,
        from_file: &str,
        opts: &CompilerOptions,
    ) -> Option<String> {
        use crate::module_resolve::{ModuleResolution, rewrite_js_specifier};
        let mode = ModuleResolution::parse(opts.module_resolution.as_deref());
        let from_dir = Path::new(from_file)
            .parent()
            .unwrap_or_else(|| Path::new(""));
        for resolve_mode in [mode, ModuleResolution::NodeNext] {
            let rewritten = rewrite_js_specifier(spec, resolve_mode);
            let Some(rel) = fold_repo_rel(&from_dir.join(&rewritten)) else {
                continue;
            };
            if let Some(hit) = self.match_indexed_rel(&rel) {
                return Some(hit);
            }
        }
        self.match_indexed_rel(spec)
    }

    fn match_indexed_rel(&self, rel: &str) -> Option<String> {
        if let Some(hit) = self.match_indexed_file(rel) {
            return Some(hit);
        }
        candidate_rel_paths(rel)
            .into_iter()
            .find_map(|cand| self.match_indexed_file(&cand))
    }

    fn match_indexed_file(&self, path: &str) -> Option<String> {
        let norm = path.trim_start_matches("./");
        if self.idx.module_for_file(path).is_some() {
            return Some(path.to_owned());
        }
        if self.idx.module_for_file(norm).is_some() {
            return Some(norm.to_owned());
        }
        None
    }

    pub fn resolve_export_file(&self, file: &str, exported: &str) -> Option<String> {
        let mut memo = HashMap::new();
        let mut stack = Vec::new();
        match resolve_barrel_export(
            file,
            exported,
            &self.star_edges,
            &self.local_exports,
            0,
            &mut stack,
            &mut memo,
        ) {
            BarrelResolve::Exact(f) => Some(f),
            _ => None,
        }
    }

    pub fn find_binding<'b>(
        uses: &'b [UseBinding],
        file: &str,
        local_name: &str,
    ) -> Option<&'b UseBinding> {
        uses.iter().find(|u| {
            u.file == file && u.scope != EXPORT_TYPE_ONLY && u.alias.as_deref() == Some(local_name)
        })
    }

    pub fn exported_name(u: &UseBinding) -> &str {
        if u.scope == EXPORT_NAMESPACE {
            return EXPORT_NAMESPACE;
        }
        if u.scope == EXPORT_DEFAULT {
            return EXPORT_DEFAULT;
        }
        if !u.scope.is_empty() {
            return u.scope.as_str();
        }
        u.alias.as_deref().unwrap_or("")
    }
}

fn symbol_exports_to_file(sym: &phantom_fractal_lang::Symbol) -> bool {
    !sym.file.is_empty()
        && matches!(
            sym.kind,
            SymbolKind::Function | SymbolKind::Class | SymbolKind::Var | SymbolKind::Method
        )
}

fn collect_local_exports(input: &ResolveInput) -> HashMap<String, HashSet<String>> {
    let mut local_exports: HashMap<String, HashSet<String>> = HashMap::new();
    for sym in &input.symbols {
        if symbol_exports_to_file(sym) {
            local_exports
                .entry(sym.file.clone())
                .or_default()
                .insert(sym.name.clone());
        }
    }
    local_exports
}

fn use_is_star_export(u: &UseBinding) -> bool {
    u.glob && u.alias.is_none() && u.scope != EXPORT_TYPE_ONLY
}

fn collect_star_edges(input: &ResolveInput, ctx: &TsModuleCtx<'_>) -> HashMap<String, Vec<String>> {
    let mut star_edges: HashMap<String, Vec<String>> = HashMap::new();
    for u in &input.uses {
        if !use_is_star_export(u) {
            continue;
        }
        if let Some(resolved) = ctx.resolve_specifier_file_input(&u.path, &u.file, input) {
            star_edges.entry(u.file.clone()).or_default().push(resolved);
        }
    }
    star_edges
}

/// A repo-relative join folded lexically, so `src/core/../utils/x.ts` is
/// `src/utils/x.ts` and matches the indexed file. `None` when `..` climbs
/// above the repo.
fn fold_repo_rel(joined: &Path) -> Option<String> {
    let folded = fold_path_under_repo(joined)?;
    Some(folded.to_string_lossy().replace('\\', "/"))
}

fn candidate_rel_paths(rel: &str) -> Vec<String> {
    let mut out = Vec::new();
    let p = Path::new(rel);
    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
        let parent = p.parent().unwrap_or(Path::new(""));
        for ext in ["ts", "tsx", "mts", "cts"] {
            out.push(
                parent
                    .join(format!("{stem}.{ext}"))
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
        out.push(
            parent
                .join(stem)
                .join("index.ts")
                .to_string_lossy()
                .replace('\\', "/"),
        );
    }
    out
}

#[cfg(test)]
mod module_ctx_tests {
    #![expect(
        clippy::expect_used,
        reason = "intentional invariant panics whose expect messages document the reason"
    )]
    use phantom_fractal_lang::{
        Module, ResolveInput, Symbol, SymbolKind, Target, TargetKind, UseBinding,
    };

    use super::*;

    fn lib() -> Target {
        Target {
            id: 1,
            package: "p".into(),
            name: "p".into(),
            kind: TargetKind::Lib,
            root: String::new(),
        }
    }

    fn file_mod(id: i64, file: &str) -> Module {
        Module {
            id,
            target: 1,
            parent: None,
            path: file.into(),
            file: file.into(),
            scope: String::new(),
        }
    }

    #[test]
    fn infer_repo_root_trims_to_directory_boundary() {
        let input = ResolveInput {
            modules: vec![
                file_mod(1, "apps/foo/src/a.ts"),
                file_mod(2, "apps/bar/src/b.ts"),
            ],
            ..ResolveInput::default()
        };
        let root = infer_repo_root(&input);
        assert_eq!(root.to_string_lossy(), "apps");
    }

    #[test]
    fn infer_repo_root_no_shared_directory_returns_dot() {
        let input = ResolveInput {
            modules: vec![file_mod(1, "foo/a.ts"), file_mod(2, "bar/b.ts")],
            ..ResolveInput::default()
        };
        assert_eq!(infer_repo_root(&input), PathBuf::from("."));
    }

    #[test]
    fn infer_repo_root_shared_package_prefix() {
        let input = ResolveInput {
            modules: vec![file_mod(1, "pkg/a.ts"), file_mod(2, "pkg/b.ts")],
            ..ResolveInput::default()
        };
        assert_eq!(infer_repo_root(&input).to_string_lossy(), "pkg");
    }

    #[test]
    fn package_dir_max_root_wins_for_nested_paths() {
        let mut outer = lib();
        outer.root = "repo".into();
        let mut inner = lib();
        inner.id = 2;
        inner.root = "repo/pkg".into();
        let input = ResolveInput {
            targets: vec![outer, inner],
            modules: vec![file_mod(1, "repo/pkg/src/a.ts")],
            ..ResolveInput::default()
        };
        assert_eq!(
            super::package_dir_for_file(&input, "repo/pkg/src/a.ts").as_deref(),
            Some("repo/pkg")
        );
    }

    #[test]
    fn exported_name_branches() {
        assert_eq!(
            TsModuleCtx::exported_name(&UseBinding {
                id: 1,
                module: None,
                scope: EXPORT_NAMESPACE.into(),
                file: String::new(),
                path: String::new(),
                alias: Some("ns".into()),
                glob: false,
            }),
            EXPORT_NAMESPACE
        );
        assert_eq!(
            TsModuleCtx::exported_name(&UseBinding {
                id: 2,
                module: None,
                scope: "sym".into(),
                file: String::new(),
                path: String::new(),
                alias: Some("local".into()),
                glob: false,
            }),
            "sym"
        );
        assert_eq!(
            TsModuleCtx::exported_name(&UseBinding {
                id: 3,
                module: None,
                scope: String::new(),
                file: String::new(),
                path: String::new(),
                alias: Some("only".into()),
                glob: false,
            }),
            "only"
        );
    }

    #[test]
    fn fallback_resolve_strips_js_extension() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![file_mod(1, "src/cli.ts"), file_mod(2, "src/check.ts")],
            ..ResolveInput::default()
        };
        let idx = super::super::context::TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        let resolved = ctx
            .resolve_specifier_file_input("./check.js", "src/cli.ts", &input)
            .expect("nodenext fallback");
        assert_eq!(resolved, "src/check.ts");
    }

    #[test]
    fn fallback_resolve_folds_parent_dirs() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![
                file_mod(1, "source/core/Ky.ts"),
                file_mod(2, "source/utils/merge.ts"),
                file_mod(3, "src/middleware/compress/index.ts"),
                file_mod(4, "src/utils/accept.ts"),
            ],
            ..ResolveInput::default()
        };
        let idx = super::super::context::TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        let resolve = |spec: &str, from: &str| ctx.resolve_specifier_file_input(spec, from, &input);
        assert_eq!(
            resolve("../utils/merge.js", "source/core/Ky.ts").as_deref(),
            Some("source/utils/merge.ts")
        );
        assert_eq!(
            resolve("../../utils/accept", "src/middleware/compress/index.ts").as_deref(),
            Some("src/utils/accept.ts")
        );
        assert_eq!(
            resolve("./../utils/./merge", "source/core/Ky.ts").as_deref(),
            Some("source/utils/merge.ts")
        );
    }

    #[test]
    fn fallback_resolve_refuses_climb_above_repo() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![file_mod(1, "a.ts"), file_mod(2, "b.ts")],
            ..ResolveInput::default()
        };
        let idx = super::super::context::TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        assert_eq!(
            ctx.resolve_specifier_file_input("../b", "a.ts", &input),
            None
        );
        assert_eq!(super::fold_repo_rel(Path::new("x/../../b.ts")), None);
        assert_eq!(
            super::fold_repo_rel(Path::new("x/y/../b.ts")).as_deref(),
            Some("x/b.ts")
        );
    }

    #[test]
    fn match_indexed_file_trims_a_leading_cur_dir() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![file_mod(1, "src/check.ts")],
            ..ResolveInput::default()
        };
        let idx = super::super::context::TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        assert_eq!(
            ctx.match_indexed_file("./src/check.ts").as_deref(),
            Some("src/check.ts")
        );
        assert_eq!(
            ctx.match_indexed_file("src/check.ts").as_deref(),
            Some("src/check.ts")
        );
        assert_eq!(ctx.match_indexed_file("./src/other.ts"), None);
    }

    #[test]
    fn package_dir_for_nested_target_roots() {
        let mut t1 = lib();
        t1.root = "pkg".into();
        let mut t2 = lib();
        t2.id = 2;
        t2.root = "pkg/nested".into();
        let input = ResolveInput {
            targets: vec![t1, t2],
            modules: vec![file_mod(1, "pkg/nested/foo.ts")],
            ..ResolveInput::default()
        };
        let idx = super::super::context::TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        let opts = ctx.options_for("pkg/nested/foo.ts", &input);
        assert_eq!(
            opts.module_resolution.as_deref(),
            Some("classic"),
            "nested package tsconfig or default"
        );
    }

    #[test]
    fn candidate_rel_paths_adds_ts_suffixes() {
        let cands = candidate_rel_paths("dir/mod.js");
        assert!(cands.iter().any(|p| p == "dir/mod.ts"));
        assert!(cands.iter().any(|p| p == "dir/mod/index.ts"));
    }

    #[test]
    fn load_layout_reads_json_manifest() {
        let dir = std::env::temp_dir().join(format!("phantom-pf1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{"name":"phantom-pf1-tmp","version":"0.0.0"}"#,
        )
        .unwrap();
        let canon = dir.canonicalize().unwrap();
        let input = ResolveInput::default();
        let layout = load_layout(&canon, &input);
        assert!(layout.by_name.contains_key("phantom-pf1-tmp"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn canonical_repo_root_resolves_existing_directory() {
        let dir = std::env::temp_dir().join(format!("phantom-pf1-canon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let canon = super::canonical_repo_root(&dir).expect("canonical root");
        assert_eq!(canon, dir.canonicalize().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_repo_rel_root_helper() {
        assert!(super::is_repo_rel_root(""));
        assert!(super::is_repo_rel_root("."));
        assert!(!super::is_repo_rel_root("pkg"));
    }

    #[test]
    fn confined_join_accepts_dot_and_empty_rel() {
        let dir = std::env::temp_dir().join(format!("phantom-pf1-join-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let canon = dir.canonicalize().unwrap();
        assert_eq!(
            super::confined_join(&canon, ".").as_deref(),
            Some(canon.as_path())
        );
        assert_eq!(
            super::confined_join(&canon, "").as_deref(),
            Some(canon.as_path())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn symbol_exports_to_file_filters_kinds() {
        use phantom_fractal_lang::Symbol;
        let exported = Symbol {
            id: 1,
            kind: SymbolKind::Function,
            name: "f".into(),
            owner: None,
            owner_path: None,
            trait_name: None,
            scope: String::new(),
            module: None,
            file: "a.ts".into(),
            signature: None,
        };
        assert!(super::symbol_exports_to_file(&exported));
        let mut empty_file = exported.clone();
        empty_file.file.clear();
        assert!(!super::symbol_exports_to_file(&empty_file));
        let mut iface = exported;
        iface.kind = SymbolKind::Interface;
        assert!(!super::symbol_exports_to_file(&iface));
    }

    #[test]
    fn read_confined_file_rejects_symlink_outside_repo() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let repo =
                std::env::temp_dir().join(format!("phantom-pf1-confine-{}", std::process::id()));
            let outside =
                std::env::temp_dir().join(format!("phantom-pf1-outside-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&repo);
            let _ = std::fs::remove_dir_all(&outside);
            std::fs::create_dir_all(&repo).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("secret.json"), r#"{"name":"x"}"#).unwrap();
            symlink(outside.join("secret.json"), repo.join("escape.json")).unwrap();
            let canon = repo.canonicalize().unwrap();
            assert!(read_confined_file(&canon, "escape.json").is_none());
            let _ = std::fs::remove_dir_all(&repo);
            let _ = std::fs::remove_dir_all(&outside);
        }
    }

    #[test]
    fn package_dir_matches_exact_root() {
        let mut t = lib();
        t.root = "pkg".into();
        let input = ResolveInput {
            targets: vec![t],
            ..ResolveInput::default()
        };
        assert_eq!(
            super::package_dir_for_file(&input, "pkg").as_deref(),
            Some("pkg")
        );
    }

    #[test]
    fn package_dir_prefers_longest_target_root() {
        let mut outer = lib();
        outer.root = "pkg".into();
        let mut inner = lib();
        inner.id = 2;
        inner.root = "pkg/nested".into();
        let input = ResolveInput {
            targets: vec![outer, inner],
            modules: vec![file_mod(1, "pkg/nested/a.ts")],
            ..ResolveInput::default()
        };
        assert_eq!(
            super::package_dir_for_file(&input, "pkg/nested/a.ts").as_deref(),
            Some("pkg/nested")
        );
    }

    #[test]
    fn exported_default_scope_name() {
        assert_eq!(
            TsModuleCtx::exported_name(&UseBinding {
                id: 1,
                module: None,
                scope: EXPORT_DEFAULT.into(),
                file: String::new(),
                path: String::new(),
                alias: Some("Local".into()),
                glob: false,
            }),
            EXPORT_DEFAULT
        );
    }

    #[test]
    fn glob_import_without_alias_builds_star_edge() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![
                file_mod(1, "barrel.ts"),
                file_mod(2, "impl.ts"),
                file_mod(3, "skip.ts"),
            ],
            uses: vec![
                UseBinding {
                    id: 1,
                    module: Some(1),
                    scope: String::new(),
                    file: "barrel.ts".into(),
                    path: "./impl.ts".into(),
                    alias: None,
                    glob: true,
                },
                UseBinding {
                    id: 2,
                    module: Some(1),
                    scope: String::new(),
                    file: "barrel.ts".into(),
                    path: "./skip.ts".into(),
                    alias: Some("named".into()),
                    glob: true,
                },
            ],
            ..ResolveInput::default()
        };
        let idx = super::super::context::TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        assert_eq!(ctx.star_edges.get("barrel.ts").map(|v| v.len()), Some(1));
    }

    #[test]
    fn barrel_star_edges_resolve_export() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![
                file_mod(1, "barrel.ts"),
                file_mod(2, "impl.ts"),
                file_mod(3, "other.ts"),
            ],
            symbols: vec![Symbol {
                id: 10,
                kind: SymbolKind::Function,
                name: "fn".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(2),
                file: "impl.ts".into(),
                signature: None,
            }],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: String::new(),
                file: "barrel.ts".into(),
                path: "./impl.ts".into(),
                alias: None,
                glob: true,
            }],
            ..ResolveInput::default()
        };
        let idx = super::super::context::TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        assert_eq!(
            ctx.resolve_export_file("barrel.ts", "fn"),
            Some("impl.ts".into())
        );
    }
}
