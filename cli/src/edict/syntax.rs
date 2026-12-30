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
    if kind == "if_statement" {
        return lower_if(node, source, depth);
    }
    let mut out = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        let statements = lower(child, source, depth + 1)?;
        if statements.is_empty() {
            continue;
        }
        if kind == "list"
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
        "case_statement" | "while_statement" | "for_statement" | "c_style_for_statement" => {
            return Some(vec![Uncertain, Branch(out, vec![])])
        }
        _ => {}
    }
    Some(out)
}

fn lower_if(node: Node<'_>, source: &str, depth: usize) -> Option<Vec<Statement>> {
    let mut clauses = vec![node];
    let mut fallback = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "elif_clause" => clauses.push(child),
            "else_clause" => fallback = lower(child, source, depth + 1)?,
            _ => {}
        }
    }

    for clause in clauses.into_iter().rev() {
        let mut condition = Vec::new();
        let mut body = Vec::new();
        let mut after_then = false;
        let mut cursor = clause.walk();
        for child in clause.children(&mut cursor) {
            match child.kind() {
                "then" => after_then = true,
                "elif_clause" | "else_clause" => break,
                _ if child.is_named() => {
                    let statements = lower(child, source, depth + 1)?;
                    if after_then {
                        body.extend(statements);
                    } else {
                        condition.extend(statements);
                    }
                }
                _ => {}
            }
        }
        if !after_then {
            return None;
        }
        condition.push(Statement::Branch(body, fallback));
        fallback = condition;
    }
    Some(fallback)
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
