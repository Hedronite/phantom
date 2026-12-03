//! TypeScript module path resolution (W18 G2b).

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use crate::tsconfig::CompilerOptions;

pub const MAX_BARREL_DEPTH: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModulePath {
    /// Repo-relative `.ts` / `.tsx` / `.mts` / `.cts` file.
    Source(String),
    /// Workspace package import (`@scope/pkg` / package name).
    Package(String),
    /// Path refused or missing.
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

/// Maps package name → manifest directory (repo-relative, no trailing slash).
#[derive(Debug, Clone, Default)]
pub struct PackageLayout {
    pub by_name: HashMap<String, String>,
}

pub fn package_layout_from_manifests(
    manifests: &[(String, crate::package_json::PackageJson)],
) -> PackageLayout {
    let mut by_name = HashMap::new();
    for (path, parsed) in manifests {
        let Some(name) = &parsed.name else {
            continue;
        };
        let dir = path
            .strip_suffix("/package.json")
            .or_else(|| path.strip_suffix("package.json"))
            .unwrap_or("");
        by_name.insert(name.clone(), dir.to_owned());
    }
    PackageLayout { by_name }
}

/// Rewrites a `.js`/`.cjs`/`.mjs` specifier to TypeScript siblings when NodeNext applies.
pub fn rewrite_js_specifier(spec: &str, mode: ModuleResolution) -> String {
    if mode != ModuleResolution::NodeNext {
        return spec.to_owned();
    }
    for (from, to) in [
        (".js", ".ts"),
        (".cjs", ".cts"),
        (".mjs", ".mts"),
    ] {
        if let Some(base) = spec.strip_suffix(from) {
            return format!("{base}{to}");
        }
    }
    spec.to_owned()
}

pub fn normalize_under_repo(repo_root: &Path, path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(c) => out.push(c),
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => out.push(component.as_os_str()),
        }
    }
    let abs = repo_root.join(&out);
    if abs.starts_with(repo_root) {
        Some(abs)
    } else {
        None
    }
}

pub fn resolve_path_alias(
    spec: &str,
    from_file: &str,
    options: &CompilerOptions,
    repo_root: &Path,
) -> Option<String> {
    let from_dir = Path::new(from_file).parent().unwrap_or_else(|| Path::new(""));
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
        let joined = from_dir.join(target_prefix).join(rest.trim_start_matches('/'));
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

pub fn resolve_relative_spec(
    spec: &str,
    from_file: &str,
    options: &CompilerOptions,
    repo_root: &Path,
) -> ModulePath {
    let mode = ModuleResolution::parse(options.module_resolution.as_deref());
    if !spec.starts_with('.') && !spec.starts_with('/') {
        return ModulePath::Unresolved;
    }
    let rewritten = rewrite_js_specifier(spec, mode);
    let from_dir = Path::new(from_file).parent().unwrap_or_else(|| Path::new(""));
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
    let exts = [".ts", ".tsx", ".mts", ".cts", "/index.ts", "/index.tsx"];
    if base.extension().is_some() {
        out.push(base.to_path_buf());
    }
    for ext in exts {
        out.push(PathBuf::from(format!("{}{}", base.display(), ext)));
    }
    if mode == ModuleResolution::Bundler {
        if let Some(stem) = base.to_str() {
            out.push(PathBuf::from(format!("{stem}.ts")));
        }
    }
    out
}

pub fn resolve_package_spec(spec: &str, layout: &PackageLayout) -> ModulePath {
    let (name, _sub) = spec
        .split_once('/')
        .map_or((spec, ""), |(n, rest)| (n, rest));
    layout
        .by_name
        .get(name)
        .map(|dir| ModulePath::Package(dir.clone()))
        .unwrap_or(ModulePath::Unresolved)
}

pub fn is_ambient_file(path: &str) -> bool {
    path.ends_with(".d.ts")
        || path.ends_with(".d.mts")
        || path.ends_with(".d.cts")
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
    resolve_package_spec(spec, layout)
}

#[derive(Debug, Clone, Default)]
pub struct BarrelMemo {
    seen: HashMap<(String, usize), Option<String>>,
}

impl BarrelMemo {
    pub fn get(&self, key: &(String, usize)) -> Option<&Option<String>> {
        self.seen.get(key)
    }

    pub fn insert(&mut self, key: (String, usize), value: Option<String>) {
        self.seen.insert(key, value);
    }
}

/// Bounded re-export lookup (file path, export name) → defining file or None on cycle/depth.
pub fn barrel_lookup(
    start_file: &str,
    name: &str,
    depth: usize,
    memo: &mut BarrelMemo,
    exports: &HashMap<String, Vec<(String, bool)>>,
) -> Option<String> {
    if depth >= MAX_BARREL_DEPTH {
        return None;
    }
    let key = (start_file.to_owned(), depth);
    if let Some(hit) = memo.get(&(start_file.to_owned(), depth)) {
        return hit.clone();
    }
    let mut result = None;
    if let Some(rows) = exports.get(start_file) {
        let mut hits: Vec<_> = rows
            .iter()
            .filter(|(n, _)| n == name)
            .collect();
        if hits.len() == 1 {
            result = Some(start_file.to_owned());
        } else if hits.len() > 1 {
            memo.insert(key, None);
            return None;
        }
    }
    memo.insert(key, result.clone());
    result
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
        assert_eq!(
            rewrite_js_specifier("./file.js", ModuleResolution::Bundler),
            "./file.js"
        );
    }

    #[test]
    fn relative_resolves_ts_sibling() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/a.ts"), "export {}").unwrap();
        let opts = CompilerOptions {
            module_resolution: Some("nodenext".to_owned()),
            paths: Vec::new(),
        };
        let hit = resolve_relative_spec("./a.ts", "src/caller.ts", &opts, root);
        assert!(matches!(hit, ModulePath::Source(p) if p == "src/a.ts"));
    }

    #[test]
    fn path_escape_refused() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        let opts = CompilerOptions {
            module_resolution: Some("bundler".to_owned()),
            paths: vec![("@/".to_owned(), vec!["src/*".to_owned()])],
        };
        let hit = resolve_specifier("@/../../outside", "src/x.ts", &opts, &PackageLayout::default(), root);
        assert_eq!(hit, ModulePath::Unresolved);
    }
}
