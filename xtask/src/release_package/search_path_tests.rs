use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

/// A minimal ELF64: one loaded segment covering the file, a dynamic section and its strings.
fn elf(tag: u64, value: &str) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x40 + 2 * 56];
    bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
    let dynamic = bytes.len() as u64;
    let strings = dynamic + 3 * 16;
    for (at, field) in [(dynamic, DT_STRTAB), (dynamic + 16, tag)] {
        assert_eq!(at as usize, bytes.len());
        bytes.extend(field.to_le_bytes());
        let value = if field == DT_STRTAB { strings } else { 0 };
        bytes.extend(value.to_le_bytes());
    }
    bytes.extend([0u8; 16]);
    bytes.extend(value.as_bytes());
    bytes.push(0);
    let total = bytes.len() as u64;
    let mut put = |at: usize, value: u64, width: usize| {
        bytes[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
    };
    put(0x20, 0x40, 8);
    put(0x36, 56, 2);
    put(0x38, 2, 2);
    for (header, kind, offset, length) in
        [(0x40, PT_LOAD, 0, total), (0x78, PT_DYNAMIC, dynamic, 48)]
    {
        put(header, kind, 4);
        put(header + 8, offset, 8);
        put(header + 16, offset, 8);
        put(header + 32, length, 8);
    }
    bytes
}

fn check(bytes: &[u8]) -> anyhow::Result<()> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let binary = std::env::temp_dir().join(format!(
        "stutter-search-path-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&binary, bytes)?;
    let result = require_immutable_search_path(&binary);
    fs::remove_file(&binary)?;
    result
}

#[test]
fn store_only_search_paths_are_accepted() {
    check(&elf(
        DT_RUNPATH,
        "/nix/store/aaaa-glibc/lib:/nix/store/bbbb-gcc/lib",
    ))
    .unwrap();
    check(&elf(DT_NULL, "")).unwrap();
    check(b"#!/bin/sh\n").unwrap();
}

#[test]
fn a_search_path_an_account_could_create_is_refused() {
    for value in [
        "/home/user/checkout/outputs/out/lib:/nix/store/aaaa-glibc/lib",
        "/nix/store/aaaa-glibc/lib:/tmp/lib",
        "$ORIGIN/../lib",
        "/nix/store/../../home/user/lib",
        "/nix/store/aaaa-glibc/lib:",
    ] {
        for tag in [DT_RPATH, DT_RUNPATH] {
            let error = check(&elf(tag, value)).unwrap_err().to_string();
            assert!(error.contains("privileged worker"), "{value}: {error}");
        }
    }
}

#[test]
fn a_truncated_elf_file_is_refused() {
    let whole = elf(DT_RUNPATH, "/nix/store/aaaa-glibc/lib");
    assert!(check(&whole[..0x60]).is_err());
    assert!(check(&whole[..whole.len() - 4]).is_err());
}

#[test]
fn the_running_test_binary_parses() {
    let bytes = fs::read(std::env::current_exe().unwrap()).unwrap();
    search_path(&bytes).unwrap();
}
