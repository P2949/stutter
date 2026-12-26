//! Evidence checks of the historical settlement: forged claims, changed populations and stray tries (Audit 31 section 1).
use super::*;

fn attempt_dir(fx: &Fixture) -> std::path::PathBuf {
    std::fs::read_dir(fx.campaign.join("dispatch"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
}

#[test]
fn forged_or_changed_claim_evidence_is_refused_and_a_receipt_that_no_longer_matches_is_not_trusted()
{
    type Forge = Box<dyn Fn(&std::path::Path)>;
    let forges: Vec<(&str, Forge)> = vec![
        (
            "foreign claim marker",
            Box::new(|dir| {
                let used = std::fs::read_dir(dir)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|p| {
                        p.file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .starts_with("used-")
                    })
                    .unwrap();
                std::fs::remove_file(&used).unwrap();
                write_private(&used, b"claimed-by-dispatcher");
            }),
        ),
        (
            "empty claim marker",
            Box::new(|dir| {
                let used = std::fs::read_dir(dir)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|p| {
                        p.file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .starts_with("used-")
                    })
                    .unwrap();
                std::fs::remove_file(&used).unwrap();
                write_private(&used, b"");
            }),
        ),
        (
            "missing ticket",
            Box::new(|dir| {
                let ticket = std::fs::read_dir(dir)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|p| {
                        p.file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .starts_with("ticket-")
                    })
                    .unwrap();
                std::fs::remove_file(ticket).unwrap();
            }),
        ),
        (
            "extra ticket",
            Box::new(|dir| {
                write_private(&dir.join(format!("ticket-{}.json", "c".repeat(64))), b"{}");
            }),
        ),
    ];
    for (what, forge) in forges {
        let fx = historical();
        forge(&attempt_dir(&fx));
        assert!(
            settle_with(&fx, Now::quiet()).is_err(),
            "{what} must refuse settlement"
        );
        assert!(
            !tree(&fx.study)
                .iter()
                .any(|(name, _)| name.ends_with(RECEIPT)),
            "{what} must seal nothing"
        );
    }
    // A sealed receipt stops verifying once the evidence it recorded changes.
    let fx = historical();
    settle_with(&fx, Now::quiet()).unwrap();
    write_private(&attempt_dir(&fx).join("stray-file"), b"x");
    assert!(verify_receipt(&open(&fx.lease_path), &fx.study, fx.uid).is_err());
}

#[test]
fn a_try_that_is_neither_the_adopted_one_nor_sealed_is_not_spoken_for() {
    let fx = historical();
    let stray = fx.campaign.join("dispatch").join("0009");
    std::fs::create_dir(&stray).unwrap();
    private(&stray);
    let error = format!("{:#}", settle_with(&fx, Now::quiet()).unwrap_err());
    assert!(
        error.contains("neither the adopted one nor sealed"),
        "{error}"
    );
    assert!(
        !tree(&fx.study)
            .iter()
            .any(|(name, _)| name.ends_with(RECEIPT))
    );
}

#[test]
fn an_interrupted_historical_retirement_finishes_only_for_the_chain_generation_it_recorded() {
    use crate::autotune::research::lease_inspect::campaign_retire::{
        finish_interrupted, retire_historical,
    };
    let fx = historical();
    settle_with(&fx, Now::quiet()).unwrap();
    retire_historical(&fx.lease_path, &fx.study, fx.uid, None).unwrap();
    let parent = fx.lease_path.parent().unwrap().to_owned();
    let record = std::fs::read_dir(&parent)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains(".retiring-"))
        .unwrap();
    let original = std::fs::read(&record).unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&original).unwrap();
    assert!(value["archive_head_sha256"].is_string());
    // A crash left it prepared: the same record finishes, a record for another chain generation does not.
    value["state"] = "prepared".into();
    write_private(&record, &serde_json::to_vec(&value).unwrap());
    // (The record is replaced atomically by the module; here the test rewrites its bytes in place.)
    assert!(finish_interrupted(&fx.lease_path, fx.uid).unwrap());
    value["state"] = "prepared".into();
    value["archive_head_sha256"] = "0".repeat(64).into();
    write_private(&record, &serde_json::to_vec(&value).unwrap());
    assert!(finish_interrupted(&fx.lease_path, fx.uid).is_err());
}

#[test]
fn a_historical_retirement_stays_bound_to_the_receipt_beside_its_study() {
    use crate::autotune::research::lease_inspect::campaign_retire::{
        retire_historical, verify_historical_bindings,
    };
    let fx = historical();
    settle_with(&fx, Now::quiet()).unwrap();
    retire_historical(&fx.lease_path, &fx.study, fx.uid, None).unwrap();
    assert!(verify_historical_bindings(&fx.lease_path, &fx.study, fx.uid).is_ok());
    // Another study root's receipt is not this retirement's evidence.
    let other = tempfile::tempdir().unwrap();
    private(other.path());
    assert!(verify_historical_bindings(&fx.lease_path, other.path(), fx.uid).is_err());
    // A record bound to different evidence no longer verifies.
    let parent = fx.lease_path.parent().unwrap().to_owned();
    let record = std::fs::read_dir(&parent)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains(".retiring-"))
        .unwrap();
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    value["binding_sha256"] = "0".repeat(64).into();
    write_private(&record, &serde_json::to_vec(&value).unwrap());
    assert!(verify_historical_bindings(&fx.lease_path, &fx.study, fx.uid).is_err());
}

#[test]
fn a_weaker_historical_retirement_record_is_refused_until_requalified_never_read_as_less_proof() {
    use crate::autotune::research::lease_inspect::campaign_retire::{
        finish_interrupted, retire_historical, verify_historical_bindings,
    };
    for strip in ["binding_sha256", "archive_head_sha256", "schema_version"] {
        let fx = historical();
        settle_with(&fx, Now::quiet()).unwrap();
        retire_historical(&fx.lease_path, &fx.study, fx.uid, None).unwrap();
        let parent = fx.lease_path.parent().unwrap().to_owned();
        let record = std::fs::read_dir(&parent)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().contains(".retiring-"))
            .unwrap();
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        assert_eq!(
            value["schema_version"], 2,
            "a new record carries its full proof"
        );
        if strip == "schema_version" {
            value["schema_version"] = 1.into();
        } else {
            value.as_object_mut().unwrap().remove(strip);
        }
        write_private(&record, &serde_json::to_vec(&value).unwrap());
        let error = verify_historical_bindings(&fx.lease_path, &fx.study, fx.uid).unwrap_err();
        assert!(
            format!("{error:#}").contains("HistoricalRetirementRecordIncomplete"),
            "{strip}: {error:#}"
        );
        assert!(
            finish_interrupted(&fx.lease_path, fx.uid).is_err(),
            "{strip}"
        );
    }
}

#[test]
fn a_study_root_renumbered_by_a_later_boot_is_still_the_campaigns_root() {
    use crate::autotune::research::lease_inspect::campaign_retire::{
        retire_historical, verify_historical_bindings,
    };
    // btrfs hands out device numbers at mount time, so the recorded one need not be the one seen now.
    let fx = fixture_numbered(OLD_BOOT, OLD_BOOT, false, 1);
    settle_with(&fx, Now::quiet()).unwrap();
    // The campaign recorded no filesystem and the device number differs: a copy could not be told from it.
    let refused = retire_historical(&fx.lease_path, &fx.study, fx.uid, None).unwrap_err();
    let filesystem = crate::syscall::filesystem_id(std::os::fd::AsFd::as_fd(
        &std::fs::File::open(&fx.study).unwrap(),
    ))
    .unwrap();
    assert!(
        format!("{refused:#}").contains(&format!("\"{filesystem:x}\"")),
        "{refused:#}"
    );
    assert!(retire_historical(&fx.lease_path, &fx.study, fx.uid, Some(filesystem ^ 1)).is_err());
    // The owner names the filesystem of the genuine study root.
    retire_historical(&fx.lease_path, &fx.study, fx.uid, Some(filesystem)).unwrap();
    verify_historical_bindings(&fx.lease_path, &fx.study, fx.uid).unwrap();
    // A copy of the study elsewhere is another directory, whatever its contents.
    let copy = tempfile::tempdir().unwrap();
    private(copy.path());
    let campaign = copy.path().join(fx.campaign.file_name().unwrap());
    let copied = std::process::Command::new("cp")
        .arg("-a")
        .args([&fx.campaign, &campaign])
        .status()
        .unwrap();
    assert!(copied.success());
    let error = verify_historical_bindings(&fx.lease_path, copy.path(), fx.uid).unwrap_err();
    assert!(
        error.to_string().contains("not the one the campaign named"),
        "{error:#}"
    );
}

#[test]
fn a_later_boot_knows_the_study_root_by_inode_owner_and_mode_but_not_device_number() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let root = tempfile::tempdir().unwrap();
    private(root.path());
    let meta = std::fs::metadata(root.path()).unwrap();
    let identity = crate::autotune::research::StudyRootIdentity {
        device: meta.dev() + 1,
        inode: meta.ino(),
    };
    assert!(identity.is_root_after_reboot(&meta, meta.uid()));
    assert!(!identity.is_root_after_reboot(&meta, meta.uid() + 1));
    let other = crate::autotune::research::StudyRootIdentity {
        inode: meta.ino() + 1,
        ..identity
    };
    assert!(!other.is_root_after_reboot(&meta, meta.uid()));
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
    assert!(!identity.is_root_after_reboot(&std::fs::metadata(root.path()).unwrap(), meta.uid()));
}
