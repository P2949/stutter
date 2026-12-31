//! Where one absolute path ends and the next begins, and what a redacted one keeps of its name.
use super::SAFE_PREFIXES;

/// One match of the path pattern runs to the end of its quoted string, so it can hold several paths. Each is judged
/// by its own start: a safe first path says nothing about the next.
pub(super) fn redact_run(run: &str) -> String {
    let mut out = String::new();
    let mut rest = run;
    loop {
        let kept = rest.starts_with("/home/sanitized-user")
            || rest.starts_with("/Users/sanitized-user")
            || rest.starts_with("/run/user/UID")
            || rest.starts_with("/redacted/")
            || SAFE_PREFIXES.iter().any(|prefix| rest.starts_with(prefix));
        if !kept {
            out.push_str(&with_base(
                "/redacted/path/",
                basename_for_redacted_path(rest),
            ));
            return out;
        }
        let Some(next) = next_path_start(rest) else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..next]);
        rest = &rest[next..];
    }
}

/// Where another absolute path begins inside a run: a slash that opens a name and follows a separator, or a
/// command-line flag such as `-I`.
fn next_path_start(run: &str) -> Option<usize> {
    run.char_indices().skip(1).find_map(|(index, found)| {
        if found != '/' {
            return None;
        }
        let opens = run[index + 1..]
            .chars()
            .next()
            .is_some_and(|next| !next.is_whitespace());
        let before = &run[..index];
        // A '+' that ends a name, as in `gtk+` or `g++`, is part of it.
        let part_of_name = before.ends_with('+')
            && before
                .trim_end_matches('+')
                .ends_with(|c: char| c.is_ascii_alphanumeric());
        let separated = before.chars().next_back().is_some_and(|previous| {
            !(previous.is_ascii_alphanumeric() || "*._-/".contains(previous))
        }) && !part_of_name;
        // A flag written against its path, such as `-I` or `-isystem`.
        let flag = before
            .rsplit(char::is_whitespace)
            .next()
            .is_some_and(|word| word.starts_with('-') && !word.contains('/'));
        (opens && (separated || flag)).then_some(index)
    })
}

pub(super) fn basename_for_redacted_path(text: &str) -> String {
    let cleaned = text.trim().trim_end_matches(['/', '\\']);
    let base = cleaned.replace('\\', "/");
    let base = base.rsplit('/').next().unwrap_or("");
    let base: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if matches!(base.as_str(), "" | "." | "..") {
        String::new()
    } else {
        base
    }
}

pub(super) fn with_base(prefix: &str, base: String) -> String {
    if base.is_empty() {
        prefix.trim_end_matches('/').to_owned()
    } else {
        format!("{prefix}{base}")
    }
}
