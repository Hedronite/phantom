#![allow(clippy::collapsible_match, clippy::collapsible_if)]
//! TypeScript module path resolution (W18 G2b).

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use crate::package_json::{ExportsField, PackageJson};
use crate::tsconfig::CompilerOptions;

pub const MAX_BARREL_DEPTH: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModulePath {
    Source(String),
    Package(String),
    Unresolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleResolution {
    Bundler,
    NodeNext,
    Classic,
}

impl ModuleResolution {
    pub fn parse(text: Option<&str>) -> Self {
        match text {
            Some("bundler") => Self::Bundler,
            Some("node16") | Some("nodenext") | Some("node") => Self::NodeNext,
            _ => Self::Classic,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PackageLayout {
    pub by_name: HashMap<String, String>,
    pub by_path: HashMap<String, PackageJson>,
}

pub fn package_layout_from_manifests(manifests: &[(String, PackageJson)]) -> PackageLayout {
    let mut by_name = HashMap::new();
    let mut by_path = HashMap::new();
    for (path, parsed) in manifests {
        let Some(name) = &parsed.name else {
            continue;
        };
        let dir = path
            .strip_suffix("/package.json")
            .or_else(|| path.strip_suffix("package.json"))
            .unwrap_or("");
        by_name.insert(name.clone(), dir.to_owned());
        by_path.insert(dir.to_owned(), parsed.clone());
    }
    PackageLayout { by_name, by_path }
}

pub fn rewrite_js_specifier(spec: &str, mode: ModuleResolution) -> String {
    if mode != ModuleResolution::NodeNext {
        return spec.to_owned();
    }
    for (from, to) in [(".js", ".ts"), (".cjs", ".cts"), (".mjs", ".mts")] {
        if let Some(base) = spec.strip_suffix(from) {
            return format!("{base}{to}");
        }
    }
    spec.to_owned()
}

enum FoldStep {
    Continue,
    Escape,
}

fn push_fold_component(out: &mut PathBuf, component: Component<'_>) -> FoldStep {
    match component {
        Component::ParentDir if out.pop() => FoldStep::Continue,
        Component::ParentDir => FoldStep::Escape,
        Component::Normal(c) => {
            out.push(c);
            FoldStep::Continue
        }
        Component::CurDir => FoldStep::Continue,
        Component::RootDir | Component::Prefix(_) => {
            out.push(component.as_os_str());
            FoldStep::Continue
        }
    }
}

pub(crate) fn fold_path_under_repo(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        if matches!(push_fold_component(&mut out, component), FoldStep::Escape) {
            return None;
        }
    }
    Some(out)
}

fn path_within_repo(repo_root: &Path, absolute: &Path) -> Option<PathBuf> {
    absolute
        .starts_with(repo_root)
        .then(|| absolute.to_path_buf())
}

pub fn normalize_under_repo(repo_root: &Path, path: &Path) -> Option<PathBuf> {
    let folded = fold_path_under_repo(path)?;
    path_within_repo(repo_root, &repo_root.join(folded))
}

pub fn resolve_path_alias(
    spec: &str,
    from_file: &str,
    options: &CompilerOptions,
    repo_root: &Path,
) -> Option<String> {
    let from_dir = Path::new(from_file)
        .parent()
        .unwrap_or_else(|| Path::new(""));
    for (pattern, targets) in &options.paths {
        let Some(suffix) = pattern.strip_suffix("/*") else {
            continue;
        };
        let Some(rest) = spec.strip_prefix(suffix) else {
            continue;
        };
        let target = targets.first()?;
        let Some(target_prefix) = target.strip_suffix("/*") else {
            continue;
        };
        let joined = from_dir
            .join(target_prefix)
            .join(rest.trim_start_matches('/'));
        let rel = repo_root.join(joined);
        return normalize_under_repo(repo_root, &rel).map(|p| {
            p.strip_prefix(repo_root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/")
        });
    }
    None
}

fn is_relative_or_absolute_spec(spec: &str) -> bool {
    spec.starts_with('.') || spec.starts_with('/')
}

fn allow_ts_specifier(spec: &str, mode: ModuleResolution, options: &CompilerOptions) -> bool {
    mode == ModuleResolution::Bundler
        && options.allow_importing_ts_extensions
        && (spec.ends_with(".ts") || spec.ends_with(".tsx") || spec.ends_with(".mts"))
}

pub fn resolve_relative_spec(
    spec: &str,
    from_file: &str,
    options: &CompilerOptions,
    repo_root: &Path,
) -> ModulePath {
    let mode = ModuleResolution::parse(options.module_resolution.as_deref());
    if !is_relative_or_absolute_spec(spec) {
        return ModulePath::Unresolved;
    }
    let rewritten = if allow_ts_specifier(spec, mode, options) {
        spec.to_owned()
    } else {
        rewrite_js_specifier(spec, mode)
    };
    let from_dir = Path::new(from_file)
        .parent()
        .unwrap_or_else(|| Path::new(""));
    let joined = from_dir.join(&rewritten);
    let Some(abs) = normalize_under_repo(repo_root, &joined) else {
        return ModulePath::Unresolved;
    };
    let candidates = candidate_files(&abs, mode);
    for c in candidates {
        if c.exists() {
            let rel = c
                .strip_prefix(repo_root)
                .unwrap_or(&c)
                .to_string_lossy()
                .replace('\\', "/");
            return ModulePath::Source(rel);
        }
    }
    ModulePath::Unresolved
}

fn candidate_files(base: &Path, mode: ModuleResolution) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if base.extension().is_some() {
        out.push(base.to_path_buf());
    }
    for ext in [".ts", ".tsx", ".mts", ".cts", "/index.ts", "/index.tsx"] {
        out.push(PathBuf::from(format!("{}{}", base.display(), ext)));
    }
    if mode == ModuleResolution::Bundler {
        if let Some(stem) = base.to_str() {
            out.push(PathBuf::from(format!("{stem}.ts")));
        }
    }
    out
}

pub fn resolve_package_spec(
    spec: &str,
    layout: &PackageLayout,
    from_file: &str,
    repo_root: &Path,
) -> ModulePath {
    let (name, subpath) = split_package_spec(spec);
    if let Some(dir) = layout.by_name.get(&name) {
        let manifest = layout.by_path.get(dir);
        if let Some(pkg) = manifest {
            if let Some(hit) = resolve_package_subpath(pkg, dir, &subpath, repo_root) {
                return hit;
            }
        }
        return ModulePath::Package(dir.clone());
    }
    let _ = from_file;
    ModulePath::Unresolved
}

fn split_package_spec(spec: &str) -> (String, String) {
    if !spec.starts_with('@') {
        let (a, b) = spec.split_once('/').unwrap_or((spec, ""));
        return (a.to_owned(), b.to_owned());
    }
    let parts: Vec<&str> = spec.split('/').collect();
    if parts.len() >= 2 {
        let name = format!("{}/{}", parts[0], parts[1]);
        let sub = parts.iter().skip(2).copied().collect::<Vec<_>>().join("/");
        return (name, sub);
    }
    (spec.to_owned(), String::new())
}

fn package_entry_from_map(entries: &[(String, String)], subpath: &str) -> Option<String> {
    let key = if subpath.is_empty() {
        ".".to_owned()
    } else {
        format!("./{subpath}")
    };
    entries
        .iter()
        .find(|(k, _)| k == &key)
        .map(|(_, v)| v.clone())
}

fn package_entry_path(pkg: &PackageJson, subpath: &str) -> Option<String> {
    match &pkg.exports {
        ExportsField::String(s) if subpath.is_empty() => Some(s.clone()),
        ExportsField::Map(entries) => package_entry_from_map(entries, subpath),
        ExportsField::Absent if subpath.is_empty() => {
            pkg.module.clone().or_else(|| pkg.main.clone())
        }
        _ => None,
    }
}

fn module_path_from_rel(dir: &str, rel: &str, repo_root: &Path) -> Option<ModulePath> {
    let joined = Path::new(dir).join(rel.trim_start_matches("./"));
    let abs = repo_root.join(&joined);
    if !abs.is_file() {
        return None;
    }
    let path = abs
        .strip_prefix(repo_root)
        .unwrap_or(&abs)
        .to_string_lossy()
        .replace("\\", "/");
    Some(ModulePath::Source(path))
}

fn resolve_package_subpath(
    pkg: &PackageJson,
    dir: &str,
    subpath: &str,
    repo_root: &Path,
) -> Option<ModulePath> {
    let rel = package_entry_path(pkg, subpath)?;
    module_path_from_rel(dir, &rel, repo_root)
}

pub fn is_ambient_file(path: &str) -> bool {
    path.ends_with(".d.ts") || path.ends_with(".d.mts") || path.ends_with(".d.cts")
}

pub fn is_js_implementation(path: &str) -> bool {
    path.ends_with(".js") || path.ends_with(".cjs") || path.ends_with(".mjs")
}

pub fn resolve_specifier(
    spec: &str,
    from_file: &str,
    options: &CompilerOptions,
    layout: &PackageLayout,
    repo_root: &Path,
) -> ModulePath {
    if let Some(mapped) = resolve_path_alias(spec, from_file, options, repo_root) {
        return ModulePath::Source(mapped);
    }
    if spec.starts_with('.') {
        return resolve_relative_spec(spec, from_file, options, repo_root);
    }
    resolve_package_spec(spec, layout, from_file, repo_root)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BarrelResolve {
    Exact(String),
    Ambiguous,
    Missing,
    DepthLimit,
    Cycle,
}

pub fn resolve_barrel_export(
    file: &str,
    name: &str,
    star_edges: &HashMap<String, Vec<String>>,
    local_exports: &HashMap<String, HashSet<String>>,
    depth: usize,
    stack: &mut Vec<String>,
    memo: &mut HashMap<(String, String), BarrelResolve>,
) -> BarrelResolve {
    if depth >= MAX_BARREL_DEPTH {
        return BarrelResolve::DepthLimit;
    }
    let key = (file.to_owned(), name.to_owned());
    if let Some(hit) = memo.get(&key) {
        return hit.clone();
    }
    if stack.iter().any(|f| f == file) {
        return BarrelResolve::Cycle;
    }
    stack.push(file.to_owned());
    let result = barrel_walk(file, name, star_edges, local_exports, depth, stack, memo);
    stack.pop();
    memo.insert(key, result.clone());
    result
}

fn collapse_barrel_hits(mut hits: Vec<String>) -> BarrelResolve {
    hits.sort();
    hits.dedup();
    match hits.len() {
        0 => BarrelResolve::Missing,
        1 => BarrelResolve::Exact(hits[0].clone()),
        _ => BarrelResolve::Ambiguous,
    }
}

fn star_export_hits(
    targets: &[String],
    name: &str,
    star_edges: &HashMap<String, Vec<String>>,
    local_exports: &HashMap<String, HashSet<String>>,
    depth: usize,
    stack: &mut Vec<String>,
    memo: &mut HashMap<(String, String), BarrelResolve>,
) -> BarrelResolve {
    let mut hits = Vec::new();
    for target in targets {
        let sub = resolve_barrel_export(
            target,
            name,
            star_edges,
            local_exports,
            depth + 1,
            stack,
            memo,
        );
        match sub {
            BarrelResolve::Exact(f) => hits.push(f),
            BarrelResolve::Ambiguous | BarrelResolve::Cycle | BarrelResolve::DepthLimit => {
                return BarrelResolve::Ambiguous;
            }
            BarrelResolve::Missing => {}
        }
    }
    collapse_barrel_hits(hits)
}

fn barrel_walk(
    file: &str,
    name: &str,
    star_edges: &HashMap<String, Vec<String>>,
    local_exports: &HashMap<String, HashSet<String>>,
    depth: usize,
    stack: &mut Vec<String>,
    memo: &mut HashMap<(String, String), BarrelResolve>,
) -> BarrelResolve {
    if local_exports
        .get(file)
        .is_some_and(|names| names.contains(name))
    {
        return BarrelResolve::Exact(file.to_owned());
    }
    let Some(targets) = star_edges.get(file) else {
        return BarrelResolve::Missing;
    };
    star_export_hits(targets, name, star_edges, local_exports, depth, stack, memo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn nodenext_rewrites_js_to_ts() {
        assert_eq!(
            rewrite_js_specifier("./file.js", ModuleResolution::NodeNext),
            "./file.ts"
        );
    }

    #[test]
    fn bundler_allow_ts_extension() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/a.ts"), "export {}").unwrap();
        let opts = CompilerOptions {
            module_resolution: Some("bundler".to_owned()),
            paths: Vec::new(),
            allow_importing_ts_extensions: true,
        };
        let hit = resolve_relative_spec("./a.ts", "src/caller.ts", &opts, root);
        assert!(matches!(hit, ModulePath::Source(p) if p == "src/a.ts"));
    }

    #[test]
    fn barrel_collision_is_ambiguous() {
        let mut stars = HashMap::new();
        stars.insert(
            "index.ts".to_owned(),
            vec!["a.ts".to_owned(), "b.ts".to_owned()],
        );
        let mut locals = HashMap::new();
        locals.insert("a.ts".to_owned(), HashSet::from(["name".to_owned()]));
        locals.insert("b.ts".to_owned(), HashSet::from(["name".to_owned()]));
        let mut memo = HashMap::new();
        let mut stack = Vec::new();
        let hit = resolve_barrel_export(
            "index.ts", "name", &stars, &locals, 0, &mut stack, &mut memo,
        );
        assert_eq!(hit, BarrelResolve::Ambiguous);
    }

    #[test]
    fn barrel_cycle_is_ambiguous() {
        let mut stars = HashMap::new();
        stars.insert("a.ts".to_owned(), vec!["b.ts".to_owned()]);
        stars.insert("b.ts".to_owned(), vec!["a.ts".to_owned()]);
        let locals = HashMap::new();
        let mut memo = HashMap::new();
        let mut stack = Vec::new();
        let hit = resolve_barrel_export("a.ts", "x", &stars, &locals, 0, &mut stack, &mut memo);
        assert_eq!(hit, BarrelResolve::Ambiguous);
    }

    #[test]
    fn package_exports_map_resolves_entry() {
        use crate::package_json::{ExportsField, PackageJson};
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("pkg/src")).unwrap();
        fs::write(root.join("pkg/src/index.ts"), "export {}").unwrap();
        let pkg = PackageJson {
            name: Some("@scope/pkg".into()),
            private: true,
            workspaces: Vec::new(),
            main: None,
            module: None,
            exports: ExportsField::Map(vec![(".".into(), "./src/index.ts".into())]),
        };
        let hit = resolve_package_subpath(&pkg, "pkg", "", root);
        assert!(matches!(hit, Some(ModulePath::Source(p)) if p == "pkg/src/index.ts"));
    }

    #[test]
    fn normalize_refuses_escape() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        assert!(normalize_under_repo(root, &root.join("../../etc/passwd")).is_none());
        assert!(normalize_under_repo(root, Path::new("../outside")).is_none());
    }

    #[test]
    fn package_string_export_and_subpath_map() {
        use crate::package_json::{ExportsField, PackageJson};
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("pkg/sub")).unwrap();
        fs::write(root.join("pkg/sub/file.ts"), "").unwrap();
        fs::write(root.join("pkg/root.ts"), "").unwrap();
        let map_pkg = PackageJson {
            name: Some("m".into()),
            private: false,
            workspaces: Vec::new(),
            main: None,
            module: None,
            exports: ExportsField::Map(vec![("./sub".into(), "./sub/file.ts".into())]),
        };
        let hit = resolve_package_subpath(&map_pkg, "pkg", "sub", root).unwrap();
        assert!(matches!(hit, ModulePath::Source(s) if s.ends_with("sub/file.ts")));
        let str_pkg = PackageJson {
            exports: ExportsField::String("./root.ts".into()),
            ..PackageJson::default()
        };
        let hit2 = resolve_package_subpath(&str_pkg, "pkg", "", root).unwrap();
        assert!(matches!(hit2, ModulePath::Source(s) if s.ends_with("root.ts")));
    }

    #[test]
    fn package_entry_helpers() {
        use crate::package_json::{ExportsField, PackageJson};
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("pkg")).unwrap();
        fs::write(root.join("pkg/x.ts"), "").unwrap();
        let pkg = PackageJson {
            exports: ExportsField::Absent,
            main: Some("./x.ts".into()),
            ..PackageJson::default()
        };
        assert_eq!(package_entry_path(&pkg, "").as_deref(), Some("./x.ts"));
        assert!(module_path_from_rel("pkg", "./x.ts", root).is_some());
    }

    #[test]
    fn ambient_and_js_flags() {
        assert!(is_ambient_file("x.d.ts"));
        assert!(!is_ambient_file("x.ts"));
        assert!(is_js_implementation("x.js"));
        assert!(is_js_implementation("x.mjs"));
        assert!(!is_js_implementation("x.ts"));
    }

    #[test]
    fn package_layout_builds_roots() {
        let pj = PackageJson {
            name: Some("n".into()),
            private: false,
            workspaces: Vec::new(),
            main: Some("./index.js".into()),
            module: None,
            exports: ExportsField::Absent,
        };
        let layout = package_layout_from_manifests(&[("apps/x/package.json".into(), pj)]);
        assert_eq!(layout.by_name.get("n").map(String::as_str), Some("apps/x"));
    }

    #[test]
    fn module_resolution_parse_and_layout() {
        assert!(matches!(
            ModuleResolution::parse(Some("bundler")),
            ModuleResolution::Bundler
        ));
        assert!(matches!(
            ModuleResolution::parse(Some("nodenext")),
            ModuleResolution::NodeNext
        ));
        use crate::package_json::{ExportsField, PackageJson};
        let pj = PackageJson {
            name: Some("@scope/n".into()),
            private: false,
            workspaces: Vec::new(),
            main: None,
            module: None,
            exports: ExportsField::Absent,
        };
        let layout = package_layout_from_manifests(&[("libs/n/package.json".into(), pj)]);
        assert_eq!(layout.by_name["@scope/n"], "libs/n");
    }

    #[test]
    fn relative_spec_prefix_guard() {
        assert!(is_relative_or_absolute_spec("./a"));
        assert!(is_relative_or_absolute_spec("../a"));
        assert!(is_relative_or_absolute_spec("/a"));
        assert!(!is_relative_or_absolute_spec("lodash"));
        assert!(!is_relative_or_absolute_spec("src/a.ts"));
    }

    #[test]
    fn path_alias_and_relative_unresolved() {
        use crate::tsconfig::CompilerOptions;
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src/lib")).unwrap();
        fs::write(root.join("src/lib/util.ts"), "export {}").unwrap();
        fs::write(root.join("src/util.ts"), "export {}").unwrap();
        let opts = CompilerOptions {
            module_resolution: Some("node".into()),
            paths: vec![("@app/*".into(), vec!["src/lib/*".into()])],
            allow_importing_ts_extensions: false,
        };
        let mapped = resolve_path_alias("@app/util", "src/caller.ts", &opts, root);
        assert!(mapped.is_some());
        let outside = resolve_relative_spec("lodash", "src/a.ts", &opts, root);
        assert_eq!(outside, ModulePath::Unresolved);
        let rel = resolve_relative_spec("./util.ts", "src/a.ts", &opts, root);
        assert!(matches!(rel, ModulePath::Source(p) if p == "src/util.ts"));
        let abs = resolve_relative_spec("/etc/passwd", "src/a.ts", &opts, root);
        assert_eq!(abs, ModulePath::Unresolved);
        fs::write(root.join("src/x.ts"), "export {}").unwrap();
        let dotted = resolve_relative_spec("./x.ts", "src/a.ts", &opts, root);
        assert!(matches!(dotted, ModulePath::Source(p) if p == "src/x.ts"));
        let bare = resolve_relative_spec("src/x.ts", "src/a.ts", &opts, root);
        assert_eq!(bare, ModulePath::Unresolved);
        fs::create_dir_all(root.join("src/nested")).unwrap();
        fs::write(root.join("src/sibling.ts"), "export {}").unwrap();
        let up = resolve_relative_spec("../sibling.ts", "src/nested/caller.ts", &opts, root);
        assert!(matches!(up, ModulePath::Source(p) if p == "src/sibling.ts"));
    }

    #[test]
    fn split_scoped_package_specs() {
        assert_eq!(
            split_package_spec("lodash"),
            ("lodash".into(), String::new())
        );
        assert_eq!(
            split_package_spec("@scope/pkg/sub"),
            ("@scope/pkg".into(), "sub".into())
        );
    }

    #[test]
    fn package_entry_path_branches() {
        use crate::package_json::{ExportsField, PackageJson};
        let map_pkg = PackageJson {
            exports: ExportsField::Map(vec![("./sub".into(), "./sub.ts".into())]),
            ..PackageJson::default()
        };
        assert_eq!(
            package_entry_path(&map_pkg, "sub").as_deref(),
            Some("./sub.ts")
        );
        let dot_pkg = PackageJson {
            exports: ExportsField::Map(vec![(".".into(), "./root.ts".into())]),
            ..PackageJson::default()
        };
        assert_eq!(
            package_entry_path(&dot_pkg, "").as_deref(),
            Some("./root.ts")
        );
        let str_pkg = PackageJson {
            exports: ExportsField::String("./all.ts".into()),
            ..PackageJson::default()
        };
        assert_eq!(
            package_entry_path(&str_pkg, "").as_deref(),
            Some("./all.ts")
        );
        let main_pkg = PackageJson {
            exports: ExportsField::Absent,
            module: Some("./m.ts".into()),
            ..PackageJson::default()
        };
        assert_eq!(package_entry_path(&main_pkg, "").as_deref(), Some("./m.ts"));
        assert!(package_entry_path(&map_pkg, "missing").is_none());
        assert!(package_entry_path(&str_pkg, "tail").is_none());
        assert!(package_entry_path(&str_pkg, "sub").is_none());
        let main_only_pkg = PackageJson {
            exports: ExportsField::Absent,
            main: Some("./main.ts".into()),
            ..PackageJson::default()
        };
        assert_eq!(
            package_entry_path(&main_only_pkg, "").as_deref(),
            Some("./main.ts")
        );
        assert!(package_entry_path(&main_only_pkg, "subpath").is_none());
    }

    #[test]
    fn candidate_files_bundler_stem() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/foo.ts"), "export {}").unwrap();
        let opts = crate::tsconfig::CompilerOptions {
            module_resolution: Some("bundler".into()),
            paths: Vec::new(),
            allow_importing_ts_extensions: false,
        };
        let hit = resolve_relative_spec("./foo", "src/caller.ts", &opts, root);
        assert!(matches!(hit, ModulePath::Source(p) if p == "src/foo.ts"));
        let classic_stem: Vec<PathBuf> =
            candidate_files(&root.join("src/foo"), ModuleResolution::Classic);
        let bundler_stem: Vec<PathBuf> =
            candidate_files(&root.join("src/foo"), ModuleResolution::Bundler);
        assert!(bundler_stem.len() > classic_stem.len());
        assert!(
            bundler_stem
                .iter()
                .any(|p| p.to_string_lossy().ends_with("src/foo.ts"))
        );
    }

    #[test]
    fn resolve_specifier_package_name_fallback() {
        use crate::package_json::{ExportsField, PackageJson};
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("pkg")).unwrap();
        let pj = PackageJson {
            name: Some("dep".into()),
            private: false,
            workspaces: Vec::new(),
            main: None,
            module: None,
            exports: ExportsField::Absent,
        };
        let layout = package_layout_from_manifests(&[("pkg/package.json".into(), pj)]);
        let opts = crate::tsconfig::CompilerOptions::default();
        let hit = resolve_specifier("dep", "src/a.ts", &opts, &layout, root);
        assert!(matches!(hit, ModulePath::Package(p) if p == "pkg"));
    }

    #[test]
    fn allow_ts_specifier_branches() {
        let opts = crate::tsconfig::CompilerOptions {
            module_resolution: Some("bundler".into()),
            paths: Vec::new(),
            allow_importing_ts_extensions: true,
        };
        assert!(allow_ts_specifier(
            "./a.ts",
            ModuleResolution::Bundler,
            &opts
        ));
        assert!(allow_ts_specifier(
            "./a.tsx",
            ModuleResolution::Bundler,
            &opts
        ));
        assert!(!allow_ts_specifier(
            "./a.js",
            ModuleResolution::Bundler,
            &opts
        ));
        assert!(!allow_ts_specifier(
            "./a.ts",
            ModuleResolution::Classic,
            &opts
        ));
        let strict = crate::tsconfig::CompilerOptions {
            allow_importing_ts_extensions: false,
            ..opts.clone()
        };
        assert!(!allow_ts_specifier(
            "./a.ts",
            ModuleResolution::Bundler,
            &strict
        ));
    }

    #[test]
    fn fold_path_under_repo_pops_parent() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("a/b")).unwrap();
        let hit = normalize_under_repo(root, &root.join("a/b/../b/c.ts"));
        assert!(hit.is_some());
    }

    #[test]
    fn normalize_rejects_escape_outside_repo() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        assert!(normalize_under_repo(root, Path::new("../outside/x.ts")).is_none());
    }

    #[test]
    fn normalize_accepts_cur_dir_segments() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("a")).unwrap();
        let hit = normalize_under_repo(root, Path::new("a/./b.ts"));
        assert_eq!(hit, Some(root.join("a/b.ts")));
    }

    #[test]
    fn fold_pops_multiple_parents() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("a/b/c")).unwrap();
        let hit = normalize_under_repo(root, Path::new("a/b/c/../../b/d.ts"));
        assert_eq!(hit, Some(root.join("a/b/d.ts")));
    }

    #[test]
    fn star_export_hits_single_target() {
        let mut stars = HashMap::new();
        stars.insert("index.ts".to_owned(), vec!["leaf.ts".to_owned()]);
        let mut locals = HashMap::new();
        locals.insert("leaf.ts".to_owned(), HashSet::from(["x".to_owned()]));
        let mut memo = HashMap::new();
        let mut stack = Vec::new();
        let hit = resolve_barrel_export("index.ts", "x", &stars, &locals, 0, &mut stack, &mut memo);
        assert!(matches!(hit, BarrelResolve::Exact(f) if f == "leaf.ts"));
    }

    #[test]
    fn star_export_depth_walks_chain() {
        let mut stars = HashMap::new();
        for i in 0..(MAX_BARREL_DEPTH - 2) {
            let from = format!("m{i}.ts");
            let to = format!("m{}.ts", i + 1);
            stars.insert(from, vec![to]);
        }
        stars.insert(
            format!("m{}.ts", MAX_BARREL_DEPTH - 2),
            vec!["leaf.ts".to_owned()],
        );
        let mut locals = HashMap::new();
        locals.insert("leaf.ts".to_owned(), HashSet::from(["z".to_owned()]));
        let mut memo = HashMap::new();
        let mut stack = Vec::new();
        let hit = resolve_barrel_export("m0.ts", "z", &stars, &locals, 0, &mut stack, &mut memo);
        assert!(matches!(hit, BarrelResolve::Exact(f) if f == "leaf.ts"));
    }

    #[test]
    fn barrel_star_depth_hits_limit() {
        let mut stars = HashMap::new();
        for i in 0..MAX_BARREL_DEPTH {
            stars.insert(format!("m{i}.ts"), vec![format!("m{}.ts", i + 1)]);
        }
        let locals = HashMap::new();
        let mut memo = HashMap::new();
        let mut stack = Vec::new();
        let hit = resolve_barrel_export("m0.ts", "z", &stars, &locals, 0, &mut stack, &mut memo);
        assert_eq!(hit, BarrelResolve::Ambiguous);
    }
}
