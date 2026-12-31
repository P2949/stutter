//! amdgpu's `pp_power_profile_mode`: reading gives a table with the active row starred, writing
//! takes a row's index. Profiles are named in plans and snapshots, and stored as indexes in
//! rollback records.

use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
struct Row<'a> {
    index: u32,
    name: &'a str,
    active: bool,
}

fn rows(table: &str) -> impl Iterator<Item = Row<'_>> {
    table.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        let index = words.next()?.parse().ok()?;
        let word = words.next()?;
        let name = word.trim_end_matches([':', '*']);
        let named = name.bytes().any(|b| b.is_ascii_uppercase())
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
        let active = word.contains('*') || words.next().is_some_and(|next| next.starts_with('*'));
        named.then_some(Row {
            index,
            name,
            active,
        })
    })
}

/// The name of the starred row, `None` when this is not a profile table.
pub(crate) fn active_profile(table: &str) -> Option<String> {
    rows(table)
        .find(|row| row.active)
        .map(|row| row.name.to_owned())
}

pub(super) fn active_index(table: &str) -> Option<String> {
    rows(table)
        .find(|row| row.active)
        .map(|row| row.index.to_string())
}

pub(super) fn index_of(table: &str, name: &str) -> Option<String> {
    rows(table)
        .find(|row| row.name == name)
        .map(|row| row.index.to_string())
}

pub(super) fn is_profile_file(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == "pp_power_profile_mode")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPACED: &str = "PROFILE_INDEX(NAME) CLOCK_TYPE(NAME) FPS\n 0 BOOTUP_DEFAULT :\n                    0(       GFXCLK)       0\n 1 3D_FULL_SCREEN *:\n                    0(       GFXCLK)       0\n";
    const JOINED: &str =
        "NUM        MODE_NAME BUSY_SET_POINT\n  0 BOOTUP_DEFAULT*:\n  1 3D_FULL_SCREEN :\n";

    #[test]
    fn both_kernel_layouts_give_the_starred_row_and_each_index() {
        assert_eq!(active_profile(SPACED).as_deref(), Some("3D_FULL_SCREEN"));
        assert_eq!(active_index(SPACED).as_deref(), Some("1"));
        assert_eq!(active_profile(JOINED).as_deref(), Some("BOOTUP_DEFAULT"));
        assert_eq!(index_of(JOINED, "3D_FULL_SCREEN").as_deref(), Some("1"));
        assert_eq!(index_of(JOINED, "VR"), None);
    }

    /// Read from a Radeon RX 7000 card: the header, two clock rows under every profile, and trailing blanks.
    const CAPTURED: &str =
        include_str!("../../../tests/fixtures/gpu_power/smu13_pp_power_profile_mode.txt");

    #[test]
    fn a_table_captured_from_a_card_gives_its_active_row_and_indexes() {
        assert_eq!(active_profile(CAPTURED).as_deref(), Some("BOOTUP_DEFAULT"));
        assert_eq!(active_index(CAPTURED).as_deref(), Some("0"));
        assert_eq!(index_of(CAPTURED, "3D_FULL_SCREEN").as_deref(), Some("1"));
        assert_eq!(index_of(CAPTURED, "WINDOW_3D").as_deref(), Some("7"));
        assert_eq!(rows(CAPTURED).count(), 8);
    }

    #[test]
    fn text_that_is_not_a_table_has_no_active_profile() {
        assert_eq!(active_profile("3D_FULL_SCREEN\n"), None);
        assert_eq!(active_profile(""), None);
    }
}
