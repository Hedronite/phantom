//! TypeScript / TSX extractor.

mod detail;
mod items;
mod scan;

use std::path::Path;

use phantom_fractal_lang::{Extract, ExtractError, Language};
use tree_sitter::{Node, Parser, Tree};

#[allow(unused_imports)]
pub use scan::with_test_scan_limits;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TsFlavor {
    TypeScript,
    Tsx,
    Unsupported,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct TsLanguage;

impl TsLanguage {
    pub fn new() -> Self {
        Self
    }
}

impl Language for TsLanguage {
    fn name(&self) -> &'static str {
        "ts"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["ts", "tsx", "mts", "cts"]
    }

    fn qualifier_separator(&self) -> &'static str {
        "::"
    }

    fn has_parse_errors_path(&self, path: &str, source: &str) -> bool {
        let Ok(tree) = parse_tree(path, source) else {
            return true;
        };
        node_has_parse_errors(tree.root_node())
    }

    fn extract(&self, source: &str) -> Result<Extract, ExtractError> {
        self.extract_path("file.ts", source)
    }

    fn extract_path(&self, path: &str, source: &str) -> Result<Extract, ExtractError> {
        let tree = parse_tree(path, source)?;
        let src = source.as_bytes();
        let mut out = Extract::default();
        items::collect_declarations(tree.root_node(), src, path, &mut out);
        if scan::scan_tree(tree.root_node(), src, path, &mut out) {
            return Err(ExtractError::ScanBudgetExceeded);
        }
        Ok(out)
    }
}

fn flavor_for_path(path: &str) -> TsFlavor {
    match Path::new(path).extension().and_then(|e| e.to_str()) {
        Some("tsx") => TsFlavor::Tsx,
        Some("ts") | Some("mts") | Some("cts") => TsFlavor::TypeScript,
        _ => TsFlavor::Unsupported,
    }
}

fn parse_tree(path: &str, source: &str) -> Result<Tree, ExtractError> {
    let lang = match flavor_for_path(path) {
        TsFlavor::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        TsFlavor::Tsx => tree_sitter_typescript::LANGUAGE_TSX,
        TsFlavor::Unsupported => return Err(ExtractError::Parse),
    };
    let mut parser = Parser::new();
    parser
        .set_language(&lang.into())
        .map_err(|err| ExtractError::Grammar(err.to_string()))?;
    parser.parse(source, None).ok_or(ExtractError::Parse)
}

fn node_has_parse_errors(root: Node<'_>) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            return true;
        }
        let mut cur = node.walk();
        for child in node.children(&mut cur) {
            stack.push(child);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_file_flags_jsx_as_parse_errors() {
        let lang = TsLanguage::new();
        assert!(lang.has_parse_errors_path("src/a.ts", "const x = <Foo />;"));
    }

    #[test]
    fn rejects_non_ts_extensions() {
        let lang = TsLanguage::new();
        assert!(matches!(
            lang.extract_path("src/a.js", "export {}"),
            Err(ExtractError::Parse)
        ));
    }

    #[test]
    fn extract_delegates_to_file_ts_path() {
        let lang = TsLanguage::new();
        let a = lang.extract("export function a() {}").unwrap();
        let b = lang
            .extract_path("file.ts", "export function a() {}")
            .unwrap();
        assert_eq!(a.items.len(), b.items.len());
    }

    #[test]
    fn class_items_use_class_kind() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "export class Widget { run() {} }
",
            )
            .unwrap();
        assert!(
            out.items
                .iter()
                .any(|i| i.kind == phantom_fractal_lang::ItemKind::Class)
        );
    }
}
