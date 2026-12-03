//! `package.json` fields needed for workspace graph and Q10/Q11.

use serde::Deserialize;

use crate::jsonc::strip_jsonc;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageJson {
    pub name: Option<String>,
    pub private: bool,
    pub workspaces: Vec<String>,
    pub main: Option<String>,
    pub module: Option<String>,
    pub exports: ExportsField,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ExportsField {
    #[default]
    Absent,
    String(String),
    Map(Vec<(String, String)>),
}

#[derive(Deserialize)]
struct RawPackage {
    name: Option<String>,
    #[serde(default)]
    private: bool,
    #[serde(default)]
    workspaces: WorkspaceField,
    main: Option<String>,
    module: Option<String>,
    exports: Option<serde_json::Value>,
}

#[derive(Deserialize, Default)]
#[serde(untagged)]
enum WorkspaceField {
    #[default]
    Absent,
    One(String),
    Many(Vec<String>),
    #[allow(dead_code)]
    Other(serde_json::Value),
}

/// Parses a `package.json` body after JSONC stripping.
pub fn parse_package_json(text: &str) -> Result<PackageJson, PackageJsonError> {
    let json = strip_jsonc(text).map_err(PackageJsonError::from)?;
    let raw: RawPackage = serde_json::from_str(&json).map_err(PackageJsonError::from)?;
    Ok(PackageJson {
        name: raw.name,
        private: raw.private,
        workspaces: workspaces_from(raw.workspaces),
        main: raw.main,
        module: raw.module,
        exports: exports_from(raw.exports),
    })
}

fn workspaces_from(field: WorkspaceField) -> Vec<String> {
    match field {
        WorkspaceField::One(w) => vec![w],
        WorkspaceField::Many(v) => v,
        WorkspaceField::Absent | WorkspaceField::Other(_) => Vec::new(),
    }
}

fn exports_from(value: Option<serde_json::Value>) -> ExportsField {
    let Some(value) = value else {
        return ExportsField::Absent;
    };
    match value {
        serde_json::Value::String(s) => ExportsField::String(s),
        serde_json::Value::Object(map) => {
            let mut pairs = Vec::new();
            for (k, v) in map {
                if let serde_json::Value::String(s) = v {
                    pairs.push((k, s));
                }
            }
            ExportsField::Map(pairs)
        }
        _ => ExportsField::Absent,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageJsonError {
    Jsonc(crate::jsonc::JsoncError),
    Json,
}

impl From<crate::jsonc::JsoncError> for PackageJsonError {
    fn from(err: crate::jsonc::JsoncError) -> Self {
        Self::Jsonc(err)
    }
}

impl From<serde_json::Error> for PackageJsonError {
    fn from(_: serde_json::Error) -> Self {
        Self::Json
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_private_and_workspaces_array() {
        let text = r#"{
          "name": "@scope/pkg",
          "private": true,
          "workspaces": ["apps/*", "packages/*"],
          "main": "./dist/index.js",
          "module": "./src/index.ts"
        }"#;
        let pkg = parse_package_json(text).unwrap();
        assert_eq!(pkg.name.as_deref(), Some("@scope/pkg"));
        assert!(pkg.private);
        assert_eq!(pkg.workspaces.len(), 2);
        assert_eq!(pkg.main.as_deref(), Some("./dist/index.js"));
    }

    #[test]
    fn ignores_non_array_workspaces() {
        let text = r#"{"name":"x","workspaces":42}"#;
        let pkg = parse_package_json(text).unwrap();
        assert!(pkg.workspaces.is_empty());
    }
}
