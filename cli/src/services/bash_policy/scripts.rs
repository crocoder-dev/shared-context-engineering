use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::{normalize_segment, syntax, BashPolicyRules, NormalizedSegment, SHELL_BINARIES};

pub(super) enum ShellInput<'a> {
    Inline(&'a str),
    File(&'a str),
}

pub(super) fn shell_input(argv: &[String]) -> Option<ShellInput<'_>> {
    let mut args = argv.iter().skip(1).map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--" => return args.next().map(ShellInput::File),
            "-" | "--stdin" => return None,
            "--rcfile" | "--init-file" | "-o" | "+o" | "-O" | "+O" => {
                args.next()?;
            }
            option if option.starts_with("--") => continue,
            option if option.starts_with(['-', '+']) => {
                if option.contains('c') {
                    return args.next().map(ShellInput::Inline);
                }
                if option.contains('s') {
                    return None;
                }
            }
            path => return Some(ShellInput::File(path)),
        }
    }
    None
}

fn script(segment: &NormalizedSegment) -> Option<(&str, bool)> {
    let argv = &segment.argv;
    if SHELL_BINARIES.contains(&argv[0].as_str()) {
        return match shell_input(argv)? {
            ShellInput::File(path) => Some((path, false)),
            ShellInput::Inline(_) => None,
        };
    }
    if matches!(argv[0].as_str(), "." | "source") {
        return Some((argv.get(1)?.as_str(), true));
    }
    let path = &segment.executable;
    (path.contains('/') && (path.ends_with(".sh") || path.ends_with(".bash")))
        .then_some((path, false))
}

type Commands = Rc<Vec<Vec<String>>>;

pub(super) struct Scanner {
    pub(super) origins: Vec<Vec<String>>,
    root: Option<PathBuf>,
    cache: HashMap<PathBuf, Commands>,
    visiting: HashSet<PathBuf>,
    depth: usize,
    file_bytes: u64,
    remaining_bytes: u64,
    attempts: usize,
    remaining_commands: usize,
}

fn limit(key: &str, maximum: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(maximum)
        .min(maximum)
}

impl Scanner {
    pub(super) fn new(root: Option<&Path>) -> Self {
        Self {
            origins: Vec::new(),
            root: root.and_then(|p| p.canonicalize().ok()),
            cache: HashMap::new(),
            visiting: HashSet::new(),
            depth: limit("SCE_BASH_MAX_DEPTH", 16) as usize,
            file_bytes: limit("SCE_BASH_MAX_FILE_BYTES", 262144),
            remaining_bytes: 1048576,
            attempts: 128,
            remaining_commands: 4096,
        }
    }

    pub(super) fn collect(
        &mut self,
        commands: &[Vec<String>],
        cwd: &Path,
        rules: &mut BashPolicyRules,
    ) {
        self.visit(commands, &mut cwd.to_owned(), None, rules);
    }

    fn visit(
        &mut self,
        commands: &[Vec<String>],
        cwd: &mut PathBuf,
        parent: Option<usize>,
        rules: &mut BashPolicyRules,
    ) {
        for command in commands {
            let mut local_dir = cwd.clone();
            for segment in normalize_segment(command, &[]) {
                if parent.is_some() {
                    if self.remaining_commands == 0 {
                        return;
                    }
                    self.remaining_commands -= 1;
                }
                let cwd = if !segment.wrappers.is_empty() {
                    &mut local_dir
                } else {
                    &mut *cwd
                };
                let id = rules.command.len();
                if let Some(parent) = parent {
                    rules.invokes.push((parent, id));
                } else {
                    rules.entry.push((id, self.origins.len()));
                    self.origins.push(segment.argv.clone());
                }
                rules.command.push((id, segment.argv.clone()));
                rules
                    .wrapper
                    .extend(segment.wrappers.iter().cloned().map(|w| (id, w)));
                if self.root.is_none() {
                    continue;
                }
                if segment.argv[0] == "cd" {
                    if let Some(target) = segment.argv.get(1).filter(|p| !p.starts_with('-')) {
                        if let Some(dir) = self.resolve(cwd, target).filter(|p| p.is_dir()) {
                            *cwd = dir;
                        }
                    }
                    continue;
                }
                let Some((target, sourced)) = script(&segment) else {
                    continue;
                };
                if self.visiting.len() >= self.depth
                    || self.attempts == 0
                    || self.remaining_commands == 0
                {
                    continue;
                }
                self.attempts -= 1;
                let Some(path) = self.resolve(cwd, target) else {
                    continue;
                };
                if self.visiting.contains(&path) {
                    continue;
                }
                let Some(children) = self.load(&path) else {
                    continue;
                };
                self.visiting.insert(path.clone());
                let mut child_dir = cwd.clone();
                self.visit(
                    &children,
                    if sourced { cwd } else { &mut child_dir },
                    Some(id),
                    rules,
                );
                self.visiting.remove(&path);
            }
        }
    }

    fn resolve(&self, cwd: &Path, target: &str) -> Option<PathBuf> {
        if target.is_empty() || target.contains(['$', '`', '*', '?', '[']) {
            return None;
        }
        let path = cwd.join(target).canonicalize().ok()?;
        path.starts_with(self.root.as_ref()?).then_some(path)
    }

    fn load(&mut self, path: &Path) -> Option<Commands> {
        let metadata = path.metadata().ok()?;
        if !metadata.is_file() || metadata.len() > self.file_bytes {
            return None;
        }
        self.remaining_bytes = self.remaining_bytes.checked_sub(metadata.len().max(1))?;
        if let Some(cached) = self.cache.get(path) {
            return Some(cached.clone());
        }
        let mut source = String::new();
        File::open(path)
            .ok()?
            .take(metadata.len() + 1)
            .read_to_string(&mut source)
            .ok()?;
        if source.len() as u64 != metadata.len() || source.contains('\0') {
            return None;
        }
        let commands = Rc::new(syntax::segments(&source)?);
        self.cache.insert(path.to_owned(), commands.clone());
        Some(commands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_file_and_depth_limits_and_reuses_syntax() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let path = root.join("run.sh");
        std::fs::write(&path, "git push").unwrap();
        let mut scanner = Scanner::new(Some(root));
        scanner.file_bytes = 4;
        assert!(scanner.load(&path).is_none());
        scanner.file_bytes = 8;
        let first = scanner.load(&path).unwrap();
        assert!(Rc::ptr_eq(&first, &scanner.load(&path).unwrap()));
        scanner.depth = 0;
        let mut rules = BashPolicyRules::default();
        scanner.collect(&[vec!["sh".into(), "run.sh".into()]], root, &mut rules);
        assert!(rules.invokes.is_empty());
    }
}
