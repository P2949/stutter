//! Processes that mention a game marker without being, or starting, a game (A46-15).
//!
//! A marker anywhere in a command line used to make a process a competitor, so the shell that merely carried the words
//! (an operator's `-c` command, a `grep` for them) blocked the smoke. Such a process is told apart by the identity of its
//! executable, never by what its text says: the program must resolve to a known shell or read-only text tool, and a
//! shell counts only when it runs an inline `-c` command. A shell that runs a script file, or any program whose
//! executable cannot be read, stays a competitor. A game a shell starts is its own process and is judged on its own
//! command line, so nothing that runs a game is excused by this.

use std::path::Path;

const SHELLS: &[&str] = &["bash", "zsh", "sh", "dash", "fish", "ksh"];
const TEXT_TOOLS: &[&str] = &[
    "grep", "egrep", "fgrep", "ugrep", "rg", "pgrep", "pkill", "ps", "cat", "less", "head", "tail",
    "ls", "find", "sed", "awk", "wc",
];

fn runs_inline_command(args: &[String]) -> bool {
    args.iter().skip(1).take(3).any(|arg| {
        arg == "-c"
            || (arg.starts_with('-')
                && !arg.starts_with("--")
                && arg[1..].chars().all(|c| c.is_ascii_alphabetic())
                && arg.contains('c'))
    })
}

/// Whether `pid` is a shell running an inline command, or a read-only text tool, judged by its executable.
pub(super) fn is_inert(proc_root: &Path, pid: u32, args: &[String]) -> bool {
    let Ok(exe) = std::fs::read_link(proc_root.join(pid.to_string()).join("exe")) else {
        return false;
    };
    let Some(name) = exe.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    TEXT_TOOLS.contains(&name) || (SHELLS.contains(&name) && runs_inline_command(args))
}
