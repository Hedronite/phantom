use phantom_fractal_lang::{Extract, Item, ItemKind, Method, ModDecl, Visibility, span_bytes};
use tree_sitter::Node;

use super::detail::{callable_value_node, end_line, node_text, start_line};

type DeclStack<'t> = Vec<(Node<'t>, String)>;

pub(crate) fn collect_declarations<'t>(root: Node<'t>, src: &[u8], _path: &str, out: &mut Extract) {
    let mut stack: DeclStack<'t> = vec![(root, String::new())];
    while let Some((node, scope)) = stack.pop() {
        visit_decl_node(node, src, &scope, out, &mut stack);
    }
}

fn visit_variable_declarator_decl<'t>(
    node: Node<'t>,
    src: &[u8],
    scope: &str,
    out: &mut Extract,
    stack: &mut DeclStack<'t>,
) {
    try_emit_identifier_declarator(node, src, scope, out);
    push_named_children(node, scope, stack);
}

fn visit_item_or_descend<'t>(
    node: Node<'t>,
    src: &[u8],
    scope: &str,
    out: &mut Extract,
    stack: &mut DeclStack<'t>,
) {
    if let Some(item) = item_from_node(node, src) {
        push_item(item, node, src, scope, out);
    } else if should_descend(node) {
        push_named_children(node, scope, stack);
    }
}

fn visit_decl_node<'t>(
    node: Node<'t>,
    src: &[u8],
    scope: &str,
    out: &mut Extract,
    stack: &mut DeclStack<'t>,
) {
    record_namespace(node, src, scope, out);
    if let Some(next_scope) = namespace_child_scope(node, src, scope) {
        push_namespace_children(node, &next_scope, stack);
        return;
    }
    if node.kind() == "variable_declarator" {
        visit_variable_declarator_decl(node, src, scope, out, stack);
        return;
    }
    if node.kind() == "export_statement" {
        try_emit_export_default_declaration(node, src, scope, out);
    }
    visit_item_or_descend(node, src, scope, out, stack);
}

fn record_namespace(node: Node<'_>, src: &[u8], scope: &str, out: &mut Extract) {
    if !is_namespace_node(node) {
        return;
    }
    let Some(name_node) = node.child_by_field_name("name") else {
        return;
    };
    let name = node_text(name_node, src).trim().to_owned();
    if name.is_empty() {
        return;
    }
    let inline = node.child_by_field_name("body").is_some();
    out.mod_decls.push(ModDecl {
        name,
        scope: scope.to_owned(),
        inline,
        path: None,
        line: start_line(node),
        cfg_test: false,
    });
}

fn is_namespace_node(node: Node<'_>) -> bool {
    matches!(node.kind(), "internal_module" | "module")
}

fn namespace_child_scope(node: Node<'_>, src: &[u8], scope: &str) -> Option<String> {
    if !is_namespace_node(node) {
        return None;
    }
    let name_node = node.child_by_field_name("name")?;
    let name = node_text(name_node, src).trim();
    if name.is_empty() {
        return None;
    }
    Some(join_scope(scope, name))
}

fn push_namespace_children<'t>(node: Node<'t>, scope: &str, stack: &mut DeclStack<'t>) {
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };
    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        stack.push((child, scope.to_owned()));
    }
}

fn push_named_children<'t>(node: Node<'t>, scope: &str, stack: &mut DeclStack<'t>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        stack.push((child, scope.to_owned()));
    }
}

fn should_descend(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "program"
            | "statement_block"
            | "export_statement"
            | "export_declaration"
            | "ambient_declaration"
            | "class_body"
            | "lexical_declaration"
            | "variable_declaration"
    )
}

struct ItemSeed {
    kind: ItemKind,
    name: String,
}

fn item_from_node(node: Node<'_>, src: &[u8]) -> Option<ItemSeed> {
    let kind = item_kind_for(node.kind())?;
    let name = decl_name(node, src).unwrap_or_else(|| "default".to_owned());
    Some(ItemSeed { kind, name })
}

fn item_kind_for(kind: &str) -> Option<ItemKind> {
    const FUNCTION: &[&str] = &[
        "function_declaration",
        "generator_function_declaration",
        "function_signature",
    ];
    const CLASS: &[&str] = &["class_declaration", "abstract_class_declaration"];
    if FUNCTION.contains(&kind) {
        return Some(ItemKind::Function);
    }
    if CLASS.contains(&kind) {
        return Some(ItemKind::Class);
    }
    single_item_kind(kind)
}

fn single_item_kind(kind: &str) -> Option<ItemKind> {
    match kind {
        "interface_declaration" => Some(ItemKind::Interface),
        "type_alias_declaration" => Some(ItemKind::TypeAlias),
        "enum_declaration" => Some(ItemKind::Enum),
        _ => None,
    }
}

fn push_item(seed: ItemSeed, node: Node<'_>, src: &[u8], scope: &str, out: &mut Extract) {
    let line = start_line(node);
    let (start_byte, end_byte) = span_bytes(src, node.start_byte(), node.end_byte());
    out.items.push(Item {
        kind: seed.kind,
        name: seed.name.clone(),
        visibility: Visibility::Public,
        start_line: line,
        end_line: end_line(node),
        start_byte,
        end_byte,
        signature: node_text(node, src).chars().take(240).collect(),
        doc_summary: None,
        is_test: false,
    });
    out.item_scopes.push(scope.to_owned());
    out.item_owners.push(None);
    if seed.kind == ItemKind::Class {
        collect_class_members(node, src, out, &seed.name, scope);
    } else if seed.kind == ItemKind::Interface {
        collect_interface_members(node, src, out, &seed.name, scope);
    }
}

fn collect_interface_members(
    iface: Node<'_>,
    src: &[u8],
    out: &mut Extract,
    owner: &str,
    scope: &str,
) {
    let Some(body) = iface.child_by_field_name("body") else {
        return;
    };
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        match member.kind() {
            "method_signature" => {
                push_interface_method(member, src, out, owner, scope);
            }
            "property_signature" if member_has_callable_type(member) => {
                push_interface_method(member, src, out, owner, scope);
            }
            _ => {}
        }
    }
}

fn push_interface_method(
    member: Node<'_>,
    src: &[u8],
    out: &mut Extract,
    owner: &str,
    scope: &str,
) {
    let Some(name_node) = member.child_by_field_name("name") else {
        return;
    };
    let name = node_text(name_node, src).to_owned();
    push_owned_method(member, name, owner, scope, src, out);
}

fn member_has_callable_type(member: Node<'_>) -> bool {
    if matches!(member.kind(), "call_signature" | "method_signature") {
        return true;
    }
    let mut cursor = member.walk();
    for child in member.named_children(&mut cursor) {
        if member_has_callable_type(child) {
            return true;
        }
    }
    false
}

fn class_body_node(class: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = class.walk();
    class
        .named_children(&mut cursor)
        .find(|child| child.kind() == "class_body")
}

fn collect_class_members(class: Node<'_>, src: &[u8], out: &mut Extract, owner: &str, scope: &str) {
    let Some(body) = class_body_node(class) else {
        return;
    };
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        if !is_class_member(member) {
            continue;
        }
        if member.kind() == "public_field_definition" {
            try_emit_field_callable(member, owner, scope, src, out);
            continue;
        }
        let name = member
            .child_by_field_name("name")
            .map(|n| node_text(n, src).to_owned())
            .unwrap_or_else(|| "ctor".to_owned());
        push_owned_method(member, name, owner, scope, src, out);
    }
}

fn is_identifier_binding(node: Node<'_>) -> bool {
    node.kind() == "identifier"
}

fn field_identifier_name(member: Node<'_>, src: &[u8]) -> Option<String> {
    let name = member.child_by_field_name("name")?;
    if !matches!(
        name.kind(),
        "property_identifier" | "private_property_identifier"
    ) {
        return None;
    }
    let text = node_text(name, src).trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn try_emit_export_default_declaration(
    export: Node<'_>,
    src: &[u8],
    scope: &str,
    out: &mut Extract,
) {
    let mut cursor = export.walk();
    for child in export.named_children(&mut cursor) {
        match child.kind() {
            "function_expression" | "generator_function" => {
                let name = decl_name(child, src).unwrap_or_else(|| "default".to_owned());
                push_callable_function(child, name, scope, src, out);
            }
            "class" => {
                let seed = ItemSeed {
                    kind: ItemKind::Class,
                    name: "default".to_owned(),
                };
                push_item(seed, child, src, scope, out);
                collect_class_members(child, src, out, "default", scope);
            }
            _ => {}
        }
    }
}

fn try_emit_identifier_declarator(
    declarator: Node<'_>,
    src: &[u8],
    scope: &str,
    out: &mut Extract,
) {
    let Some(name_node) = declarator.child_by_field_name("name") else {
        return;
    };
    if !is_identifier_binding(name_node) {
        return;
    }
    let Some(value) = declarator.child_by_field_name("value") else {
        return;
    };
    let name = node_text(name_node, src).to_owned();
    if let Some(callable) = callable_value_node(value) {
        push_callable_function(callable, name, scope, src, out);
        return;
    }
    let line = start_line(declarator);
    let (start_byte, end_byte) = span_bytes(src, declarator.start_byte(), declarator.end_byte());
    out.items.push(Item {
        kind: ItemKind::Var,
        name,
        visibility: Visibility::Public,
        start_line: line,
        end_line: end_line(declarator),
        start_byte,
        end_byte,
        signature: node_text(declarator, src).chars().take(240).collect(),
        doc_summary: None,
        is_test: false,
    });
    out.item_scopes.push(scope.to_owned());
    out.item_owners.push(None);
}

fn try_emit_field_callable(
    member: Node<'_>,
    owner: &str,
    scope: &str,
    src: &[u8],
    out: &mut Extract,
) {
    let Some(name) = field_identifier_name(member, src) else {
        return;
    };
    let Some(value) = member.child_by_field_name("value") else {
        return;
    };
    let Some(callable) = callable_value_node(value) else {
        return;
    };
    push_owned_callable(callable, name, owner, scope, src, out);
}

fn push_callable_function(
    callable: Node<'_>,
    name: String,
    scope: &str,
    src: &[u8],
    out: &mut Extract,
) {
    let line = start_line(callable);
    let (start_byte, end_byte) = span_bytes(src, callable.start_byte(), callable.end_byte());
    out.items.push(Item {
        kind: ItemKind::Function,
        name: name.clone(),
        visibility: Visibility::Public,
        start_line: line,
        end_line: end_line(callable),
        start_byte,
        end_byte,
        signature: node_text(callable, src).chars().take(240).collect(),
        doc_summary: None,
        is_test: false,
    });
    out.item_scopes.push(scope.to_owned());
    out.item_owners.push(None);
}

fn push_owned_callable(
    callable: Node<'_>,
    name: String,
    owner: &str,
    scope: &str,
    src: &[u8],
    out: &mut Extract,
) {
    let line = start_line(callable);
    let (start_byte, end_byte) = span_bytes(src, callable.start_byte(), callable.end_byte());
    out.methods.push(Method {
        owner: owner.to_owned(),
        owner_path: owner.to_owned(),
        trait_name: None,
        name,
        visibility: Visibility::Public,
        scope: scope.to_owned(),
        start_line: line,
        end_line: end_line(callable),
        start_byte,
        end_byte,
        signature: node_text(callable, src).chars().take(240).collect(),
        doc_summary: None,
        is_test: false,
    });
}

fn is_class_member(member: Node<'_>) -> bool {
    matches!(
        member.kind(),
        "method_definition" | "public_field_definition" | "method_signature"
    )
}

fn push_owned_method(
    member: Node<'_>,
    name: String,
    owner: &str,
    scope: &str,
    src: &[u8],
    out: &mut Extract,
) {
    let (start_byte, end_byte) = span_bytes(src, member.start_byte(), member.end_byte());
    out.methods.push(Method {
        owner: owner.to_owned(),
        owner_path: owner.to_owned(),
        trait_name: None,
        name,
        visibility: Visibility::Public,
        scope: scope.to_owned(),
        start_line: start_line(member),
        end_line: end_line(member),
        start_byte,
        end_byte,
        signature: node_text(member, src).chars().take(240).collect(),
        doc_summary: None,
        is_test: false,
    });
}

fn decl_name(node: Node<'_>, src: &[u8]) -> Option<String> {
    let name = node.child_by_field_name("name")?;
    let text = node_text(name, src).trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn join_scope(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}::{name}")
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "intentional invariant panics whose expect messages document the reason"
    )]
    use crate::extract::TsLanguage;
    use phantom_fractal_lang::{ItemKind, Language};

    #[test]
    fn luminosi_registry_interface_methods() {
        let path = "/Users/abdul-qadir/Projects/luminosi-ts/packages/core/src/registry.ts";
        if !std::path::Path::new(path).exists() {
            return;
        }
        let src = std::fs::read_to_string(path).expect("registry.ts");
        let lang = TsLanguage::new();
        let out = lang.extract_path(path, &src).unwrap();
        for name in ["register", "get", "list"] {
            assert!(
                out.methods
                    .iter()
                    .any(|m| m.owner == "Registry" && m.name == name),
                "missing Registry::{name}"
            );
        }
    }

    #[test]
    fn interface_property_call_signatures_are_methods() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "interface Handlers { onClick(): void; label: string; }",
            )
            .unwrap();
        assert_eq!(out.methods.len(), 1);
        assert_eq!(out.methods[0].name, "onClick");
        assert!(!out.items.iter().any(|i| i.name == "onClick"));
    }

    #[test]
    fn interface_callable_property_signature_emits_method() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "api.ts",
                "export interface Api { run(): void; invoke: { (): void }; tag: string; }",
            )
            .unwrap();
        assert_eq!(
            out.methods.len(),
            2,
            "property_signature arm must emit invoke: {:?}",
            out.methods
        );
        assert!(
            out.methods
                .iter()
                .any(|m| m.name == "run" && m.owner == "Api")
        );
        assert!(
            out.methods
                .iter()
                .any(|m| m.name == "invoke" && m.owner == "Api")
        );
        assert!(!out.items.iter().any(|i| i.name == "invoke"));
    }

    #[test]
    fn class_constructor_is_owned_method() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "errors.ts",
                "export class ComplexityError { constructor() {} }",
            )
            .unwrap();
        assert!(
            out.methods
                .iter()
                .any(|m| m.owner == "ComplexityError" && m.name == "constructor")
        );
    }

    #[test]
    fn interface_plain_property_is_not_method() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "interface I { tag: string; run(): void; }")
            .unwrap();
        assert_eq!(out.methods.len(), 1);
        assert_eq!(out.methods[0].name, "run");
    }

    #[test]
    fn interface_method_signatures_are_methods_with_owner() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "registry.ts",
                "export interface Registry { register(): void; step(): void; }",
            )
            .unwrap();
        assert_eq!(out.methods.len(), 2);
        assert!(out.methods.iter().all(|m| m.owner == "Registry"));
        assert!(out.methods.iter().any(|m| m.name == "register"));
        assert!(out.methods.iter().any(|m| m.name == "step"));
        assert!(
            !out.items
                .iter()
                .any(|i| i.name == "register" || i.name == "step")
        );
    }

    #[test]
    fn namespace_records_mod_decl_and_nested_items() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "declare module Pack { export class Box { leap() {} } }",
            )
            .unwrap();
        assert!(out.mod_decls.iter().any(|m| m.name == "Pack"));
        assert!(
            out.items
                .iter()
                .any(|i| i.kind == ItemKind::Class && i.name == "Box")
        );
        assert!(
            out.methods
                .iter()
                .any(|m| m.owner == "Box" && m.name == "leap")
        );
    }

    #[test]
    fn nested_module_scopes_use_join_scope() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "declare module A { declare module B { export function f() {} } }",
            )
            .unwrap();
        let inner = out.mod_decls.iter().find(|m| m.name == "B").unwrap();
        assert_eq!(inner.scope, "A");
    }

    #[test]
    fn class_extracts_only_method_member() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "export class Solo { run() {} }")
            .unwrap();
        assert_eq!(out.methods.iter().filter(|m| m.name == "run").count(), 1);
        assert_eq!(out.methods[0].owner, "Solo");
        assert!(!out.items.iter().any(|i| i.name == "run"));
    }

    #[test]
    fn join_scope_formats_nested_name() {
        assert_eq!(super::join_scope("A", "B"), "A::B");
        assert_eq!(super::join_scope("", "Root"), "Root");
    }

    #[test]
    fn iife_does_not_record_class_inside_expression_statement() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "(() => { class Hidden {} })();
",
            )
            .unwrap();
        assert!(!out.items.iter().any(|i| i.name == "Hidden"));
    }

    #[test]
    fn namespace_declaration_records_mod_decl() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path(
                "a.ts",
                "declare module Pack { export function g() {} }
",
            )
            .unwrap();
        assert!(out.mod_decls.iter().any(|m| m.name == "Pack"));
        assert!(out.items.iter().any(|i| i.name == "g"));
    }

    #[test]
    fn w19_destructuring_declarator_does_not_emit_callable_item() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "const {a} = () => mark();")
            .unwrap();
        assert!(!out.items.iter().any(|i| i.kind == ItemKind::Function));
    }

    #[test]
    fn w19_export_default_class_emits_default_item() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "export default class { method() {} }")
            .unwrap();
        assert!(
            out.items
                .iter()
                .any(|i| i.name == "default" && i.kind == ItemKind::Class)
        );
    }

    #[test]
    fn w19_export_default_class_field_arrow_emits_method() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "export default class { hop = () => mark(); }")
            .unwrap();
        assert!(
            out.methods
                .iter()
                .any(|m| m.owner == "default" && m.name == "hop"),
            "methods: {:?}",
            out.methods
        );
    }

    #[test]
    fn w19_export_default_class_finds_class_body_after_accessor() {
        let lang = TsLanguage::new();
        let src = "export default class { get token() { return 1; } hop = () => mark(); }";
        let out = lang.extract_path("a.ts", src).unwrap();
        assert!(
            out.methods
                .iter()
                .any(|m| m.owner == "default" && m.name == "hop"),
            "methods: {:?}",
            out.methods
        );
    }

    #[test]
    fn w19_class_body_node_uses_named_class_body_child() {
        use tree_sitter::Parser;

        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .unwrap();
        fn find_class(node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
            if matches!(node.kind(), "class" | "class_declaration") {
                return Some(node);
            }
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if let Some(found) = find_class(child) {
                    return Some(found);
                }
            }
            None
        }

        for src in [
            b"export default class { hop = () => mark(); }" as &[u8],
            b"class C { hop = () => mark(); }",
        ] {
            let tree = parser.parse(src, None).unwrap();
            let class = find_class(tree.root_node()).expect("class node");
            let mut c = class.walk();
            let mut has_class_body = false;
            for child in class.named_children(&mut c) {
                if child.kind() == "class_body" {
                    has_class_body = true;
                    break;
                }
            }
            assert!(
                has_class_body,
                "expected class_body child for {:?}",
                std::str::from_utf8(src).unwrap()
            );
        }
    }

    #[test]
    fn w19_placement_fixture_emits_callable_symbols() {
        let lang = TsLanguage::new();
        let src = include_str!("../../../../fixtures/ts-placement/src/placement.ts");
        let out = lang.extract_path("src/placement.ts", src).unwrap();
        let names: Vec<_> = out
            .items
            .iter()
            .map(|i| format!("{:?}:{}", i.kind, i.name))
            .collect();
        assert!(
            names.iter().any(|n| n.contains("oneLine")),
            "items: {names:?}"
        );
        assert!(out.items.iter().any(|i| i.name == "oneLine"));
        assert!(out.items.iter().any(|i| i.name == "genStar"));
        assert!(
            out.items
                .iter()
                .any(|i| i.name == "default" && i.kind == ItemKind::Function),
            "items: {names:?}"
        );
        assert!(
            out.methods
                .iter()
                .any(|m| m.owner == "Holder" && m.name == "run")
        );
        assert!(
            out.methods
                .iter()
                .any(|m| m.owner == "Holder" && m.name.contains("priv"))
        );
        for r in out.refs.iter().filter(|r| r.text == "mark") {
            assert!(
                r.from.is_some(),
                "unplaced mark at line {} items={:?} methods={:?}",
                r.line,
                out.items
                    .iter()
                    .map(|i| (&i.name, i.start_line))
                    .collect::<Vec<_>>(),
                out.methods
                    .iter()
                    .map(|m| (&m.name, m.owner.clone(), m.start_line))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn export_statement_unpacks_interface() {
        let lang = TsLanguage::new();
        let out = lang
            .extract_path("a.ts", "export interface Row { id: string }")
            .unwrap();
        assert!(
            out.items
                .iter()
                .any(|i| i.kind == ItemKind::Interface && i.name == "Row")
        );
    }

    fn items_of(src: &str) -> Vec<(ItemKind, String, u32)> {
        let out = TsLanguage::new().extract_path("a.ts", src).unwrap();
        out.items
            .iter()
            .map(|i| (i.kind, i.name.clone(), i.start_line))
            .collect()
    }

    fn has_item(items: &[(ItemKind, String, u32)], kind: ItemKind, name: &str, line: u32) -> bool {
        items
            .iter()
            .any(|(k, n, l)| *k == kind && n == name && *l == line)
    }

    #[test]
    fn const_arrow_is_function_at_its_line() {
        let src = "import x from './x';\n\nexport const mergeHeaders = (a: string) => {\n  return a;\n};\n";
        let items = items_of(src);
        assert!(
            has_item(&items, ItemKind::Function, "mergeHeaders", 3),
            "{items:?}"
        );
        assert!(!items.iter().any(|(_, n, _)| n == "default"), "{items:?}");
    }

    #[test]
    fn typed_async_const_arrow_is_function() {
        let src = "type FnType = (a: string, b: string) => Promise<boolean>;\n\
                   export const timingSafeEqual: FnType = async (\n  a,\n  b,\n) => a === b;\n";
        let items = items_of(src);
        assert!(
            has_item(&items, ItemKind::Function, "timingSafeEqual", 2),
            "{items:?}"
        );
    }

    #[test]
    fn const_literal_is_var_at_its_line() {
        let items = items_of("\nexport const SUBSCRIPTION_ID = \"abc\";\n");
        assert!(
            has_item(&items, ItemKind::Var, "SUBSCRIPTION_ID", 2),
            "{items:?}"
        );
    }

    #[test]
    fn destructuring_declarations_emit_no_item() {
        let items = items_of("const { a, b } = obj;\nlet [c, d] = pair;\nvar { e } = obj;\n");
        assert!(items.is_empty(), "{items:?}");
    }

    #[test]
    fn every_declarator_of_one_declaration_is_an_item() {
        let items = items_of("const a = () => 1, b = 2;\nvar c = function () {}, d;\nlet e = 3;\n");
        assert!(has_item(&items, ItemKind::Function, "a", 1), "{items:?}");
        assert!(has_item(&items, ItemKind::Var, "b", 1), "{items:?}");
        assert!(has_item(&items, ItemKind::Function, "c", 2), "{items:?}");
        assert!(has_item(&items, ItemKind::Var, "e", 3), "{items:?}");
        assert!(
            !items.iter().any(|(_, n, _)| n == "d"),
            "no value, no item: {items:?}"
        );
    }

    #[test]
    fn wrapped_arrows_are_functions() {
        let src = "export const f = ((x: number) => x) as Fn;\n\
                   export const g = ((x: number) => x) satisfies Fn;\n\
                   export const h = <Fn>((x: number) => x);\n\
                   export const k = (function* () {}) as Gen;\n\
                   export const n = (1) as number;\n";
        let items = items_of(src);
        assert!(has_item(&items, ItemKind::Function, "f", 1), "{items:?}");
        assert!(has_item(&items, ItemKind::Function, "g", 2), "{items:?}");
        assert!(has_item(&items, ItemKind::Function, "h", 3), "{items:?}");
        assert!(has_item(&items, ItemKind::Function, "k", 4), "{items:?}");
        assert!(has_item(&items, ItemKind::Var, "n", 5), "{items:?}");
    }

    #[test]
    fn wrapped_class_field_arrow_is_method() {
        let out = TsLanguage::new()
            .extract_path("a.ts", "class Box { run = ((x: number) => x) as Fn; }")
            .unwrap();
        assert!(
            out.methods
                .iter()
                .any(|m| m.owner == "Box" && m.name == "run"),
            "{:?}",
            out.methods
        );
    }

    #[test]
    fn interface_member_and_const_arrow_of_one_name_both_extract() {
        let src = "export interface RetryMarker {\n  isRetryMarker: true;\n}\n\n\
                   export const isRetryMarker = (v: unknown): v is RetryMarker => v !== null;\n";
        let out = TsLanguage::new().extract_path("a.ts", src).unwrap();
        let items: Vec<_> = out
            .items
            .iter()
            .map(|i| (i.kind, i.name.clone(), i.start_line))
            .collect();
        assert!(
            has_item(&items, ItemKind::Interface, "RetryMarker", 1),
            "{items:?}"
        );
        assert!(
            has_item(&items, ItemKind::Function, "isRetryMarker", 5),
            "{items:?}"
        );
        assert_eq!(
            items
                .iter()
                .filter(|(_, n, _)| n == "isRetryMarker")
                .count(),
            1,
            "{items:?}"
        );
        assert!(out.methods.is_empty(), "a plain property is no method");
    }
}
