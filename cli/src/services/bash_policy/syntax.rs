use std::rc::Rc;
use tree_sitter::{Node, Parser};

#[derive(Debug, PartialEq)]
pub(super) enum Statement {
    Command(Vec<String>),
    Local(Vec<Statement>),
    Define(String, Rc<Vec<Statement>>),
    Branch(Vec<Statement>, Vec<Statement>),
    Uncertain,
}

pub(super) fn program(source: &str) -> Option<Vec<Statement>> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(source, None)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    lower(root, source, 0)
}

fn lower(node: Node<'_>, source: &str, depth: usize) -> Option<Vec<Statement>> {
    use Statement::{Branch, Command, Define, Local, Uncertain};
    if depth > 128 {
        return None;
    }
    let kind = node.kind();
    if kind == "function_definition" {
        let name = decode(node.child_by_field_name("name")?, source);
        let body = lower(node.child_by_field_name("body")?, source, depth + 1)?;
        return Some(vec![Define(name, Rc::new(body))]);
    }
    let mut out = Vec::new();
    let mut yes = Vec::new();
    let mut no = Vec::new();
    let mut cursor = node.walk();
    for (index, child) in node.children(&mut cursor).enumerate() {
        if !child.is_named() {
            continue;
        }
        let statements = lower(child, source, depth + 1)?;
        if statements.is_empty() {
            continue;
        }
        if kind == "if_statement"
            && node.field_name_for_child(u32::try_from(index).ok()?) != Some("condition")
        {
            if matches!(child.kind(), "else_clause" | "elif_clause") {
                no.extend(statements);
            } else {
                yes.extend(statements);
            }
        } else if kind == "list"
            && child
                .prev_sibling()
                .is_some_and(|s| matches!(s.kind(), "&&" | "||"))
        {
            out.push(Branch(statements, vec![]));
        } else if kind == "pipeline" || child.next_sibling().is_some_and(|s| s.kind() == "&") {
            out.push(Local(statements));
        } else {
            out.extend(statements);
        }
    }
    match kind {
        "command" => out.push(Command(argv(node, source)?)),
        "subshell" | "command_substitution" | "process_substitution" => {
            return Some(vec![Local(out)])
        }
        "if_statement" => out.push(Branch(yes, no)),
        "case_statement"
        | "while_statement"
        | "for_statement"
        | "c_style_for_statement"
        | "elif_clause" => return Some(vec![Uncertain, Branch(out, vec![])]),
        _ => {}
    }
    Some(out)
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
