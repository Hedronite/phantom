use std::collections::HashMap;

use phantom_fractal_lang::{Id, ResolveInput, Symbol, SymbolKind, UseBinding};

pub(crate) struct TsIndex<'a> {
    modules_by_file: HashMap<&'a str, Id>,
    callable_by_mod: HashMap<(Id, &'a str), Vec<&'a Symbol>>,
    methods_by_mod: HashMap<(Id, &'a str), Vec<&'a Symbol>>,
    _uses_by_file: HashMap<&'a str, Vec<&'a UseBinding>>,
    _symbols: &'a [Symbol],
}

fn index_modules(input: &ResolveInput) -> HashMap<&str, Id> {
    let mut modules_by_file = HashMap::new();
    for m in &input.modules {
        if !m.file.is_empty() {
            modules_by_file.insert(m.file.as_str(), m.id);
        }
    }
    modules_by_file
}

type CallableIndex<'a> = HashMap<(Id, &'a str), Vec<&'a Symbol>>;

fn index_callables(symbols: &[Symbol]) -> (CallableIndex<'_>, CallableIndex<'_>) {
    let mut callable_by_mod: CallableIndex<'_> = HashMap::new();
    let mut methods_by_mod: CallableIndex<'_> = HashMap::new();
    for sym in symbols {
        let Some(mod_id) = sym.module else {
            continue;
        };
        if matches!(
            sym.kind,
            SymbolKind::Function | SymbolKind::Method | SymbolKind::Class | SymbolKind::Var
        ) {
            callable_by_mod
                .entry((mod_id, sym.name.as_str()))
                .or_default()
                .push(sym);
        }
        if sym.kind == SymbolKind::Method {
            methods_by_mod
                .entry((mod_id, sym.name.as_str()))
                .or_default()
                .push(sym);
        }
    }
    (callable_by_mod, methods_by_mod)
}

fn index_uses(uses: &[UseBinding]) -> HashMap<&str, Vec<&UseBinding>> {
    let mut uses_by_file: HashMap<&str, Vec<&UseBinding>> = HashMap::new();
    for u in uses {
        uses_by_file.entry(u.file.as_str()).or_default().push(u);
    }
    uses_by_file
}

impl<'a> TsIndex<'a> {
    pub fn build(input: &'a ResolveInput) -> Self {
        let modules_by_file = index_modules(input);
        let (callable_by_mod, methods_by_mod) = index_callables(&input.symbols);
        let _uses_by_file = index_uses(&input.uses);
        Self {
            modules_by_file,
            callable_by_mod,
            methods_by_mod,
            _uses_by_file,
            _symbols: &input.symbols,
        }
    }

    pub fn callable_in_mod(&self, module: Id, name: &str) -> Vec<&Symbol> {
        self.callable_by_mod
            .get(&(module, name))
            .cloned()
            .unwrap_or_default()
    }

    pub fn methods_named(&self, module: Id, name: &str) -> Vec<&Symbol> {
        self.methods_by_mod
            .get(&(module, name))
            .cloned()
            .unwrap_or_default()
    }

    pub fn module_for_file(&self, file: &str) -> Option<Id> {
        self.modules_by_file.get(file).copied()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn uses_in_file(&self, file: &str) -> &[&UseBinding] {
        self._uses_by_file
            .get(file)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }
}

#[cfg(test)]
mod index_tests {
    use super::*;
    use phantom_fractal_lang::{Module, Target, TargetKind};

    #[test]
    fn skips_empty_module_file_and_maps_paths() {
        let input = ResolveInput {
            targets: vec![Target {
                id: 1,
                package: "p".into(),
                name: "p".into(),
                kind: TargetKind::Lib,
                root: "a.ts".into(),
            }],
            modules: vec![
                Module {
                    id: 1,
                    target: 1,
                    parent: None,
                    path: "a.ts".into(),
                    file: String::new(),
                    scope: String::new(),
                },
                Module {
                    id: 2,
                    target: 1,
                    parent: None,
                    path: "b.ts".into(),
                    file: "b.ts".into(),
                    scope: String::new(),
                },
            ],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        assert_eq!(idx.module_for_file("b.ts"), Some(2));
        assert_eq!(idx.module_for_file("a.ts"), None);
        assert_eq!(idx.module_for_file(""), None);
        assert_eq!(idx.module_for_file("b.ts"), Some(2));
        assert!(idx.callable_in_mod(2, "missing").is_empty());
        let input = ResolveInput {
            modules: vec![Module {
                id: 1,
                target: 1,
                parent: None,
                path: "a.ts".into(),
                file: "a.ts".into(),
                scope: String::new(),
            }],
            uses: vec![UseBinding {
                id: 7,
                module: Some(1),
                scope: String::new(),
                file: "a.ts".into(),
                path: "./peer".into(),
                alias: None,
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        assert_eq!(idx.uses_in_file("a.ts").len(), 1);
        assert_eq!(idx.uses_in_file("a.ts")[0].id, 7);
    }
}
