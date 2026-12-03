//! Filesystem-backed TypeScript module resolution for the resolver.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use phantom_fractal_lang::{ResolveInput, SymbolKind, UseBinding};

use crate::module_resolve::{
    BarrelResolve, ModulePath, PackageLayout, package_layout_from_manifests, resolve_barrel_export,
    resolve_specifier,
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
        let mut i = 0;
        while i < end && i < b.len() && first[i] == b[i] {
            i += 1;
        }
        end = i;
        while end > 0 && first[end - 1] != b'/' {
            end -= 1;
        }
    }
    if end == 0 {
        PathBuf::from(".")
    } else {
        PathBuf::from(std::str::from_utf8(&first[..end]).unwrap_or("."))
    }
}

fn package_dir_for_file(input: &ResolveInput, file: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for t in &input.targets {
        let root = t.root.trim_end_matches('/');
        if root.is_empty() {
            continue;
        }
        let prefix = format!("{root}/");
        if file == root || file.starts_with(&prefix) {
            let len = root.len();
            if best.as_ref().is_none_or(|(l, _)| len > *l) {
                best = Some((len, root.to_owned()));
            }
        }
    }
    best.map(|(_, r)| r)
}

fn load_layout(repo_root: &Path, input: &ResolveInput) -> PackageLayout {
    let mut manifests: Vec<(String, PackageJson)> = Vec::new();
    let mut seen = HashSet::new();
    let candidates = std::iter::once(String::new())
        .chain(input.targets.iter().map(|t| t.root.clone()))
        .collect::<Vec<_>>();
    for root in candidates {
        let rel = if root.is_empty() {
            "package.json".to_owned()
        } else {
            format!("{root}/package.json")
        };
        if !seen.insert(rel.clone()) {
            continue;
        }
        let abs = repo_root.join(&rel);
        if !abs.is_file() {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(&abs) {
            if let Ok(parsed) = parse_package_json(&text) {
                manifests.push((rel, parsed));
            }
        }
    }
    package_layout_from_manifests(&manifests)
}

fn compiler_options(repo_root: &Path, pkg_dir: &str) -> CompilerOptions {
    let dir = if pkg_dir.is_empty() {
        repo_root.to_path_buf()
    } else {
        repo_root.join(pkg_dir)
    };
    load_tsconfig_program(repo_root, &dir)
        .map(|p| p.compiler_options)
        .unwrap_or_else(|_| tsconfig::CompilerOptions {
            module_resolution: Some("classic".to_owned()),
            paths: Vec::new(),
            allow_importing_ts_extensions: false,
        })
}

impl<'a> TsModuleCtx<'a> {
    pub fn build(input: &'a ResolveInput, idx: &'a TsIndex<'a>) -> Self {
        let repo_root = infer_repo_root(input);
        let layout = load_layout(&repo_root, input);
        let mut options_by_pkg = HashMap::new();
        for t in &input.targets {
            let key = t.root.clone();
            if options_by_pkg.contains_key(&key) {
                continue;
            }
            options_by_pkg.insert(key.clone(), compiler_options(&repo_root, &key));
        }
        if !options_by_pkg.contains_key("") {
            options_by_pkg.insert(String::new(), compiler_options(&repo_root, ""));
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
        let mut local_exports: HashMap<String, HashSet<String>> = HashMap::new();
        for sym in &input.symbols {
            if sym.file.is_empty() {
                continue;
            }
            if matches!(
                sym.kind,
                SymbolKind::Function | SymbolKind::Class | SymbolKind::Var | SymbolKind::Method
            ) {
                local_exports
                    .entry(sym.file.clone())
                    .or_default()
                    .insert(sym.name.clone());
            }
        }
        let mut star_edges: HashMap<String, Vec<String>> = HashMap::new();
        for u in &input.uses {
            if !u.glob || u.alias.is_some() || u.scope == EXPORT_TYPE_ONLY {
                continue;
            }
            if let Some(resolved) = self.resolve_specifier_file_input(&u.path, &u.file, input) {
                star_edges.entry(u.file.clone()).or_default().push(resolved);
            }
        }
        self.local_exports = local_exports;
        self.star_edges = star_edges;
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
            let joined = from_dir.join(&rewritten);
            let rel = joined.to_string_lossy().replace('\\', "/");
            if let Some(hit) = self.match_indexed_file(&rel) {
                return Some(hit);
            }
            for cand in candidate_rel_paths(&rel) {
                if let Some(hit) = self.match_indexed_file(&cand) {
                    return Some(hit);
                }
            }
        }
        if let Some(hit) = self.match_indexed_file(spec) {
            return Some(hit);
        }
        let _ = opts;
        None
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
        if u.scope == EXPORT_NAMESPACE || u.scope == EXPORT_DEFAULT {
            return u.scope.as_str();
        }
        if !u.scope.is_empty() {
            return u.scope.as_str();
        }
        u.alias.as_deref().unwrap_or("")
    }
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
