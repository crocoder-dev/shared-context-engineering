use tree_sitter::{Node, Parser};

pub(super) fn segments(source: &str) -> Option<Vec<Vec<String>>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(source, None)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }

    let mut commands = Vec::new();
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        if node.kind() == "command" {
            commands.push(argv(node, source)?);
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Some(commands);
            }
        }
    }
}

fn argv(command: Node<'_>, source: &str) -> Option<Vec<String>> {
    let name = command.child_by_field_name("name")?;
    let mut words = vec![decode(name, source)];
    let mut cursor = command.walk();
    words.extend(
        command
            .children_by_field_name("argument", &mut cursor)
            .map(|arg| decode(arg, source)),
    );

    if let Some(parent) = command
        .parent()
        .filter(|n| n.kind() == "redirected_statement")
    {
        let mut redirects = parent.walk();
        for redirect in parent.children_by_field_name("redirect", &mut redirects) {
            if redirect.kind() == "file_redirect" {
                let mut targets = redirect.walk();
                words.extend(
                    redirect
                        .children_by_field_name("destination", &mut targets)
                        .skip(1)
                        .map(|arg| decode(arg, source)),
                );
            }
        }
    }
    Some(words)
}

fn decode(node: Node<'_>, source: &str) -> String {
    let raw = &source[node.byte_range()];
    match shlex::split(raw) {
        Some(mut words) if words.len() == 1 => words.remove(0),
        _ => raw.to_owned(),
    }
}
