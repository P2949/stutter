use super::super::*;

struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The kernel narrows a requested mask to the CPUs the task may use. What it narrowed to is still
/// Stutter's change, so a failed apply must put the original back rather than take the narrowed
/// mask for someone else's.
#[test]
fn a_mask_the_kernel_clamped_is_restored_when_the_apply_fails() {
    let root = crate::test_support::TestRoot::new("clamped-apply");
    let child = Child(
        std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap(),
    );
    let tid = child.0.id().into();
    let original = crate::affinity::read_allowed_mask(tid).unwrap();
    let first = original.to_range_string();
    let first = first.split([',', '-']).next().unwrap();
    assert_ne!(original.to_range_string(), first, "needs two allowed CPUs");
    // CPU 1023 does not exist here, so the kernel keeps only the first.
    let profile = Profile {
        name: "clamped".into(),
        rules: vec![ProfileRule {
            affinity: Some(crate::affinity::CpuMask::parse(&format!("{first},1023")).unwrap()),
            nice: None,
            ionice: None,
            match_class: vec![],
            match_comm: vec![crate::process_tree::CompiledPattern::new("/.*/".into()).unwrap()],
        }],
    };

    let error = apply_managed_profile_to_tree_at_path(
        child.0.id(),
        &profile,
        false,
        false,
        &root.join("restore.json"),
    )
    .unwrap_err();

    assert!(format!("{error:#}").contains("clamped"), "{error:#}");
    assert_eq!(crate::affinity::read_allowed_mask(tid).unwrap(), original);
}
