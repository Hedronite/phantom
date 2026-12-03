//! TypeScript directory pruning (Q11).

use std::path::Path;

const NODE_MODULES: &str = "node_modules";

const ARTIFACT_OUTPUT_DIRS: &[&str] = &[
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

pub fn is_ts_dir_pruned(parent: &Path, name: &str, depth: usize) -> bool {
    if name == NODE_MODULES {
        return has_package_json_ancestor(parent, depth);
    }
    if ARTIFACT_OUTPUT_DIRS.contains(&name) {
        return parent.join("package.json").is_file();
    }
    false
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
    fn prunes_build_and_coverage_only_as_direct_package_siblings() {
        let dir = tempdir().unwrap();
        let pkg = dir.path().join("pkg");
        fs::create_dir_all(pkg.join("build")).unwrap();
        fs::create_dir_all(pkg.join("src").join("layers").join("build")).unwrap();
        fs::create_dir_all(pkg.join("src").join("layers").join("coverage")).unwrap();
        fs::write(pkg.join("package.json"), r#"{"name":"app"}"#).unwrap();
        assert!(is_ts_dir_pruned(&pkg, "build", 1));
        assert!(is_ts_dir_pruned(&pkg, "coverage", 1));
        let layers = pkg.join("src").join("layers");
        assert!(!is_ts_dir_pruned(&layers, "build", 1));
        assert!(!is_ts_dir_pruned(&layers, "coverage", 1));
    }

    #[test]
    fn artifact_dirs_without_sibling_package_json_stay() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("build")).unwrap();
        assert!(!is_ts_dir_pruned(dir.path(), "build", 1));
    }
}
