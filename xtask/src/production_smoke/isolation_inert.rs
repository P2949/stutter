//! Processes that mention a game marker without being, or starting, a game (A46-15, A47-06).
//!
//! A marker anywhere in a command line used to make a process a competitor, so the shell that merely carried the words
//! (an operator's `-c` command, a `grep` for them) blocked the smoke. Such a process is told apart by the identity of its
//! executable, never by what its text says. The executable must resolve into a system location (a copy of a game under
//! a user's tree that is merely named like a shell or `cat` is not excused), and then be a known shell running an inline
//! `-c` command or a tool that only reads and prints. Tools that signal, write, or run other programs (`pkill`, `find`,
//! `sed`, `awk`, a pager) are not excused at all. A shell that runs a script file, or any program whose executable cannot
//! be read, stays a competitor. A game a shell starts is its own process and is judged on its own command line, so
//! nothing that runs a game is excused by this.

use std::path::Path;

const SHELLS: &[&str] = &["bash", "zsh", "sh", "dash", "fish", "ksh"];
/// Programs that only read and print: no signalling, no writing, no running of other programs.
const READ_ONLY_TOOLS: &[&str] = &[
    "grep", "egrep", "fgrep", "ugrep", "rg", "pgrep", "ps", "cat", "head", "tail", "ls", "wc",
];
/// Where the system's own programs live; nothing a user can write is in here.
const SYSTEM_PREFIXES: &[&str] = &[
    "/nix/store/",
    "/run/current-system/",
    "/run/wrappers/",
    "/usr/",
    "/bin/",
    "/sbin/",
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

/// Whether `pid` is a system shell running an inline command, or a system read-only text tool, judged by its executable.
pub(super) fn is_inert(proc_root: &Path, pid: u32, args: &[String]) -> bool {
    let prefixes: Vec<&Path> = SYSTEM_PREFIXES.iter().map(Path::new).collect();
    is_inert_under(proc_root, pid, args, &prefixes)
}

/// The same judgement against an explicit set of system locations (the tests' fixtures live elsewhere).
pub(super) fn is_inert_under(
    proc_root: &Path,
    pid: u32,
    args: &[String],
    system: &[&Path],
) -> bool {
    let Ok(exe) = std::fs::read_link(proc_root.join(pid.to_string()).join("exe")) else {
        return false;
    };
    if !system.iter().any(|prefix| exe.starts_with(prefix)) {
        return false;
    }
    let Some(name) = exe.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    READ_ONLY_TOOLS.contains(&name) || (SHELLS.contains(&name) && runs_inline_command(args))
}
