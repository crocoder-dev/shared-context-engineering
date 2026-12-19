use std::path::Path;

use super::{is_env_assignment, NormalizedSegment};

pub(super) struct Invocation {
    pub segment: NormalizedSegment,
    pub directories: Vec<String>,
    pub isolated: bool,
    pub bypass_functions: bool,
}

enum OptionEffect {
    Flag,
    Value,
    Directory,
    Lookup,
    Unsupported,
}

fn option(wrapper: &str, flag: &str) -> OptionEffect {
    use OptionEffect::{Directory, Flag, Lookup, Unsupported, Value};
    match wrapper {
        "command" => match flag {
            "-p" => Flag,
            "-v" | "-V" | "-pv" | "-pV" => Lookup,
            _ => Unsupported,
        },
        "env" => match flag {
            "-i" | "--ignore-environment" | "-" | "-v" | "--debug" => Flag,
            "-u" | "--unset" => Value,
            "-C" | "--chdir" => Directory,
            _ if flag.starts_with("--unset=") || flag.starts_with("-u") => Flag,
            _ => Unsupported,
        },
        "sudo" => match flag {
            "-u" | "-g" | "-h" | "-p" | "--user" | "--group" | "-C" => Value,
            "-D" | "--chdir" => Directory,
            "-n" | "-E" | "-H" | "-S" | "--non-interactive" => Flag,
            _ if flag.starts_with("--user=") || flag.starts_with("--group=") => Flag,
            _ => Unsupported,
        },
        _ => Unsupported,
    }
}

pub(super) fn parse(
    command: &[String],
    wrappers: &[Vec<String>],
) -> Result<Option<Invocation>, &'static str> {
    let mut rest = command;
    let mut directories = Vec::new();
    let mut isolated = false;
    let mut bypass_functions = false;
    'outer: loop {
        while rest.first().is_some_and(|word| is_env_assignment(word)) {
            rest = &rest[1..];
        }
        let Some((head, tail)) = rest.split_first() else {
            return Ok(None);
        };
        let wrapper = match head.as_str() {
            "env" | "/usr/bin/env" | "/bin/env" => "env",
            "command" | "nohup" | "sudo" => head.as_str(),
            _ => break,
        };
        let mut args = tail;
        while let Some((flag, next)) = args.split_first() {
            if !flag.starts_with('-') {
                break;
            }
            args = next;
            if flag == "--" {
                break;
            }
            if matches!(wrapper, "env" | "sudo") {
                let short = if wrapper == "env" { "-C" } else { "-D" };
                if let Some(dir) = flag
                    .strip_prefix("--chdir=")
                    .or_else(|| flag.strip_prefix(short).filter(|s| !s.is_empty()))
                {
                    directories.push(dir.to_owned());
                    continue;
                }
            }
            match option(wrapper, flag) {
                OptionEffect::Flag => (),
                OptionEffect::Lookup => break 'outer,
                OptionEffect::Unsupported => return Err("unsupported wrapper option"),
                effect => {
                    let (value, remaining) = args.split_first().ok_or("missing wrapper operand")?;
                    if matches!(effect, OptionEffect::Directory) {
                        directories.push(value.clone());
                    }
                    args = remaining;
                }
            }
        }
        isolated |= wrapper != "command";
        bypass_functions = true;
        rest = args;
    }
    let executable = rest[0].clone();
    let mut argv = rest.to_vec();
    Path::new(&executable)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&executable)
        .clone_into(&mut argv[0]);
    Ok(Some(Invocation {
        segment: NormalizedSegment {
            executable,
            argv,
            wrappers: wrappers.to_vec(),
        },
        directories,
        isolated,
        bypass_functions,
    }))
}
