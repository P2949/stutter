//! Every name filter of a CI test command must select a passing test on its own (Audit 49 W15/W16/W18): a command's
//! total can hide a filter that matched nothing.
use crate::workflow::CommandSpec;

/// The name filters a test command gives, each of which must select at least one test on its own.
pub(crate) fn name_filters(command: &CommandSpec) -> Vec<&'static str> {
    let mut args = command.args.iter();
    let mut filters = Vec::new();
    if command.program != "cargo" || args.next() != Some(&"test") {
        return filters;
    }
    while let Some(arg) = args.next() {
        if matches!(
            *arg,
            "-p" | "--package"
                | "--features"
                | "-F"
                | "--test"
                | "--bin"
                | "--target"
                | "--manifest-path"
        ) {
            args.next();
        } else if *arg != "--" && !arg.starts_with('-') {
            filters.push(*arg);
        }
    }
    filters
}

/// The filters no passing test matched. A command's total can hide one filter that matched nothing.
pub(crate) fn unmatched_filters(command: &CommandSpec, output: &str) -> Vec<&'static str> {
    name_filters(command)
        .into_iter()
        .filter(|filter| {
            !output.lines().any(|line| {
                line.strip_prefix("test ")
                    .and_then(|rest| rest.strip_suffix(" ... ok"))
                    .is_some_and(|name| name.contains(*filter))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn spec(args: &'static [&'static str]) -> CommandSpec {
        CommandSpec {
            program: "cargo",
            args,
        }
    }

    #[test]
    fn one_matching_filter_cannot_cover_a_filter_that_matched_nothing() {
        let command = spec(&["test", "-p", "x", "--", "a::one", "b::two"]);
        let only_a =
            "running 1 test\ntest a::one::works ... ok\n\ntest result: ok. 1 passed; 0 failed\n";
        assert_eq!(unmatched_filters(&command, only_a), vec!["b::two"]);
        let both = "test a::one::works ... ok\ntest b::two::works ... ok\n";
        assert!(unmatched_filters(&command, both).is_empty());
        let failed = "test a::one::works ... ok\ntest b::two::works ... FAILED\n";
        assert_eq!(unmatched_filters(&command, failed), vec!["b::two"]);
    }

    #[test]
    fn filters_skip_the_package_flags_and_other_programs() {
        assert_eq!(
            name_filters(&spec(&["test", "-p", "xtask", "--lib", "x::y"])),
            vec!["x::y"]
        );
        assert!(name_filters(&spec(&["test", "-p", "xtask"])).is_empty());
        assert_eq!(
            name_filters(&spec(&["test", "--features", "user", "x::y"])),
            vec!["x::y"]
        );
        let other = CommandSpec {
            program: "bash",
            args: &["test", "a"],
        };
        assert!(name_filters(&other).is_empty());
    }
}
