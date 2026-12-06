//! `tsconfig` loading with JSONC, `extends`, and repo-root sandbox.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::jsonc::strip_jsonc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsProgram {
    pub compiler_options: CompilerOptions,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompilerOptions {
    pub module_resolution: Option<String>,
    pub paths: Vec<(String, Vec<String>)>,
    pub allow_importing_ts_extensions: bool,
}

#[derive(Deserialize)]
struct RawTsConfig {
    #[serde(default, alias = "compilerOptions")]
    compiler_options: Option<RawCompilerOptions>,
    #[serde(default)]
    include: Option<Vec<String>>,
    #[serde(default)]
    exclude: Option<Vec<String>>,
    extends: Option<ExtendsField>,
}

#[derive(Deserialize)]
struct RawCompilerOptions {
    #[serde(rename = "moduleResolution", alias = "module_resolution")]
    module_resolution: Option<String>,
    paths: Option<std::collections::BTreeMap<String, Vec<String>>>,
    #[serde(default, rename = "allowImportingTsExtensions")]
    allow_importing_ts_extensions: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ExtendsField {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TsConfigError {
    Jsonc(crate::jsonc::JsoncError),
    Json,
    ExtendsCycle,
    PathEscape,
    ExtendsEscape,
}

/// Loads a program from `config_dir/tsconfig.json`, not `tsconfig.build.json` when both exist.
pub fn load_tsconfig_program(
    repo_root: &Path,
    config_dir: &Path,
) -> Result<TsProgram, TsConfigError> {
    let canon_dir = confine_under_repo(repo_root, config_dir)?;
    let primary = canon_dir.join("tsconfig.json");
    let path = if primary.is_file() {
        primary
    } else {
        canon_dir.join("tsconfig.build.json")
    };
    load_tsconfig_at(repo_root, &path, &mut HashSet::new())
}

fn canonical_repo(repo_root: &Path) -> Result<PathBuf, TsConfigError> {
    repo_root
        .canonicalize()
        .map_err(|_| TsConfigError::PathEscape)
}

/// Canonicalizes `path` relative to `repo_root` and rejects targets outside the repo.
fn confine_under_repo(repo_root: &Path, path: &Path) -> Result<PathBuf, TsConfigError> {
    let root = canonical_repo(repo_root)?;
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let canon = joined
        .canonicalize()
        .map_err(|_| TsConfigError::PathEscape)?;
    if !canon.starts_with(&root) {
        return Err(TsConfigError::PathEscape);
    }
    Ok(canon)
}

fn load_tsconfig_at(
    repo_root: &Path,
    path: &Path,
    seen: &mut HashSet<PathBuf>,
) -> Result<TsProgram, TsConfigError> {
    let canon = confine_under_repo(repo_root, path)?;
    if !seen.insert(canon.clone()) {
        return Err(TsConfigError::ExtendsCycle);
    }
    let result = load_uncycled(repo_root, &canon, seen);
    seen.remove(&canon);
    result
}

fn load_uncycled(
    repo_root: &Path,
    path: &Path,
    seen: &mut HashSet<PathBuf>,
) -> Result<TsProgram, TsConfigError> {
    let raw = read_raw_tsconfig(repo_root, path)?;
    let mut program = TsProgram {
        compiler_options: compiler_options_from(raw.compiler_options),
        include: raw.include.unwrap_or_default(),
        exclude: raw.exclude.unwrap_or_default(),
    };
    apply_extends(repo_root, path, raw.extends, seen, &mut program)?;
    Ok(program)
}

fn read_confined_utf8(repo_root: &Path, path: &Path) -> Result<String, TsConfigError> {
    let confined = confine_under_repo(repo_root, path)?;
    if !confined.is_file() {
        return Err(TsConfigError::Json);
    }
    std::fs::read_to_string(&confined).map_err(|_| TsConfigError::Json)
}

fn read_raw_tsconfig(repo_root: &Path, path: &Path) -> Result<RawTsConfig, TsConfigError> {
    let text = read_confined_utf8(repo_root, path)?;
    let json = strip_jsonc(&text).map_err(TsConfigError::Jsonc)?;
    serde_json::from_str(&json).map_err(|_| TsConfigError::Json)
}

fn apply_extends(
    repo_root: &Path,
    from: &Path,
    extends: Option<ExtendsField>,
    seen: &mut HashSet<PathBuf>,
    program: &mut TsProgram,
) -> Result<(), TsConfigError> {
    let Some(extends) = extends else {
        return Ok(());
    };
    for parent in extends_list(extends) {
        let parent_path = resolve_extends(repo_root, from, &parent)?;
        let base = load_tsconfig_at(repo_root, &parent_path, seen)?;
        merge_program(program, base);
    }
    Ok(())
}

fn compiler_options_from(raw: Option<RawCompilerOptions>) -> CompilerOptions {
    let Some(raw) = raw else {
        return CompilerOptions::default();
    };
    let paths = raw.paths.unwrap_or_default().into_iter().collect();
    CompilerOptions {
        module_resolution: raw.module_resolution,
        paths,
        allow_importing_ts_extensions: raw.allow_importing_ts_extensions,
    }
}

fn extends_list(field: ExtendsField) -> Vec<String> {
    match field {
        ExtendsField::One(s) => vec![s],
        ExtendsField::Many(v) => v,
    }
}

fn resolve_extends(repo_root: &Path, from: &Path, spec: &str) -> Result<PathBuf, TsConfigError> {
    let base = from.parent().unwrap_or_else(|| Path::new("."));
    let joined = base.join(spec);
    normalize_under_repo(repo_root, &joined)
}

fn fold_path_under_repo(path: &Path) -> Result<PathBuf, TsConfigError> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match fold_component(&mut out, component) {
            Err(TsConfigError::PathEscape) => return Err(TsConfigError::ExtendsEscape),
            other => other?,
        }
    }
    Ok(out)
}

fn normalize_under_repo(repo_root: &Path, path: &Path) -> Result<PathBuf, TsConfigError> {
    let folded = fold_path_under_repo(path)?;
    let abs = canonical_repo(repo_root)?.join(folded);
    contained_in_repo(repo_root, abs)
}

fn resolved_inside_repo(repo: &Path, path: &Path) -> Result<PathBuf, TsConfigError> {
    let resolved = path.canonicalize().map_err(|_| TsConfigError::PathEscape)?;
    if !resolved.starts_with(repo) {
        return Err(TsConfigError::ExtendsEscape);
    }
    Ok(resolved)
}

fn contained_in_repo(repo_root: &Path, path: PathBuf) -> Result<PathBuf, TsConfigError> {
    let repo = canonical_repo(repo_root)?;
    resolved_inside_repo(&repo, &path)
}

fn fold_component(out: &mut PathBuf, component: Component<'_>) -> Result<(), TsConfigError> {
    match component {
        Component::ParentDir => pop_parent(out),
        Component::Normal(c) => {
            out.push(c);
            Ok(())
        }
        Component::RootDir | Component::Prefix(_) => {
            out.push(component.as_os_str());
            Ok(())
        }
        Component::CurDir => Ok(()),
    }
}

fn pop_parent(out: &mut PathBuf) -> Result<(), TsConfigError> {
    if out.pop() {
        Ok(())
    } else {
        Err(TsConfigError::PathEscape)
    }
}

fn merge_program(dst: &mut TsProgram, base: TsProgram) {
    if dst.compiler_options.module_resolution.is_none() {
        dst.compiler_options.module_resolution = base.compiler_options.module_resolution;
    }
    if dst.compiler_options.paths.is_empty() {
        dst.compiler_options.paths = base.compiler_options.paths;
    }
    if dst.include.is_empty() {
        dst.include = base.include;
    }
    if dst.exclude.is_empty() {
        dst.exclude = base.exclude;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    #[test]
    fn detects_extends_cycle() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let a = root.join("tsconfig.a.json");
        let b = root.join("tsconfig.b.json");
        fs::write(
            &a,
            r#"{"extends":"./tsconfig.b.json","compilerOptions":{}}"#,
        )
        .unwrap();
        fs::write(
            &b,
            r#"{"extends":"./tsconfig.a.json","compilerOptions":{}}"#,
        )
        .unwrap();
        assert_eq!(
            load_tsconfig_at(root, &a, &mut HashSet::new()),
            Err(TsConfigError::ExtendsCycle)
        );
    }

    #[test]
    fn refuses_extends_outside_repo() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let cfg = root.join("tsconfig.json");
        fs::write(
            &cfg,
            r#"{"extends":"../../../etc/passwd","compilerOptions":{}}"#,
        )
        .unwrap();
        assert!(matches!(
            load_tsconfig_at(root, &cfg, &mut HashSet::new()),
            Err(TsConfigError::ExtendsEscape) | Err(TsConfigError::PathEscape)
        ));
    }

    #[test]
    fn compiler_options_parsed_from_leaf_config() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("tsconfig.json"),
            r#"{"compiler_options":{"module_resolution":"node10","paths":{"@app/*":["src/*"]}}}"#,
        )
        .unwrap();
        let prog = load_tsconfig_program(root, root).unwrap();
        assert_eq!(
            prog.compiler_options.module_resolution.as_deref(),
            Some("node10")
        );
        assert_eq!(prog.compiler_options.paths.len(), 1);
    }

    #[test]
    fn merge_program_inherits_base_fields() {
        let mut dst = TsProgram {
            compiler_options: CompilerOptions::default(),
            include: Vec::new(),
            exclude: vec!["out".to_owned()],
        };
        let base = TsProgram {
            compiler_options: CompilerOptions {
                module_resolution: Some("bundler".to_owned()),
                paths: vec![("@x/*".to_owned(), vec!["lib/*".to_owned()])],
                allow_importing_ts_extensions: false,
            },
            include: vec!["src".to_owned()],
            exclude: Vec::new(),
        };
        merge_program(&mut dst, base);
        assert_eq!(
            dst.compiler_options.module_resolution.as_deref(),
            Some("bundler")
        );
        assert_eq!(dst.include, vec!["src".to_owned()]);
        assert_eq!(dst.exclude, vec!["out".to_owned()]);
    }

    #[test]
    fn normalize_keeps_relative_path_inside_repo() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("child.json"), r#"{}"#).unwrap();
        let hit = normalize_under_repo(root, Path::new("child.json")).unwrap();
        assert_eq!(hit, root.join("child.json").canonicalize().unwrap());
    }

    #[test]
    fn pop_parent_on_empty_path_is_path_escape() {
        let mut empty = PathBuf::new();
        assert_eq!(pop_parent(&mut empty), Err(TsConfigError::PathEscape));
        let mut nested = PathBuf::from("a/b");
        assert_eq!(pop_parent(&mut nested), Ok(()));
        assert_eq!(nested, PathBuf::from("a"));
    }

    #[test]
    fn read_confined_utf8_reads_leaf_config() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("leaf.json"), r#"{"compilerOptions":{}}"#).unwrap();
        let text = read_confined_utf8(root, &root.join("leaf.json")).unwrap();
        assert!(text.contains("compilerOptions"));
    }

    #[test]
    fn read_confined_utf8_directory_is_json_error() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("dir-only")).unwrap();
        assert_eq!(
            read_confined_utf8(root, &root.join("dir-only")),
            Err(TsConfigError::Json)
        );
    }

    #[test]
    fn fold_path_under_repo_skips_cur_dir() {
        let folded = fold_path_under_repo(Path::new("./nested/./file.json")).unwrap();
        assert_eq!(folded, PathBuf::from("nested/file.json"));
    }

    fn outside_repo() -> tempfile::TempDir {
        tempdir().unwrap()
    }

    fn write_outside_tsconfig(outside: &Path) {
        fs::write(
            outside,
            r#"{"compilerOptions":{"paths":{"@g0-outside/*":["gone/*"]}}}}"#,
        )
        .unwrap();
    }

    #[test]
    fn g0_w19_tsconfig_leaf_symlink_outside_repo() {
        let repo = tempdir().unwrap();
        let outside = outside_repo();
        write_outside_tsconfig(&outside.path().join("evil.json"));
        symlink(
            outside.path().join("evil.json"),
            repo.path().join("tsconfig.json"),
        )
        .unwrap();
        assert!(matches!(
            load_tsconfig_program(repo.path(), repo.path()),
            Err(TsConfigError::PathEscape) | Err(TsConfigError::ExtendsEscape)
        ));
    }

    #[test]
    fn g0_w19_parent_directory_symlink_outside_repo() {
        let repo = tempdir().unwrap();
        let outside = outside_repo();
        let real = outside.path().join("nest");
        fs::create_dir_all(&real).unwrap();
        write_outside_tsconfig(&real.join("tsconfig.json"));
        symlink(&real, repo.path().join("linked")).unwrap();
        assert!(matches!(
            load_tsconfig_program(repo.path(), &repo.path().join("linked")),
            Err(TsConfigError::PathEscape) | Err(TsConfigError::ExtendsEscape)
        ));
    }

    #[test]
    fn g0_w19_tsconfig_build_symlink_outside_repo() {
        let repo = tempdir().unwrap();
        let outside = outside_repo();
        write_outside_tsconfig(&outside.path().join("build.json"));
        symlink(
            outside.path().join("build.json"),
            repo.path().join("tsconfig.build.json"),
        )
        .unwrap();
        assert!(matches!(
            load_tsconfig_program(repo.path(), repo.path()),
            Err(TsConfigError::PathEscape) | Err(TsConfigError::ExtendsEscape)
        ));
    }

    #[test]
    fn g0_w19_extends_base_symlink_outside_repo() {
        let repo = tempdir().unwrap();
        let outside = outside_repo();
        write_outside_tsconfig(&outside.path().join("base.json"));
        symlink(
            outside.path().join("base.json"),
            repo.path().join("base.json"),
        )
        .unwrap();
        fs::write(
            repo.path().join("tsconfig.json"),
            r#"{"extends":"./base.json","compilerOptions":{}}"#,
        )
        .unwrap();
        assert!(matches!(
            load_tsconfig_program(repo.path(), repo.path()),
            Err(TsConfigError::PathEscape) | Err(TsConfigError::ExtendsEscape)
        ));
    }

    #[test]
    fn g0_w19_package_json_symlink_stays_outside_repo_reads() {
        use crate::resolve::module_ctx::read_confined_file;

        let repo = tempdir().unwrap();
        let outside = outside_repo();
        fs::write(
            outside.path().join("package.json"),
            r#"{"name":"marker-outside"}"#,
        )
        .unwrap();
        symlink(
            outside.path().join("package.json"),
            repo.path().join("package.json"),
        )
        .unwrap();
        let canon_root = canonical_repo(repo.path()).unwrap();
        assert!(read_confined_file(&canon_root, "package.json").is_none());
    }
}
