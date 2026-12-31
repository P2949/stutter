//! The released binary runs as root in the privileged worker, so the dynamic loader must never
//! look for its libraries in a directory an unprivileged account can create. A Nix development
//! shell adds `-rpath $out/lib`, which points into the checkout; this gate refuses that and any
//! other search path outside the immutable store.
use std::{fs, path::Path};

use anyhow::{Context, bail, ensure};

const PT_LOAD: u64 = 1;
const PT_DYNAMIC: u64 = 2;
const DT_NULL: u64 = 0;
const DT_STRTAB: u64 = 5;
const DT_RPATH: u64 = 15;
const DT_RUNPATH: u64 = 29;
const STORE: &str = "/nix/store/";

/// Refuses a binary whose `DT_RPATH` or `DT_RUNPATH` names anything outside the store.
pub(crate) fn require_immutable_search_path(binary: &Path) -> anyhow::Result<()> {
    let bytes = fs::read(binary).with_context(|| format!("read {}", binary.display()))?;
    for entry in search_path(&bytes).with_context(|| format!("parse {}", binary.display()))? {
        ensure!(
            entry.starts_with(STORE) && !entry.split('/').any(|part| part == ".."),
            "{} searches {entry:?} for libraries: an account that can create that directory can \
             run code as the privileged worker",
            binary.display()
        );
    }
    Ok(())
}

/// Every library search directory the file records. A file that is not ELF records none.
fn search_path(bytes: &[u8]) -> anyhow::Result<Vec<String>> {
    if !bytes.starts_with(b"\x7fELF") {
        return Ok(Vec::new());
    }
    ensure!(
        bytes.get(4..6) == Some(&[2, 1]),
        "only little-endian 64-bit ELF is supported"
    );
    let headers = number(bytes, 0x20, 8)?;
    let size = number(bytes, 0x36, 2)?;
    let count = number(bytes, 0x38, 2)?;
    let mut loads = Vec::new();
    let mut dynamic = None;
    for index in 0..count {
        let at = add(headers, index * size)?;
        let segment = (
            number(bytes, add(at, 16)?, 8)?,
            number(bytes, add(at, 8)?, 8)?,
            number(bytes, add(at, 32)?, 8)?,
        );
        match number(bytes, at, 4)? {
            PT_LOAD => loads.push(segment),
            PT_DYNAMIC => dynamic = Some(segment),
            _ => {}
        }
    }
    let Some((_, start, length)) = dynamic else {
        return Ok(Vec::new());
    };
    let mut table = None;
    let mut wanted = Vec::new();
    for index in 0..length / 16 {
        let at = add(start, index * 16)?;
        let value = number(bytes, add(at, 8)?, 8)?;
        match number(bytes, at, 8)? {
            DT_NULL => break,
            DT_STRTAB => table = Some(value),
            DT_RPATH | DT_RUNPATH => wanted.push(value),
            _ => {}
        }
    }
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let table = table.context("a search path without a string table")?;
    // The string table is given as a virtual address; the loading segment maps it to the file.
    let Some(strings) = loads.iter().find_map(|&(address, offset, length)| {
        (table >= address && table - address < length).then(|| offset + (table - address))
    }) else {
        bail!("the string table is outside every loaded segment");
    };
    let mut entries = Vec::new();
    for offset in wanted {
        let tail = bytes
            .get(usize::try_from(add(strings, offset)?)?..)
            .context("a search path starts past the end of the file")?;
        let end = tail
            .iter()
            .position(|&byte| byte == 0)
            .context("unterminated search path")?;
        let value = std::str::from_utf8(&tail[..end]).context("search path is not UTF-8")?;
        // An empty entry means the current directory, so it is kept and refused.
        entries.extend(value.split(':').map(str::to_owned));
    }
    Ok(entries)
}

fn add(left: u64, right: u64) -> anyhow::Result<u64> {
    left.checked_add(right).context("ELF offset overflows")
}

fn number(bytes: &[u8], at: u64, width: usize) -> anyhow::Result<u64> {
    let at = usize::try_from(at)?;
    let field = at
        .checked_add(width)
        .and_then(|end| bytes.get(at..end))
        .context("ELF file is truncated")?;
    let mut value = [0u8; 8];
    value[..width].copy_from_slice(field);
    Ok(u64::from_le_bytes(value))
}

#[cfg(test)]
#[path = "search_path_tests.rs"]
mod tests;
