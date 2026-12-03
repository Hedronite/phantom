use phantom_fractal_lang::{Id, Link, LinkKind, LinkReason, Node, Reason, ResolveInput, UseBinding};

use super::context::TsIndex;

pub(crate) fn collect_import_links(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    out: &mut Vec<Link>,
) {
    for u in &input.uses {
        push_import_link(input, idx, u, out);
    }
}

fn push_import_link(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    u: &UseBinding,
    out: &mut Vec<Link>,
) {
    let Some(module) = u.module else {
        return;
    };
    let confidence = import_confidence(u);
    let target = resolve_import_target(input, idx, u);
    out.push(Link {
        kind: LinkKind::Import,
        source: Node::Module(module),
        target,
        confidence,
        reason: LinkReason::PathExact,
        ref_id: Some(u.id),
    });
}

fn import_confidence(u: &UseBinding) -> f64 {
    if u.path.contains('(') || u.path.contains("${") {
        return 0.0;
    }
    if u.glob {
        return 0.5;
    }
    1.0
}

fn resolve_import_target(input: &ResolveInput, idx: &TsIndex<'_>, u: &UseBinding) -> Node {
    if let Some(sym) = input
        .symbols
        .iter()
        .find(|s| s.file == u.path || s.name == u.path)
    {
        return Node::Symbol(sym.id);
    }
    if let Some(mod_id) = idx.module_for_file(&u.path) {
        return Node::Module(mod_id);
    }
    Node::Module(u.module.unwrap_or(0))
}
