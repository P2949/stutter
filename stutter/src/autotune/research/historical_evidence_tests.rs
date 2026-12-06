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
