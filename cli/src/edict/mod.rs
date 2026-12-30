use ascent::{aggregators::min, ascent};
use std::cmp::Reverse;
use std::path::Path;

mod scripts;
mod syntax;
mod wrappers;

const SHELL_BINARIES: &[&str] = &["sh", "bash"];

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PolicySource {
    Custom,
    Preset,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicyMatch {
    pub id: String,
    pub message: String,
    pub argv_prefix: Vec<String>,
    pub satisfied_by: Vec<Vec<String>>,
    pub source: PolicySource,
    pub order: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PolicyEvaluation {
    Allowed {
        normalized_argv: Option<Vec<String>>,
    },
    Blocked {
        normalized_argv: Vec<String>,
        policy: PolicyMatch,
    },
}

pub struct Report {
    pub decision: PolicyEvaluation,
    pub unresolved: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub strict: bool,
    pub max_depth: usize,
    pub max_file_bytes: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            strict: false,
            max_depth: 16,
            max_file_bytes: 262_144,
        }
    }
}

#[must_use]
pub fn analyze(
    command: &str,
    policies: &[PolicyMatch],
    root: Option<&Path>,
    cwd: &Path,
    options: Options,
) -> Report {
    let mut rules = BashPolicyRules::default();
    let mut scanner = scripts::Scanner::new(root.filter(|_| !policies.is_empty()), options);
    scanner.collect(command, cwd, &mut rules);
    let unresolved = if policies.is_empty() {
        vec![]
    } else {
        scanner.unresolved
    };
    let matched = if policies.is_empty() {
        None
    } else {
        select_matching_policy(policies, &mut rules)
    };
    let decision = if let Some((origin, policy)) = matched {
        PolicyEvaluation::Blocked {
            normalized_argv: scanner.origins[origin].clone(),
            policy,
        }
    } else if !policies.is_empty() && !unresolved.is_empty() && options.strict {
        PolicyEvaluation::Blocked {
            normalized_argv: scanner.origins.into_iter().next().unwrap_or_default(),
            policy: PolicyMatch {
                id: "incomplete-analysis".into(),
                message: unresolved.join(", "),
                argv_prefix: vec![],
                satisfied_by: vec![],
                source: PolicySource::Custom,
                order: 0,
            },
        }
    } else {
        PolicyEvaluation::Allowed {
            normalized_argv: scanner.origins.into_iter().next(),
        }
    };
    Report {
        decision,
        unresolved,
    }
}

#[cfg(test)]
fn parse_command_segments(command: &str) -> Option<Vec<Vec<String>>> {
    fn append(body: Vec<syntax::Statement>, out: &mut Vec<Vec<String>>) {
        for stmt in body {
            match stmt {
                syntax::Statement::Command(argv) => out.push(argv),
                syntax::Statement::Local(nested) => append(nested, out),
                syntax::Statement::Branch(yes, no) => {
                    append(yes, out);
                    append(no, out);
                }
                _ => {}
            }
        }
    }
    if command.trim().is_empty() {
        return None;
    }
    let mut out = Vec::new();
    append(syntax::program(command)?, &mut out);
    Some(out)
}

fn extract_nix_command_argv(segment: &[String]) -> Option<Vec<String>> {
    for (index, token) in segment.iter().enumerate().skip(1) {
        if token == "-c" || token == "--command" {
            let nested_argv = segment[index + 1..].to_vec();
            return (!nested_argv.is_empty()).then_some(nested_argv);
        }
    }
    None
}

/// Field order determines which denial wins.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct PolicyPriority {
    command: usize,
    specificity: Reverse<usize>,
    source: PolicySource,
    order: usize,
    policy: usize,
}

ascent! {
    struct BashPolicyRules;

    relation command(usize, Vec<String>);
    relation wrapper(usize, Vec<String>);
    relation invokes(usize, usize);
    relation entry(usize, usize);
    relation active_policy(usize, Vec<String>, PolicySource, usize);
    relation satisfying_prefix(usize, Vec<String>);

    relation satisfied(usize, usize);
    satisfied(id, index) <-- satisfying_prefix(index, prefix), wrapper(id, argv),
        if argv.starts_with(prefix);
    satisfied(child, index) <-- invokes(parent, child), satisfied(parent, index);

    relation denied(usize, PolicyPriority);
    denied(id, PolicyPriority {
        command: *id, specificity: Reverse(prefix.len()), source: *source,
        order: *order, policy: *index,
    }) <--
        active_policy(index, prefix, source, order), command(id, argv),
        if argv.starts_with(prefix), !satisfied(id, index);
    denied(parent, priority) <-- invokes(parent, child), denied(child, priority);

    relation selected((PolicyPriority, usize));
    relation ranked((PolicyPriority, usize));
    ranked((*priority, *origin)) <-- entry(id, origin), denied(id, priority);
    selected(best) <-- agg best = min(rank) in ranked(rank);
}

fn select_matching_policy(
    active_policies: &[PolicyMatch],
    rules: &mut BashPolicyRules,
) -> Option<(usize, PolicyMatch)> {
    for (index, policy) in active_policies.iter().enumerate() {
        rules.active_policy.push((
            index,
            policy.argv_prefix.clone(),
            policy.source,
            policy.order,
        ));
        rules.satisfying_prefix.extend(
            policy
                .satisfied_by
                .iter()
                .cloned()
                .map(|prefix| (index, prefix)),
        );
    }
    rules.run();

    let ((priority, origin),) = rules.selected.first()?;
    Some((*origin, active_policies[priority.policy].clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapper_exemptions_apply_only_to_the_wrapped_command() {
        let rules = [PolicyMatch {
            id: "cargo".into(),
            message: "use nix".into(),
            argv_prefix: vec!["cargo".into()],
            satisfied_by: vec![vec!["nix".into(), "develop".into()]],
            source: PolicySource::Custom,
            order: 0,
        }];
        let report = analyze(
            "nix develop -c cargo build && cargo test",
            &rules,
            None,
            Path::new("."),
            Options::default(),
        );
        assert!(
            matches!(report.decision, PolicyEvaluation::Blocked { normalized_argv, .. } if normalized_argv == ["cargo", "test"])
        );
    }

    #[test]
    fn strict_mode_blocks_incomplete_analysis_only_with_active_rules() {
        let options = Options {
            strict: true,
            ..Options::default()
        };
        let policy = PolicyMatch {
            id: "git".into(),
            message: "no git".into(),
            argv_prefix: vec!["git".into()],
            satisfied_by: vec![],
            source: PolicySource::Custom,
            order: 0,
        };
        let check = |rules: &[PolicyMatch]| {
            analyze("echo 'unclosed", rules, None, Path::new("."), options).decision
        };
        assert!(matches!(check(&[]), PolicyEvaluation::Allowed { .. }));
        assert!(
            matches!(check(&[policy]), PolicyEvaluation::Blocked { policy, .. } if policy.id == "incomplete-analysis")
        );
    }
    #[test]
    fn extracts_quoted_words_and_excludes_redirect_targets() {
        assert_eq!(
            parse_command_segments(r#"FOO=x g"it" >log 'push' "" "#).unwrap(),
            vec![vec!["git", "push", ""]]
        );
    }

    #[test]
    fn bash_policy_splits_shell_operator_segments() {
        assert_eq!(
            parse_command_segments("cat abc | git diff && npm run build; ls &"),
            Some(vec![
                vec!["cat".into(), "abc".into()],
                vec!["git".into(), "diff".into()],
                vec!["npm".into(), "run".into(), "build".into()],
                vec!["ls".into()],
            ])
        );
        assert_eq!(parse_command_segments("echo 'unclosed"), None);
    }

    #[test]
    fn parse_command_segments_returns_none_for_empty_string() {
        assert_eq!(parse_command_segments(""), None);
    }

    #[test]
    fn parse_command_segments_handles_single_token() {
        assert_eq!(
            parse_command_segments("ls"),
            Some(vec![vec!["ls".to_string()]])
        );
    }

    #[test]
    fn parse_command_segments_preserves_single_quoted_arguments() {
        assert_eq!(
            parse_command_segments("echo 'hello world' | wc -l"),
            Some(vec![
                vec!["echo".to_string(), "hello world".to_string()],
                vec!["wc".to_string(), "-l".to_string()],
            ])
        );
    }

    #[test]
    fn parse_command_segments_preserves_double_quoted_arguments() {
        assert_eq!(
            parse_command_segments("echo \"hello world\" | wc -l"),
            Some(vec![
                vec!["echo".to_string(), "hello world".to_string()],
                vec!["wc".to_string(), "-l".to_string()],
            ])
        );
    }

    #[test]
    fn parse_command_segments_returns_none_for_unclosed_quotes() {
        assert_eq!(syntax::program("echo 'unclosed"), None);

        assert_eq!(parse_command_segments("echo 'unclosed"), None);
    }

    #[test]
    fn parse_command_segments_does_not_split_operators_inside_quotes() {
        assert_eq!(
            parse_command_segments("nix develop -c sh -c 'cd cli && cargo fmt --check'"),
            Some(vec![vec![
                "nix".to_string(),
                "develop".to_string(),
                "-c".to_string(),
                "sh".to_string(),
                "-c".to_string(),
                "cd cli && cargo fmt --check".to_string(),
            ]])
        );
    }
}
