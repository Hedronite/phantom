//! TypeScript walk driver (not wired into default registry until G2b).

use std::path::Path;

use phantom_fractal_extract::{LanguageDriver, ManifestFile, PackageGraph, SourceFileExtract};
use phantom_fractal_lang::{Language, Module, ResolveInput, Resolver, Target, TargetKind};
use phantom_fractal_store::Package;

use crate::extract::TsLanguage;
use crate::package_json::parse_package_json;
use crate::resolve::TsResolver;

const PRUNE_DIRS: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    ".next",
    ".turbo",
    ".astro",
    "coverage",
    ".svelte-kit",
    ".parcel-cache",
    ".vite",
];

#[derive(Debug, Default, Clone, Copy)]
pub struct TsDriver {
    lang: TsLanguage,
    resolver: TsResolver,
}

impl TsDriver {
    pub fn new() -> Self {
        Self {
            lang: TsLanguage::new(),
            resolver: TsResolver,
        }
    }
}

pub fn is_ts_dir_pruned(parent: &Path, name: &str, depth: usize) -> bool {
    PRUNE_DIRS.contains(&name) && has_package_json_ancestor(parent, depth)
}

fn has_package_json_ancestor(parent: &Path, depth: usize) -> bool {
    let mut cur = Some(parent);
    for _ in 0..depth {
        let Some(dir) = cur else {
            break;
        };
        if dir.join("package.json").is_file() {
            return true;
        }
        cur = dir.parent();
    }
    false
}

impl LanguageDriver for TsDriver {
    fn language(&self) -> &dyn Language {
        &self.lang
    }

    fn resolver(&self) -> &dyn Resolver {
        &self.resolver
    }

    fn manifest_names(&self) -> &'static [&'static str] {
        &["package.json", "tsconfig.json", "tsconfig.build.json"]
    }

    fn prune_rule(&self) -> fn(&Path, &str, usize) -> bool {
        is_ts_dir_pruned
    }

    fn build_graph(
        &self,
        manifests: &[ManifestFile],
        _files: &[SourceFileExtract],
    ) -> PackageGraph {
        let mut packages = Vec::new();
        let mut targets = Vec::new();
        let mut next_pkg = 1i64;
        for manifest in manifests {
            if !manifest.path.ends_with("package.json") {
                continue;
            }
            let Ok(parsed) = parse_package_json(&manifest.text) else {
                continue;
            };
            let Some(name) = parsed.name else {
                continue;
            };
            packages.push(Package {
                name: name.clone(),
                version: None,
                manifest_path: manifest.path.clone(),
                workspace_private: Some(parsed.private),
            });
            targets.push(Target {
                id: next_pkg,
                package: name.clone(),
                name: name.clone(),
                kind: TargetKind::Lib,
                root: manifest
                    .path
                    .rsplit_once('/')
                    .map_or(String::new(), |(d, _)| d.to_owned()),
            });
            next_pkg += 1;
        }
        PackageGraph {
            packages,
            targets,
            modules: vec![Module {
                id: 1,
                target: 1,
                parent: None,
                path: String::new(),
                file: String::new(),
                scope: String::new(),
            }],
            ..PackageGraph::default()
        }
    }

    fn method_owners(&self, _input: &ResolveInput) -> Option<Vec<(i64, i64)>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn prunes_node_modules_only_under_package_json() {
        let dir = tempdir().unwrap();
        let pkg = dir.path().join("pkg");
        fs::create_dir_all(pkg.join("node_modules")).unwrap();
        fs::write(pkg.join("package.json"), r#"{"name":"x"}"#).unwrap();
        assert!(is_ts_dir_pruned(&pkg, "node_modules", 1));
        assert!(!is_ts_dir_pruned(dir.path(), "node_modules", 1));
    }
}
