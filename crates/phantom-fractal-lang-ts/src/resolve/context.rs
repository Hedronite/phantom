use std::collections::HashMap;

use phantom_fractal_lang::{Id, Module, ResolveInput, Symbol, SymbolKind, UseBinding};

pub(crate) struct TsIndex<'a> {
    modules_by_file: HashMap<&'a str, Id>,
    callable_by_mod: HashMap<(Id, &'a str), Vec<&'a Symbol>>,
    methods_by_mod: HashMap<(Id, &'a str), Vec<&'a Symbol>>,
    _uses_by_file: HashMap<&'a str, Vec<&'a UseBinding>>,
    _symbols: &'a [Symbol],
}

impl<'a> TsIndex<'a> {
    pub fn build(input: &'a ResolveInput) -> Self {
        let mut modules_by_file = HashMap::new();
        for m in &input.modules {
            if !m.file.is_empty() {
                modules_by_file.insert(m.file.as_str(), m.id);
            }
        }
        let mut callable_by_mod: HashMap<(Id, &str), Vec<&Symbol>> = HashMap::new();
        let mut methods_by_mod: HashMap<(Id, &str), Vec<&Symbol>> = HashMap::new();
        for sym in &input.symbols {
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
        let mut _uses_by_file: HashMap<&str, Vec<&UseBinding>> = HashMap::new();
        for u in &input.uses {
            _uses_by_file.entry(u.file.as_str()).or_default().push(u);
        }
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
}
