//! TypeScript walk driver (not wired into default registry until G2b).

use std::path::Path;

use phantom_fractal_extract::{LanguageDriver, ManifestFile, PackageGraph, SourceFileExtract};
use phantom_fractal_lang::{
    Edge, Language, Module, ResolveCounts, ResolveInput, Resolver, Target, TargetKind,
};
use phantom_fractal_store::Package;

use crate::extract::TsLanguage;
use crate::package_json::parse_package_json;

/// G2b edges land later; returns an empty graph and zero counts.
#[derive(Debug, Default, Clone, Copy)]
pub struct TsResolver;

impl Resolver for TsResolver {
    fn name(&self) -> &'static str {
        "ts"
    }

    fn resolve(&self, _input: &ResolveInput) -> (Vec<Edge>, ResolveCounts) {
        (Vec::new(), ResolveCounts::default())
    }
}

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

    #[test]
    fn driver_manifest_names_and_method_owners() {
        let d = TsDriver::new();
        assert_eq!(
            d.manifest_names(),
            &["package.json", "tsconfig.json", "tsconfig.build.json"]
        );
        assert!(d.method_owners(&ResolveInput::default()).is_none());
        assert_eq!(d.language().name(), "ts");
        assert_eq!(d.resolver().name(), "ts");
        let (edges, counts) = d.resolver().resolve(&ResolveInput::default());
        assert!(edges.is_empty());
        assert_eq!(counts.unresolved, 0);
        assert_eq!(counts.edges, 0);
    }

    #[test]
    fn build_graph_from_package_json_manifest() {
        let d = TsDriver::new();
        let graph = d.build_graph(
            &[ManifestFile {
                path: "apps/demo/package.json".into(),
                text: r#"{"name":"@demo/app","private":true}"#.into(),
            }],
            &[],
        );
        assert_eq!(graph.packages.len(), 1);
        assert_eq!(graph.targets.len(), 1);
        assert_eq!(graph.packages[0].name, "@demo/app");
        assert_eq!(graph.packages[0].workspace_private, Some(true));
        assert_eq!(graph.targets[0].root, "apps/demo");
        assert_eq!(graph.modules.len(), 1);
        assert_eq!(graph.modules[0].target, 1);
    }

    #[test]
    fn build_graph_skips_non_package_manifests() {
        let d = TsDriver::new();
        let graph = d.build_graph(
            &[ManifestFile {
                path: "apps/demo/tsconfig.json".into(),
                text: "{}".into(),
            }],
            &[],
        );
        assert!(graph.packages.is_empty());
        assert!(graph.targets.is_empty());
    }
}
