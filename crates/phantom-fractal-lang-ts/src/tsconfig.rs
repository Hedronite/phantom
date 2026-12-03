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
    let primary = config_dir.join("tsconfig.json");
    let path = if primary.is_file() {
        primary
    } else {
        config_dir.join("tsconfig.build.json")
    };
    load_tsconfig_at(repo_root, &path, &mut HashSet::new())
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn load_tsconfig_at(
    repo_root: &Path,
    path: &Path,
    seen: &mut HashSet<PathBuf>,
) -> Result<TsProgram, TsConfigError> {
    let canon = canonical(path);
    if !seen.insert(canon.clone()) {
        return Err(TsConfigError::ExtendsCycle);
    }
    let result = load_uncycled(repo_root, path, seen);
    seen.remove(&canon);
    result
}

fn load_uncycled(
    repo_root: &Path,
    path: &Path,
    seen: &mut HashSet<PathBuf>,
) -> Result<TsProgram, TsConfigError> {
    let raw = read_raw_tsconfig(path)?;
    let mut program = TsProgram {
        compiler_options: compiler_options_from(raw.compiler_options),
        include: raw.include.unwrap_or_default(),
        exclude: raw.exclude.unwrap_or_default(),
    };
    apply_extends(repo_root, path, raw.extends, seen, &mut program)?;
    Ok(program)
}

fn read_raw_tsconfig(path: &Path) -> Result<RawTsConfig, TsConfigError> {
    let text = std::fs::read_to_string(path).map_err(|_| TsConfigError::Json)?;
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

fn normalize_under_repo(repo_root: &Path, path: &Path) -> Result<PathBuf, TsConfigError> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match fold_component(&mut out, component) {
            Err(TsConfigError::PathEscape) => return Err(TsConfigError::ExtendsEscape),
            other => other?,
        }
    }
    let abs = repo_root.join(out);
    let resolved = abs.canonicalize().unwrap_or(abs);
    contained_in_repo(repo_root, resolved)
}

fn contained_in_repo(repo_root: &Path, resolved: PathBuf) -> Result<PathBuf, TsConfigError> {
    let repo = canonical(repo_root);
    if !resolved.starts_with(&repo) {
        return Err(TsConfigError::ExtendsEscape);
    }
    Ok(resolved)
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
        assert_eq!(
            load_tsconfig_at(root, &cfg, &mut HashSet::new()),
            Err(TsConfigError::ExtendsEscape)
        );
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
        // Popping `..` past an empty buffer must escape, not silently succeed.
        let mut empty = PathBuf::new();
        assert_eq!(pop_parent(&mut empty), Err(TsConfigError::PathEscape));
        let mut nested = PathBuf::from("a/b");
        assert_eq!(pop_parent(&mut nested), Ok(()));
        assert_eq!(nested, PathBuf::from("a"));
    }
}
