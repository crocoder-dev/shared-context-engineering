use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::syntax::Statement;
use super::{syntax, wrappers, BashPolicyRules, NormalizedSegment, SHELL_BINARIES};

pub(super) enum ShellInput<'a> {
    Inline(&'a str),
    File(&'a str),
}

pub(super) fn shell_input(argv: &[String]) -> Option<ShellInput<'_>> {
    let mut operands = argv.iter().skip(1).map(String::as_str);
    let mut inline = false;
    let mut noexec = false;
    while let Some(arg) = operands.next() {
        if noexec && (inline || !arg.starts_with(['-', '+']) || arg == "--") {
            return None;
        }
        match arg {
            "--" => {
                return operands.next().map(if inline {
                    ShellInput::Inline
                } else {
                    ShellInput::File
                })
            }
            _ if inline => return Some(ShellInput::Inline(arg)),
            "-" | "--stdin" => return None,
            "-o" | "+o" => {
                if operands.next()? == "noexec" {
                    noexec = arg == "-o";
                }
            }
            "--rcfile" | "--init-file" | "-O" | "+O" => {
                operands.next()?;
            }
            option if option.starts_with("--") => (),
            option if option.starts_with(['-', '+']) => {
                if option.contains('n') {
                    noexec = option.starts_with('-');
                }
                if option.contains('c') {
                    inline = true;
                    continue;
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
    (path.contains('/')
        && (matches!(
            Path::new(path).extension().and_then(|ext| ext.to_str()),
            Some("sh" | "bash")
        )))
    .then_some((path, false))
}

type Commands = Rc<Vec<Statement>>;

#[derive(Clone)]
struct Scope {
    dirs: Vec<PathBuf>,
    functions: HashMap<String, Vec<Commands>>,
}

pub(super) struct Scanner {
    pub(super) origins: Vec<Vec<String>>,
    root: Option<PathBuf>,
    #[cfg(unix)]
    directory: Option<File>,
    pub(super) unresolved: Vec<&'static str>,
    calls: usize,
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
            #[cfg(unix)]
            directory: root.and_then(|p| File::open(p).ok()),
            unresolved: vec![],
            calls: 0,
            root: root.and_then(|p| p.canonicalize().ok()),
            cache: HashMap::new(),
            visiting: HashSet::new(),
            depth: usize::try_from(limit("SCE_BASH_MAX_DEPTH", 16)).unwrap_or(16),
            file_bytes: limit("SCE_BASH_MAX_FILE_BYTES", 262_144),
            remaining_bytes: 1_048_576,
            attempts: 128,
            remaining_commands: 4096,
        }
    }

    fn partial(&mut self, reason: &'static str) {
        if !self.unresolved.contains(&reason) {
            self.unresolved.push(reason);
        }
    }

    pub(super) fn collect(&mut self, source: &str, cwd: &Path, rules: &mut BashPolicyRules) {
        let mut scope = Scope {
            dirs: vec![cwd.to_owned()],
            functions: HashMap::new(),
        };
        let program = self.parse(source);
        self.visit(&program, &mut scope, None, &[], rules);
    }

    fn parse(&mut self, source: &str) -> Vec<Statement> {
        syntax::program(source).unwrap_or_else(|| {
            self.partial("unsupported syntax");
            super::legacy_segments(source)
                .unwrap_or_default()
                .into_iter()
                .map(Statement::Command)
                .collect()
        })
    }

    fn visit(
        &mut self,
        program: &[Statement],
        scope: &mut Scope,
        parent: Option<usize>,
        wrappers: &[Vec<String>],
        rules: &mut BashPolicyRules,
    ) {
        if self.calls >= 48 {
            self.partial("call depth");
            return;
        }
        self.calls += 1;
        for statement in program {
            if parent.is_some() || self.calls > 1 {
                if self.remaining_commands == 0 {
                    self.partial("command limit");
                    break;
                }
                self.remaining_commands -= 1;
            }
            match statement {
                Statement::Define(name, body) => {
                    scope.functions.insert(name.clone(), vec![body.clone()]);
                }
                Statement::Local(body) => {
                    self.visit(body, &mut scope.clone(), parent, wrappers, rules);
                }
                Statement::Uncertain => self.partial("approximate control flow"),
                Statement::Branch(yes, no) => {
                    let mut other = scope.clone();
                    self.visit(yes, scope, parent, wrappers, rules);
                    self.visit(no, &mut other, parent, wrappers, rules);
                    self.merge(scope, other);
                }
                Statement::Command(command) => match wrappers::parse(command, wrappers) {
                    Ok(Some(invocation)) => self.invoke(invocation, scope, parent, rules),
                    Ok(None) => (),
                    Err(reason) => self.partial(reason),
                },
            }
        }
        self.calls -= 1;
    }

    fn merge(&mut self, scope: &mut Scope, other: Scope) {
        for path in other.dirs {
            if !scope.dirs.contains(&path) {
                if scope.dirs.len() >= 16 {
                    self.partial("directory limit");
                    break;
                }
                scope.dirs.push(path);
            }
        }
        if scope.functions != other.functions {
            self.partial("conditional function binding");
            for (name, bodies) in other.functions {
                let alternatives = scope.functions.entry(name).or_default();
                for body in bodies {
                    if !alternatives.contains(&body) {
                        alternatives.push(body);
                    }
                }
            }
        }
    }

    fn invoke(
        &mut self,
        invocation: wrappers::Invocation,
        scope: &mut Scope,
        parent: Option<usize>,
        rules: &mut BashPolicyRules,
    ) {
        if invocation.isolated {
            let mut child = Scope {
                dirs: scope.dirs.clone(),
                functions: HashMap::new(),
            };
            for target in invocation.directories {
                for dir in &mut child.dirs {
                    if let Some(path) = self.resolve(dir, &target).filter(|p| p.is_dir()) {
                        *dir = path;
                    } else {
                        self.partial("unresolved wrapper directory");
                    }
                }
            }
            self.command(invocation.segment, &mut child, parent, rules, true);
        } else {
            self.command(
                invocation.segment,
                scope,
                parent,
                rules,
                invocation.bypass_functions,
            );
        }
    }

    fn command(
        &mut self,
        segment: NormalizedSegment,
        scope: &mut Scope,
        parent: Option<usize>,
        rules: &mut BashPolicyRules,
        bypass_functions: bool,
    ) {
        let argv = &segment.argv;
        let name = argv[0].as_str();
        let nested = if name == "nix" {
            super::extract_nix_command_argv(argv).map(|a| vec![Statement::Command(a)])
        } else if SHELL_BINARIES.contains(&name) {
            if let Some(ShellInput::Inline(payload)) = shell_input(argv) {
                Some(self.parse(payload))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(body) = nested.filter(|b| !b.is_empty()) {
            let mut wrappers = segment.wrappers;
            wrappers.push(segment.argv);
            self.visit(
                &body,
                &mut Scope {
                    dirs: scope.dirs.clone(),
                    functions: HashMap::new(),
                },
                parent,
                &wrappers,
                rules,
            );
            return;
        }

        let id = rules.command.len();
        if let Some(parent) = parent {
            rules.invokes.push((parent, id));
        } else {
            rules.entry.push((id, self.origins.len()));
            self.origins.push(argv.clone());
        }
        rules.command.push((id, argv.clone()));
        rules
            .wrapper
            .extend(segment.wrappers.iter().cloned().map(|w| (id, w)));
        if let Some(bodies) = scope
            .functions
            .get(&segment.executable)
            .filter(|_| !bypass_functions)
            .cloned()
        {
            self.call_function(&bodies, scope, id, rules);
            return;
        }
        if name.contains(['$', '`']) || name == "eval" {
            self.partial("dynamic command");
        }
        if name == "cd" {
            let target = argv
                .iter()
                .skip(1)
                .find(|v| !matches!(v.as_str(), "--" | "-L" | "-P"));
            for dir in &mut scope.dirs {
                match target
                    .and_then(|t| self.resolve(dir, t))
                    .filter(|p| p.is_dir())
                {
                    Some(path) => *dir = path,
                    None => self.partial("unresolved directory"),
                }
            }
            return;
        }
        let Some((target, sourced)) = script(&segment) else {
            return;
        };
        let mut joined = None;
        for dir in &scope.dirs {
            let mut child = Scope {
                dirs: vec![dir.clone()],
                functions: if sourced {
                    scope.functions.clone()
                } else {
                    HashMap::new()
                },
            };
            self.follow(target, &mut child, id, rules);
            if sourced {
                if let Some(existing) = &mut joined {
                    self.merge(existing, child);
                } else {
                    joined = Some(child);
                }
            }
        }
        if let Some(result) = joined {
            *scope = result;
        }
    }

    fn call_function(
        &mut self,
        bodies: &[Commands],
        scope: &mut Scope,
        id: usize,
        rules: &mut BashPolicyRules,
    ) {
        if let [body] = bodies {
            self.visit(body, scope, Some(id), &[], rules);
            return;
        }
        let mut joined = None;
        for body in bodies {
            if self.remaining_commands == 0 {
                self.partial("command limit");
                break;
            }
            let mut branch = scope.clone();
            self.visit(body, &mut branch, Some(id), &[], rules);
            if let Some(existing) = &mut joined {
                self.merge(existing, branch);
            } else {
                joined = Some(branch);
            }
        }
        if let Some(result) = joined {
            *scope = result;
        }
    }

    fn follow(&mut self, target: &str, scope: &mut Scope, id: usize, rules: &mut BashPolicyRules) {
        if self.visiting.len() >= self.depth || self.attempts == 0 {
            self.partial("script traversal limit");
            return;
        }
        self.attempts -= 1;
        let Some(path) = self.resolve(&scope.dirs[0], target) else {
            self.partial("unresolved script");
            return;
        };
        if !self.visiting.insert(path.clone()) {
            self.partial("script cycle");
            return;
        }
        if let Some(body) = self.load(&path) {
            self.visit(&body, scope, Some(id), &[], rules);
        } else {
            self.partial("unreadable, unsupported or oversized script");
        }
        self.visiting.remove(&path);
    }

    #[cfg(unix)]
    fn open(&self, path: &Path) -> Option<File> {
        use rustix::fs::{Mode, OFlags};
        let base = self.directory.as_ref()?;
        let relative = path.strip_prefix(self.root.as_ref()?).ok()?;
        let flags =
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::NOCTTY;
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{openat2, ResolveFlags};
            match openat2(
                base,
                relative,
                flags,
                Mode::empty(),
                ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
            ) {
                Ok(fd) => return Some(fd.into()),
                Err(rustix::io::Errno::NOSYS) => (),
                Err(_) => return None,
            }
        }
        let mut dir = base.try_clone().ok()?;
        let mut parts = relative.components().peekable();
        while let Some(component) = parts.next() {
            let std::path::Component::Normal(name) = component else {
                return None;
            };
            let mode = if parts.peek().is_some() {
                flags | OFlags::DIRECTORY
            } else {
                flags
            };
            dir = rustix::fs::openat(&dir, name, mode, Mode::empty())
                .ok()?
                .into();
        }
        Some(dir)
    }

    #[cfg(windows)]
    fn open(&self, path: &Path) -> Option<File> {
        use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
        let file = File::open(path).ok()?;
        let mut buffer = vec![0u16; 32_768];
        let capacity = u32::try_from(buffer.len()).ok()?;
        // SAFETY: file owns the live handle and buffer holds capacity writable UTF-16 units.
        let len = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), buffer.as_mut_ptr(), capacity, 0)
        };
        if len == 0 || len >= capacity {
            return None;
        }
        let actual = PathBuf::from(std::ffi::OsString::from_wide(
            &buffer[..usize::try_from(len).ok()?],
        ));
        (actual == path && actual.starts_with(self.root.as_ref()?)).then_some(file)
    }

    #[cfg(not(any(unix, windows)))]
    fn open(&self, _path: &Path) -> Option<File> {
        None
    }

    fn resolve(&self, cwd: &Path, target: &str) -> Option<PathBuf> {
        if target.is_empty() || target.contains(['$', '`', '*', '?', '[']) {
            return None;
        }
        let path = cwd.join(target).canonicalize().ok()?;
        path.starts_with(self.root.as_ref()?).then_some(path)
    }

    fn load(&mut self, path: &Path) -> Option<Commands> {
        let file = self.open(path)?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.len() > self.file_bytes {
            return None;
        }
        self.remaining_bytes = self.remaining_bytes.checked_sub(metadata.len().max(1))?;
        if let Some(cached) = self.cache.get(path) {
            return Some(cached.clone());
        }
        let mut source = String::new();
        file.take(metadata.len() + 1)
            .read_to_string(&mut source)
            .ok()?;
        if source.len() as u64 != metadata.len() || source.contains('\0') {
            return None;
        }
        let commands = Rc::new(syntax::program(&source)?);
        self.cache.insert(path.to_owned(), commands.clone());
        Some(commands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlink_replaced_after_resolution() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("run.sh");
        std::fs::write(&path, "echo ok").unwrap();
        let scanner = Scanner::new(Some(&root));
        let resolved = scanner.resolve(&root, "run.sh").unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::write(temp.path().join("outside"), "echo other").unwrap();
        std::os::unix::fs::symlink("../outside", &path).unwrap();
        assert!(scanner.open(&resolved).is_none());
    }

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
        scanner.collect("sh run.sh", root, &mut rules);
        assert!(rules.invokes.is_empty());
    }
}
