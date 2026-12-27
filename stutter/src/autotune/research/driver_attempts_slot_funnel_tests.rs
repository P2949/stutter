use super::*;
use crate::autotune::research::{
    child_study::Profile,
    driver::FailureClass,
    driver_attempts::slot::LaunchFenceRefused,
    fault_matrix::dedicated_slots::{read_record, replay},
    funnel_driver::FunnelDriver,
    study_executor::{ProfileFailure, ProfileHook},
};

struct KeepProfiles;
impl ProfileHook for KeepProfiles {
    fn apply(&mut self, _: Profile) -> Result<bool, ProfileFailure> {
        Ok(false)
    }
    fn recover(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
    fn restore(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
}

fn every_study_decided(_: &ChildStudy) -> Option<&'static str> {
    Some("BlockedToReachTheSlotPhase")
}

fn slot_funnel(host: Host) -> (tempfile::TempDir, FunnelDriver, ResearchIntentV1) {
    let (root, attempts, parent) = production(host);
    let campaign = File::open(root.path()).unwrap();
    let funnel = FunnelDriver::new(
        &campaign,
        &parent,
        Box::new(KeepProfiles),
        attempts,
        every_study_decided,
        Default::default(),
    )
    .unwrap();
    (root, funnel, parent)
}

fn launch_dir(root: &tempfile::TempDir) -> std::path::PathBuf {
    root.path()
        .join("dedicated-slots")
        .join(format!("{CANCELLATION}.launch"))
}

#[test]
fn a_refusing_controller_fence_arms_and_launches_nothing_and_never_records_the_slot_as_ended() {
    let (root, mut funnel, parent) = slot_funnel(running_host(Some(target())));
    let mut asked = 0;
    let error = (0..50)
        .find_map(|_| {
            funnel
                .tick(&mut || {
                    asked += 1;
                    anyhow::bail!("campaign is not ready to launch")
                })
                .err()
        })
        .expect("the refusal never reached the controller");
    assert!(
        error.downcast_ref::<LaunchFenceRefused>().is_some(),
        "{error:#}"
    );
    assert_eq!(
        asked, 1,
        "the slot asked the controller's fence before arming"
    );
    // Nothing armed: no attempt directory, so no ticket, under the slot's dispatch directory.
    let dispatch = launch_dir(&root).join("dispatch");
    assert_eq!(std::fs::read_dir(&dispatch).unwrap().count(), 0);
    // A refusal is the controller's to handle, never the slot's terminal record.
    let campaign = File::open(root.path()).unwrap();
    assert!(
        read_record(&campaign, parent.uid, CANCELLATION)
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_slot_launches_once_behind_the_real_fence_moves_the_lease_and_survives_a_failed_record_write()
{
    use std::os::unix::fs::PermissionsExt;
    let (root, mut funnel, parent) = slot_funnel(running_host(Some(target())));
    let slots = root.path().join("dedicated-slots");
    let mut asked = 0;
    let mut steps = Vec::new();
    let mut write_failed = false;
    for _ in 0..500 {
        // Once the slot runs, its records directory refuses the terminal record once.
        if !funnel.is_quiescent() && !write_failed {
            std::fs::set_permissions(&slots, std::fs::Permissions::from_mode(0o500)).unwrap();
        }
        match funnel.tick(&mut || {
            asked += 1;
            Ok(())
        }) {
            Ok(Step::Done) => {
                steps.push("done");
                break;
            }
            Ok(Step::Running(_)) => steps.push("running"),
            Ok(Step::Sealed(_)) => steps.push("sealed"),
            Ok(_) => {}
            Err(_) => {
                assert!(!write_failed, "only the record write fails");
                write_failed = true;
                std::fs::set_permissions(&slots, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
    }
    assert!(write_failed, "the record write never failed");
    assert_eq!(asked, 1, "one launch, behind the controller's fence");
    assert!(
        steps.contains(&"running") && steps.contains(&"sealed"),
        "{steps:?}"
    );
    assert_eq!(steps.last(), Some(&"done"));
    let campaign = File::open(root.path()).unwrap();
    let record = read_record(&campaign, parent.uid, CANCELLATION)
        .unwrap()
        .unwrap();
    // The held outcome was recorded after the failure: executed, never "refused" or run again.
    assert_eq!(record.outcome, "executed", "{record:?}");
    assert_eq!(replay(&campaign, parent.uid, &parent), None);
}

#[test]
fn a_health_halt_mid_slot_settles_it_through_its_own_driver_before_the_campaign_stops() {
    let mut host = running_host(None);
    host.halt_after_launch = true;
    let (root, mut funnel, parent) = slot_funnel(host);
    let mut last = None;
    for _ in 0..100 {
        let step = funnel.tick(&mut || Ok(())).unwrap();
        if !matches!(step, Step::Waiting | Step::Running(_) | Step::Sealed(_)) {
            last = Some(step);
            break;
        }
    }
    assert!(
        matches!(last, Some(Step::Stopped(FailureClass::Health))),
        "{last:?}"
    );
    assert!(
        funnel.is_quiescent(),
        "nothing is owned once the campaign stops"
    );
    let campaign = File::open(root.path()).unwrap();
    let record = read_record(&campaign, parent.uid, CANCELLATION)
        .unwrap()
        .unwrap();
    assert_eq!(record.outcome, "failed", "{record:?}");
    assert_eq!(replay(&campaign, parent.uid, &parent), None);
}

/// DX-01: a dedicated slot is one try. A desktop interruption before the game is attested ends it; a second try would
/// run the case again and replay would reject the slot as retried.
#[test]
fn a_slot_interrupted_before_the_game_is_attested_is_never_retried() {
    let mut host = running_host(None);
    host.polls.push_front(Progress::Failed {
        class: FailureClass::Interrupted,
        code: "DesktopInterrupted".into(),
    });
    let (root, mut funnel, parent) = slot_funnel(host);
    for _ in 0..600 {
        if matches!(funnel.tick(&mut || Ok(())).unwrap(), Step::Done) {
            break;
        }
    }
    let campaign = File::open(root.path()).unwrap();
    let record = read_record(&campaign, parent.uid, CANCELLATION)
        .unwrap()
        .expect("the slot was recorded");
    assert_eq!(record.outcome, "failed", "{record:?}");
    assert_eq!(replay(&campaign, parent.uid, &parent), None, "{record:?}");
}
