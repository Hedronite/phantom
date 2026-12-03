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
