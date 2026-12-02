//! Generic type parameters shadow package types (W17 P1).

use phantom_fractal_lang::{
    CallRef, Id, Reason, RefKind, ResolveInput, Resolver, Symbol, SymbolKind,
};
use phantom_fractal_lang_go::GoResolver;

fn module(id: Id) -> phantom_fractal_lang::Module {
    phantom_fractal_lang::Module {
        id,
        target: 1,
        parent: None,
        path: "example.com/shapes".to_owned(),
        file: String::new(),
        scope: String::new(),
    }
}

fn sym(id: Id, kind: SymbolKind, name: &str, sig: Option<&str>) -> Symbol {
    Symbol {
        id,
        kind,
        name: name.to_owned(),
        owner: None,
        owner_path: None,
        trait_name: None,
        scope: String::new(),
        module: Some(1),
        file: "shapes/shapes.go".to_owned(),
        signature: sig.map(str::to_owned),
    }
}

fn method(id: Id, owner: &str, name: &str, sig: &str) -> Symbol {
    Symbol {
        id,
        kind: SymbolKind::Method,
        name: name.to_owned(),
        owner: Some(owner.to_owned()),
        owner_path: Some(owner.to_owned()),
        trait_name: None,
        scope: String::new(),
        module: Some(1),
        file: "shapes/shapes.go".to_owned(),
        signature: Some(sig.to_owned()),
    }
}

#[test]
fn case_a_generic_constraint_dispatches_via_shape_not_struct_t() {
    let g = 10;
    let t_struct = 11;
    let t_area = 12;
    let shape = 13;
    let shape_area = 14;
    let inp = ResolveInput {
        targets: vec![],
        modules: vec![module(1)],
        symbols: vec![
            sym(
                g,
                SymbolKind::Function,
                "G",
                Some("func G[T Shape](x T) int"),
            ),
            sym(t_struct, SymbolKind::Struct, "T", None),
            method(t_area, "T", "Area", "func (T) Area() int"),
            sym(shape, SymbolKind::Interface, "Shape", None),
            method(shape_area, "Shape", "Area", "func (Shape) Area() int"),
        ],
        uses: vec![],
        refs: vec![CallRef {
            id: 20,
            from: Some(g),
            module: Some(1),
            scope: String::new(),
            file: "shapes/shapes.go".to_owned(),
            kind: RefKind::MethodCall,
            text: "Area".to_owned(),
            receiver: Some("x".to_owned()),
            receiver_type: Some("type:T".to_owned()),
            shadowed: false,
        }],
        deps: vec![],
    };
    let (edges, counts) = GoResolver::new().resolve(&inp);
    assert_eq!(counts.edges, 1);
    let edge = &edges[0];
    assert_eq!(edge.target, shape_area);
    assert_eq!(edge.reason, Reason::InterfaceMethod);
    assert_ne!(edge.target, t_area);
}

#[test]
fn case_b_any_constraint_shadows_package_t_without_typed_method() {
    let h = 10;
    let t_struct = 11;
    let t_area = 12;
    let inp = ResolveInput {
        targets: vec![],
        modules: vec![module(1)],
        symbols: vec![
            sym(h, SymbolKind::Function, "H", Some("func H[T any](x T)")),
            sym(t_struct, SymbolKind::Struct, "T", None),
            method(t_area, "T", "Area", "func (T) Area() int"),
        ],
        uses: vec![],
        refs: vec![CallRef {
            id: 20,
            from: Some(h),
            module: Some(1),
            scope: String::new(),
            file: "shapes/shapes.go".to_owned(),
            kind: RefKind::MethodCall,
            text: "Area".to_owned(),
            receiver: Some("x".to_owned()),
            receiver_type: Some("type:T".to_owned()),
            shadowed: false,
        }],
        deps: vec![],
    };
    let (edges, counts) = GoResolver::new().resolve(&inp);
    assert!(edges.is_empty());
    assert!(counts.method_calls >= 1);
}

#[test]
fn case_c_generic_receiver_method_shadows_package_t() {
    let m = 10;
    let box_id = 11;
    let t_struct = 12;
    let t_area = 13;
    let inp = ResolveInput {
        targets: vec![],
        modules: vec![module(1)],
        symbols: vec![
            sym(box_id, SymbolKind::Struct, "Box", None),
            method(m, "Box", "M", "func (b Box[T]) M(x T)"),
            sym(t_struct, SymbolKind::Struct, "T", None),
            method(t_area, "T", "Area", "func (T) Area() int"),
        ],
        uses: vec![],
        refs: vec![CallRef {
            id: 20,
            from: Some(m),
            module: Some(1),
            scope: String::new(),
            file: "shapes/shapes.go".to_owned(),
            kind: RefKind::MethodCall,
            text: "Area".to_owned(),
            receiver: Some("x".to_owned()),
            receiver_type: Some("type:T".to_owned()),
            shadowed: false,
        }],
        deps: vec![],
    };
    let (edges, counts) = GoResolver::new().resolve(&inp);
    assert!(edges.is_empty());
    assert!(counts.method_calls >= 1);
}

#[test]
fn non_generic_use_still_resolves_package_t_at_typed_method() {
    let u = 10;
    let t_struct = 11;
    let t_area = 12;
    let inp = ResolveInput {
        targets: vec![],
        modules: vec![module(1)],
        symbols: vec![
            sym(u, SymbolKind::Function, "Use", Some("func Use(x T) int")),
            sym(t_struct, SymbolKind::Struct, "T", None),
            method(t_area, "T", "Area", "func (T) Area() int"),
        ],
        uses: vec![],
        refs: vec![CallRef {
            id: 20,
            from: Some(u),
            module: Some(1),
            scope: String::new(),
            file: "shapes/shapes.go".to_owned(),
            kind: RefKind::MethodCall,
            text: "Area".to_owned(),
            receiver: Some("x".to_owned()),
            receiver_type: Some("type:T".to_owned()),
            shadowed: false,
        }],
        deps: vec![],
    };
    let (edges, _) = GoResolver::new().resolve(&inp);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].target, t_area);
    assert_eq!(edges[0].reason, Reason::TypedMethod);
    assert!((edges[0].confidence - 1.0).abs() < 1e-9);
}

#[test]
fn comparable_constraint_shadows_without_resolving_package_t() {
    let h = 10;
    let t_struct = 11;
    let t_area = 12;
    let inp = ResolveInput {
        targets: vec![],
        modules: vec![module(1)],
        symbols: vec![
            sym(
                h,
                SymbolKind::Function,
                "H",
                Some("func H[T comparable](x T)"),
            ),
            sym(t_struct, SymbolKind::Struct, "T", None),
            method(t_area, "T", "Area", "func (T) Area() int"),
        ],
        uses: vec![],
        refs: vec![CallRef {
            id: 20,
            from: Some(h),
            module: Some(1),
            scope: String::new(),
            file: "shapes/shapes.go".to_owned(),
            kind: RefKind::MethodCall,
            text: "Area".to_owned(),
            receiver: Some("x".to_owned()),
            receiver_type: Some("type:T".to_owned()),
            shadowed: false,
        }],
        deps: vec![],
    };
    let (edges, counts) = GoResolver::new().resolve(&inp);
    assert!(edges.is_empty());
    assert!(counts.method_calls >= 1);
}
