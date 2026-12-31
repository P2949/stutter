//! Some of this project's binaries run as root, so the dynamic loader must never take code for
//! them from a directory an unprivileged account can create. A Nix development shell adds
//! `-rpath $out/lib`, which points into the checkout; this refuses that and every other library
//! location the file records outside the immutable store.

const PT_LOAD: u64 = 1;
const PT_DYNAMIC: u64 = 2;
const PT_INTERP: u64 = 3;
const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_STRTAB: u64 = 5;
const DT_RPATH: u64 = 15;
const DT_RUNPATH: u64 = 29;
const DT_DEPAUDIT: u64 = 0x6fff_fefb;
const DT_AUDIT: u64 = 0x6fff_fefc;
const STORE: &str = "/nix/store/";
/// Root-owned places a distribution outside Nix keeps its program loader.
const SYSTEM_LOADERS: [&str; 3] = ["/lib/", "/lib64/", "/usr/lib"];

/// Refuses an ELF file whose library search paths, path-named dependencies or program loader
/// are not immutable, or that asks for audit libraries. A file that is not ELF records none.
pub fn require_immutable_libraries(bytes: &[u8]) -> Result<(), String> {
    if !bytes.starts_with(b"\x7fELF") {
        return Ok(());
    }
    if bytes.get(4..6) != Some(&[2, 1]) {
        return Err("only little-endian 64-bit ELF is supported".to_owned());
    }
    let headers = number(bytes, 0x20, 8)?;
    let size = number(bytes, 0x36, 2)?;
    let count = number(bytes, 0x38, 2)?;
    let (mut loads, mut dynamic) = (Vec::new(), Vec::new());
    for index in 0..count {
        let at = add(headers, index * size)?;
        let offset = number(bytes, add(at, 8)?, 8)?;
        let address = number(bytes, add(at, 16)?, 8)?;
        let length = number(bytes, add(at, 32)?, 8)?;
        match number(bytes, at, 4)? {
            PT_LOAD => loads.push((address, offset, length)),
            PT_DYNAMIC => dynamic.push((offset, length)),
            PT_INTERP => {
                let loader = string(bytes, offset)?;
                let system = SYSTEM_LOADERS.iter().any(|root| loader.starts_with(root));
                if !(immutable(loader) || system && !traverses(loader)) {
                    return Err(refusal("program loader", loader));
                }
            }
            _ => {}
        }
    }
    for (start, length) in dynamic {
        check_dynamic(bytes, start, length, &loads)?;
    }
    Ok(())
}

fn check_dynamic(
    bytes: &[u8],
    start: u64,
    length: u64,
    loads: &[(u64, u64, u64)],
) -> Result<(), String> {
    let mut table = None;
    let (mut searches, mut needed) = (Vec::new(), Vec::new());
    for index in 0..length / 16 {
        let at = add(start, index * 16)?;
        let value = number(bytes, add(at, 8)?, 8)?;
        match number(bytes, at, 8)? {
            DT_NULL => break,
            DT_STRTAB => table = Some(value),
            DT_RPATH | DT_RUNPATH => searches.push(value),
            DT_NEEDED => needed.push(value),
            DT_AUDIT | DT_DEPAUDIT => return Err("the file asks for audit libraries".to_owned()),
            _ => {}
        }
    }
    if searches.is_empty() && needed.is_empty() {
        return Ok(());
    }
    let table = table.ok_or("a dynamic section without a string table")?;
    // The string table is given as a virtual address; the loading segment maps it to the file.
    let strings = loads
        .iter()
        .find_map(|&(address, offset, length)| {
            (table >= address && table - address < length).then(|| offset + (table - address))
        })
        .ok_or("the string table is outside every loaded segment")?;
    for offset in searches {
        // An empty entry means the current directory, so it is kept and refused.
        for entry in string(bytes, add(strings, offset)?)?.split(':') {
            if !immutable(entry) {
                return Err(refusal("library search path", entry));
            }
        }
    }
    for offset in needed {
        let name = string(bytes, add(strings, offset)?)?;
        if name.contains('/') && !immutable(name) {
            return Err(refusal("dependency", name));
        }
    }
    Ok(())
}

fn immutable(path: &str) -> bool {
    path.starts_with(STORE) && !traverses(path)
}

fn traverses(path: &str) -> bool {
    path.split('/').any(|part| part == "..")
}

fn refusal(what: &str, value: &str) -> String {
    format!(
        "its {what} {value:?} is not immutable: an account that can create it can run code as \
         root (rebuild after `cargo clean` in the current development shell)"
    )
}

fn string(bytes: &[u8], at: u64) -> Result<&str, String> {
    let tail = usize::try_from(at)
        .ok()
        .and_then(|at| bytes.get(at..))
        .ok_or("a string starts past the end of the file")?;
    let end = tail
        .iter()
        .position(|&byte| byte == 0)
        .ok_or("unterminated string")?;
    std::str::from_utf8(&tail[..end]).map_err(|_| "a string is not UTF-8".to_owned())
}

fn add(left: u64, right: u64) -> Result<u64, String> {
    left.checked_add(right)
        .ok_or_else(|| "ELF offset overflows".to_owned())
}

fn number(bytes: &[u8], at: u64, width: usize) -> Result<u64, String> {
    let field = usize::try_from(at)
        .ok()
        .and_then(|at| bytes.get(at..at.checked_add(width)?))
        .ok_or("ELF file is truncated")?;
    let mut value = [0u8; 8];
    value[..width].copy_from_slice(field);
    Ok(u64::from_le_bytes(value))
}

#[cfg(test)]
#[path = "library_search_path_tests.rs"]
mod tests;
