use phantom_fractal_lang::{Extract, Item, ItemKind, Method, ModDecl, Visibility};
use tree_sitter::Node;

use super::detail::{end_line, node_text, start_line};

type DeclStack<'t> = Vec<(Node<'t>, String)>;

pub(crate) fn collect_declarations<'t>(root: Node<'t>, src: &[u8], _path: &str, out: &mut Extract) {
    let mut stack: DeclStack<'t> = vec![(root, String::new())];
    while let Some((node, scope)) = stack.pop() {
        visit_decl_node(node, src, &scope, out, &mut stack);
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
    if let Some(item) = item_from_node(node, src) {
        push_item(item, node, src, scope, out);
    } else if should_descend(node) {
        push_named_children(node, scope, stack);
    }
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
    const VAR: &[&str] = &["lexical_declaration", "variable_declaration"];
    if FUNCTION.contains(&kind) {
        return Some(ItemKind::Function);
    }
    if CLASS.contains(&kind) {
        return Some(ItemKind::Class);
    }
    if VAR.contains(&kind) {
        return Some(ItemKind::Var);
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
    out.items.push(Item {
        kind: seed.kind,
        name: seed.name.clone(),
        visibility: Visibility::Public,
        start_line: line,
        end_line: end_line(node),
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

fn collect_class_members(class: Node<'_>, src: &[u8], out: &mut Extract, owner: &str, scope: &str) {
    let Some(body) = class.child_by_field_name("body") else {
        return;
    };
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        if !is_class_member(member) {
            continue;
        }
        let name = member
            .child_by_field_name("name")
            .map(|n| node_text(n, src).to_owned())
            .unwrap_or_else(|| "ctor".to_owned());
        if member.kind() != "public_field_definition" {
            push_owned_method(member, name, owner, scope, src, out);
        }
    }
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
    out.methods.push(Method {
        owner: owner.to_owned(),
        owner_path: owner.to_owned(),
        trait_name: None,
        name,
        visibility: Visibility::Public,
        scope: scope.to_owned(),
        start_line: start_line(member),
        end_line: end_line(member),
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
}
