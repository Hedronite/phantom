//! Property-layer gate: generic shadowing stays honest on sampled signatures.

use phantom_fractal_lang::{CallRef, Id, RefKind, ResolveInput, Resolver, SymbolKind};
use phantom_fractal_lang_go::GoResolver;

fn module(id: Id) -> phantom_fractal_lang::Module {
    phantom_fractal_lang::Module {
        id,
        target: 1,
        parent: None,
        path: "example.com/p".to_owned(),
        file: String::new(),
        scope: String::new(),
    }
}

#[test]
fn property_package_type_shadowed_when_generic_fn_names_t() {
    for constraint in ["any", "comparable"] {
        let g = 10;
        let t = 11;
        let area = 12;
        let sig = format!("func G[T {constraint}](x T) int");
        let inp = ResolveInput {
            targets: vec![],
            modules: vec![module(1)],
            symbols: vec![
                phantom_fractal_lang::Symbol {
                    id: g,
                    kind: SymbolKind::Function,
                    name: "G".to_owned(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "p/p.go".to_owned(),
                    signature: Some(sig),
                },
                phantom_fractal_lang::Symbol {
                    id: t,
                    kind: SymbolKind::Struct,
                    name: "T".to_owned(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "p/p.go".to_owned(),
                    signature: None,
                },
                phantom_fractal_lang::Symbol {
                    id: area,
                    kind: SymbolKind::Method,
                    name: "Area".to_owned(),
                    owner: Some("T".to_owned()),
                    owner_path: Some("T".to_owned()),
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "p/p.go".to_owned(),
                    signature: Some("func (T) Area() int".to_owned()),
                },
            ],
            uses: vec![],
            refs: vec![CallRef {
                id: 20,
                from: Some(g),
                module: Some(1),
                scope: String::new(),
                file: "p/p.go".to_owned(),
                kind: RefKind::MethodCall,
                text: "Area".to_owned(),
                receiver: Some("x".to_owned()),
                receiver_type: Some("type:T".to_owned()),
                shadowed: false,
            }],
            deps: vec![],
        };
        let (edges, _) = GoResolver::new().resolve(&inp);
        assert!(edges.is_empty(), "constraint {constraint}");
    }
}
