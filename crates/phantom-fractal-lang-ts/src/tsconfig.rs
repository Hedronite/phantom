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
}

#[derive(Deserialize)]
struct RawTsConfig {
    #[serde(default)]
    compiler_options: Option<RawCompilerOptions>,
    #[serde(default)]
    include: Option<Vec<String>>,
    #[serde(default)]
    exclude: Option<Vec<String>>,
    extends: Option<ExtendsField>,
}

#[derive(Deserialize)]
struct RawCompilerOptions {
    module_resolution: Option<String>,
    paths: Option<std::collections::BTreeMap<String, Vec<String>>>,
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

fn load_tsconfig_at(
    repo_root: &Path,
    path: &Path,
    seen: &mut HashSet<PathBuf>,
) -> Result<TsProgram, TsConfigError> {
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !seen.insert(canon.clone()) {
        return Err(TsConfigError::ExtendsCycle);
    }
    let text = std::fs::read_to_string(path).map_err(|_| TsConfigError::Json)?;
    let json = strip_jsonc(&text).map_err(TsConfigError::Jsonc)?;
    let raw: RawTsConfig = serde_json::from_str(&json).map_err(|_| TsConfigError::Json)?;
    let mut program = TsProgram {
        compiler_options: compiler_options_from(raw.compiler_options),
        include: raw.include.unwrap_or_default(),
        exclude: raw.exclude.unwrap_or_default(),
    };
    if let Some(extends) = raw.extends {
        for parent in extends_list(extends) {
            let parent_path = resolve_extends(repo_root, path, &parent)?;
            let base = load_tsconfig_at(repo_root, &parent_path, seen)?;
            merge_program(&mut program, base);
        }
    }
    seen.remove(&canon);
    Ok(program)
}

fn compiler_options_from(raw: Option<RawCompilerOptions>) -> CompilerOptions {
    let Some(raw) = raw else {
        return CompilerOptions::default();
    };
    let paths = raw.paths.unwrap_or_default().into_iter().collect();
    CompilerOptions {
        module_resolution: raw.module_resolution,
        paths,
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
    let normalized = normalize_under_repo(repo_root, &joined)?;
    Ok(normalized)
}

fn normalize_under_repo(repo_root: &Path, path: &Path) -> Result<PathBuf, TsConfigError> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if !out.pop() {
                    return Err(TsConfigError::PathEscape);
                }
            }
            Component::Normal(c) => out.push(c),
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => out.push(component.as_os_str()),
        }
    }
    let abs = repo_root.join(out);
    let repo = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let resolved = abs.canonicalize().unwrap_or(abs);
    if !resolved.starts_with(&repo) {
        return Err(TsConfigError::ExtendsEscape);
    }
    Ok(resolved)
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
}
