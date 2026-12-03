use tree_sitter::Node;

pub(crate) fn node_text<'a>(node: Node<'a>, src: &'a [u8]) -> &'a str {
    let start = node.start_byte();
    let end = node.end_byte().min(src.len());
    std::str::from_utf8(&src[start..end]).unwrap_or("")
}

pub(crate) fn start_line(node: Node<'_>) -> u32 {
    node.start_position().row as u32 + 1
}

pub(crate) fn start_col(node: Node<'_>) -> u32 {
    node.start_position().column as u32 + 1
}

pub(crate) fn end_line(node: Node<'_>) -> u32 {
    node.end_position().row as u32 + 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use tree_sitter::Parser;

    #[test]
    fn positions_are_one_based() {
        let mut p = Parser::new();
        p.set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .unwrap();
        let src = "function top() {\n  return 0;\n}\n";
        let tree = p.parse(src, None).unwrap();
        let mut cur = tree.root_node().walk();
        let func = tree
            .root_node()
            .named_children(&mut cur)
            .find(|n| n.kind() == "function_declaration")
            .unwrap();
        assert_eq!(start_line(func), 1);
        assert_eq!(start_col(func), 1);
        assert_eq!(end_line(func), 3);
        let tree2 = p.parse("  function indented() {}", None).unwrap();
        let mut cur2 = tree2.root_node().walk();
        let func2 = tree2
            .root_node()
            .named_children(&mut cur2)
            .find(|n| n.kind() == "function_declaration")
            .unwrap();
        assert!(start_col(func2) > 1);
    }
}
