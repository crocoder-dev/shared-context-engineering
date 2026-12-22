use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::syntax::Statement;
use super::{syntax, wrappers, BashPolicyRules, SHELL_BINARIES};

enum ShellInput<'a> {
    Inline(&'a str),
    File(&'a str),
    Source(&'a str),
}

fn shell_input(argv: &[String]) -> Option<ShellInput<'_>> {
    let mut operands = argv.iter().skip(1).map(String::as_str);
    let mut inline = false;
    let mut noexec = false;
    let mut stdin = false;
    let input = loop {
        let arg = operands.next()?;
        match arg {
            "--" | "-" => break operands.next()?,
            "--rcfile" | "--init-file" => {
                operands.next()?;
            }
            "--stdin" => stdin = true,
            _ if arg.starts_with("--") => (),
            _ if arg.starts_with(['-', '+']) => {
                let enabled = arg.starts_with('-');
                for flag in arg[1..].chars() {
                    match flag {
                        'c' => inline = true,
                        's' => stdin = enabled,
                        'n' => noexec = enabled,
                        'o' | 'O' => {
                            let option = operands.next()?;
                            if option == "noexec" && flag == 'o' {
                                noexec = enabled;
                            }
                        }
                        _ => (),
                    }
                }
            }
            _ => break arg,
        }
    };
    match (noexec, inline, stdin) {
        (false, true, _) => Some(ShellInput::Inline(input)),
        (false, false, false) => Some(ShellInput::File(input)),
        _ => None,
    }
}

fn script<'a>(segment: &'a wrappers::Invocation<'_>) -> Option<ShellInput<'a>> {
    let argv = &segment.argv;
    if SHELL_BINARIES.contains(&argv[0].as_str()) {
        return shell_input(argv);
    }
    if matches!(argv[0].as_str(), "." | "source") {
        return Some(ShellInput::Source(argv.get(1)?));
    }
    let path = segment.executable;
    (path.contains('/')
        && (matches!(
            Path::new(path).extension().and_then(|ext| ext.to_str()),
            Some("sh" | "bash")
        )))
    .then_some(ShellInput::File(path))
}

type Commands = Rc<Vec<Statement>>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct ScopeId(usize);

enum Binding {
    Root,
    Define(ScopeId, String, Commands),
    Join(ScopeId, ScopeId),
}

#[derive(Clone, Default)]
struct Scope {
    dirs: Vec<PathBuf>,
    bindings: ScopeId,
}

impl Scope {
    fn new(dir: &Path) -> Self {
        Self {
            dirs: vec![dir.to_owned()],
            ..Self::default()
        }
    }
}

pub(super) struct Scanner {
    pub(super) origins: Vec<Vec<String>>,
    root: Option<PathBuf>,
    #[cfg(unix)]
    directory: Option<File>,
    pub(super) unresolved: Vec<&'static str>,
    bindings: Vec<Binding>,
    names: HashSet<String>,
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
            bindings: vec![Binding::Root],
            names: HashSet::new(),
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
        let mut scope = Scope::new(cwd);
        let program = self.parse(source);
        self.visit(&program, &mut scope, None, &[], rules);
    }

    fn parse(&mut self, source: &str) -> Vec<Statement> {
        syntax::program(source).unwrap_or_else(|| {
            self.partial("unsupported syntax");
            Vec::new()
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
                    self.names.insert(name.clone());
                    self.bindings
                        .push(Binding::Define(scope.bindings, name.clone(), body.clone()));
                    scope.bindings = ScopeId(self.bindings.len() - 1);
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
                Statement::Command(command) => {
                    self.dispatch(command, scope, parent, wrappers, rules);
                }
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
        if scope.bindings != other.bindings {
            self.partial("conditional function binding");
            self.bindings
                .push(Binding::Join(scope.bindings, other.bindings));
            scope.bindings = ScopeId(self.bindings.len() - 1);
        }
    }

    fn targets(&self, start: ScopeId, name: &str) -> Vec<ScopeId> {
        let bindings = &self.bindings;
        let result = ascent::ascent_run! {
            relation search(ScopeId);
            relation target(ScopeId);
            search(start);
            search(*left), search(*right) <-- search(id),
                if let Binding::Join(left, right) = &bindings[id.0];
            search(*prev) <-- search(id),
                if let Binding::Define(prev, key, _) = &bindings[id.0], if key != name;
            target(*id) <-- search(id),
                if let Binding::Define(_, key, _) = &bindings[id.0], if key == name;
            target(*id) <-- search(id), if matches!(bindings[id.0], Binding::Root);
        };
        let mut targets: Vec<_> = result.target.into_iter().map(|(id,)| id).collect();
        targets.sort_unstable();
        targets
    }

    fn dispatch(
        &mut self,
        command: &[String],
        scope: &mut Scope,
        parent: Option<usize>,
        wrappers: &[Vec<String>],
        rules: &mut BashPolicyRules,
    ) {
        let name = &command[0];
        let mut joined = None;
        if scope.bindings != ScopeId::default() && self.names.contains(name) {
            let mut external = false;
            for target in self.targets(scope.bindings, name) {
                let Binding::Define(_, _, body) = &self.bindings[target.0] else {
                    external = true;
                    continue;
                };
                if self.remaining_commands == 0 {
                    self.partial("command limit");
                    break;
                }
                let body = body.clone();
                let mut branch = scope.clone();
                let id = self.record(command, parent, wrappers, rules);
                self.visit(&body, &mut branch, Some(id), &[], rules);
                self.join(&mut joined, branch);
            }
            if !external {
                if let Some(result) = joined {
                    *scope = result;
                }
                return;
            }
        }
        match wrappers::parse(command) {
            Ok(Some(invocation)) => self.invoke(invocation, scope, parent, wrappers, rules),
            Ok(None) => (),
            Err(reason) => self.partial(reason),
        }
        if let Some(other) = joined {
            self.merge(scope, other);
        }
    }

    fn join(&mut self, joined: &mut Option<Scope>, branch: Scope) {
        match joined {
            Some(existing) => self.merge(existing, branch),
            None => *joined = Some(branch),
        }
    }

    fn record(
        &mut self,
        argv: &[String],
        parent: Option<usize>,
        wrappers: &[Vec<String>],
        rules: &mut BashPolicyRules,
    ) -> usize {
        let id = rules.entry.len() + rules.invokes.len();
        if let Some(parent) = parent {
            rules.invokes.push((parent, id));
        } else {
            rules.entry.push((id, self.origins.len()));
            self.origins.push(argv.to_vec());
        }
        rules
            .wrapper
            .extend(wrappers.iter().cloned().map(|w| (id, w)));
        id
    }

    fn invoke(
        &mut self,
        segment: wrappers::Invocation<'_>,
        scope: &mut Scope,
        parent: Option<usize>,
        wrappers: &[Vec<String>],
        rules: &mut BashPolicyRules,
    ) {
        let mut child;
        let scope = if segment.isolated {
            child = Scope {
                dirs: scope.dirs.clone(),
                ..Scope::default()
            };
            for target in &segment.directories {
                child.dirs.retain_mut(|dir| {
                    if let Some(path) = self.resolve(dir, target).filter(|p| p.is_dir()) {
                        *dir = path;
                        return true;
                    }
                    self.partial("unresolved wrapper directory");
                    false
                });
                if child.dirs.is_empty() {
                    return;
                }
            }
            &mut child
        } else {
            scope
        };
        let argv = &segment.argv;
        let name = argv[0].as_str();
        let input = script(&segment);
        let nested = match input {
            Some(ShellInput::Inline(payload)) => Some(self.parse(payload)),
            None if name == "nix" => {
                super::extract_nix_command_argv(argv).map(|a| vec![Statement::Command(a)])
            }
            _ => None,
        };
        if let Some(body) = nested.filter(|b| !b.is_empty()) {
            let mut wrappers = wrappers.to_vec();
            wrappers.push(segment.argv);
            self.visit(
                &body,
                &mut Scope {
                    dirs: scope.dirs.clone(),
                    ..Scope::default()
                },
                parent,
                &wrappers,
                rules,
            );
            return;
        }

        let id = self.record(argv, parent, wrappers, rules);
        rules.command.push((id, argv.clone()));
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
        let Some(ShellInput::File(target) | ShellInput::Source(target)) = input else {
            return;
        };
        let sourced = matches!(input, Some(ShellInput::Source(_)));
        let mut joined = None;
        for dir in &scope.dirs {
            let mut child = Scope::new(dir);
            if sourced {
                child.bindings = scope.bindings;
            }
            self.follow(target, &mut child, id, rules);
            if sourced {
                self.join(&mut joined, child);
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
