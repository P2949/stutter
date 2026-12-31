use super::*;

/// A minimal ELF64: a loaded segment covering the file, a dynamic section with one entry that
/// refers to `value`, and a program loader.
fn elf(tag: u64, value: &str, loader: &str) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x40 + 3 * 56];
    bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
    let dynamic = bytes.len() as u64;
    let strings = dynamic + 3 * 16;
    for (field, content) in [(DT_STRTAB, strings), (tag, 0), (DT_NULL, 0)] {
        bytes.extend(field.to_le_bytes());
        bytes.extend(content.to_le_bytes());
    }
    bytes.extend(value.as_bytes());
    bytes.push(0);
    let interp = bytes.len() as u64;
    bytes.extend(loader.as_bytes());
    bytes.push(0);
    let total = bytes.len() as u64;
    let mut put = |at: usize, value: u64, width: usize| {
        bytes[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
    };
    put(0x20, 0x40, 8);
    put(0x36, 56, 2);
    put(0x38, 3, 2);
    for (header, kind, offset, length) in [
        (0x40, PT_LOAD, 0, total),
        (0x78, PT_DYNAMIC, dynamic, 48),
        (0xb0, PT_INTERP, interp, total - interp),
    ] {
        put(header, kind, 4);
        put(header + 8, offset, 8);
        put(header + 16, offset, 8);
        put(header + 32, length, 8);
    }
    bytes
}

const LOADER: &str = "/nix/store/aaaa-glibc/lib/ld-linux-x86-64.so.2";

#[test]
fn immutable_libraries_are_accepted() {
    let search = "/nix/store/aaaa-glibc/lib:/nix/store/bbbb-gcc/lib";
    require_immutable_libraries(&elf(DT_RUNPATH, search, LOADER)).unwrap();
    require_immutable_libraries(&elf(DT_NEEDED, "libc.so.6", LOADER)).unwrap();
    require_immutable_libraries(&elf(DT_NULL, "", "/lib64/ld-linux-x86-64.so.2")).unwrap();
    require_immutable_libraries(b"#!/bin/sh\n").unwrap();
}

#[test]
fn a_search_path_an_account_could_create_is_refused() {
    for value in [
        "/home/user/checkout/outputs/out/lib:/nix/store/aaaa-glibc/lib",
        "/nix/store/aaaa-glibc/lib:/tmp/lib",
        "$ORIGIN/../lib",
        "/nix/store/../../home/user/lib",
        "/nix/store/aaaa-glibc/lib:",
        "",
    ] {
        for tag in [DT_RPATH, DT_RUNPATH] {
            let error = require_immutable_libraries(&elf(tag, value, LOADER)).unwrap_err();
            assert!(error.contains("search path"), "{value}: {error}");
        }
    }
}

#[test]
fn a_mutable_loader_dependency_or_audit_library_is_refused() {
    for loader in ["/home/user/ld.so", "/lib64/../home/user/ld.so"] {
        assert!(require_immutable_libraries(&elf(DT_NULL, "", loader)).is_err());
    }
    assert!(require_immutable_libraries(&elf(DT_NEEDED, "./libx.so", LOADER)).is_err());
    for tag in [DT_AUDIT, DT_DEPAUDIT] {
        assert!(require_immutable_libraries(&elf(tag, "libaudit.so", LOADER)).is_err());
    }
}

#[test]
fn a_truncated_elf_file_is_refused() {
    let whole = elf(DT_RUNPATH, "/nix/store/aaaa-glibc/lib", LOADER);
    assert!(require_immutable_libraries(&whole[..0x60]).is_err());
    assert!(require_immutable_libraries(&whole[..whole.len() - LOADER.len() - 4]).is_err());
}

#[test]
fn the_running_test_binary_parses() {
    let bytes = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    // Its verdict depends on the shell that linked it; it must be a verdict, not a parse error.
    if let Err(error) = require_immutable_libraries(&bytes) {
        assert!(error.contains("not immutable"), "{error}");
    }
}
