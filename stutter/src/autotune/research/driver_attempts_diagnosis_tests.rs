use super::*;

#[test]
fn contenders_share_the_games_cpus_and_the_separated_control_uses_only_other_physical_cores() {
    let online: Vec<u32> = (0..16).collect();
    // Two threads a core: CPU n and n+8.
    let siblings = |cpu: u32| vec![cpu % 8, cpu % 8 + 8];
    let game: Vec<u32> = (0..4).collect();
    let shared = case_cpus(DiagnosisCase::Contention, &game, &online, &siblings);
    assert!(!shared.is_empty() && shared.iter().all(|cpu| game.contains(cpu)));
    let apart = case_cpus(DiagnosisCase::Separated, &game, &online, &siblings);
    assert!(!apart.is_empty());
    assert!(
        apart.iter().all(|cpu| (4..8).contains(&(cpu % 8))),
        "never a sibling of a game CPU: {apart:?}"
    );
    // A game on one thread of every core leaves no separate core, though half the CPUs are unused by it.
    let every_core: Vec<u32> = (0..8).collect();
    assert!(case_cpus(DiagnosisCase::Separated, &every_core, &online, &siblings).is_empty());
    // Unknown topology is not a separate core.
    let unknown = |_: u32| Vec::new();
    assert!(case_cpus(DiagnosisCase::Separated, &game, &online, &unknown).is_empty());
    assert!(case_cpus(DiagnosisCase::GpuSaturated, &game, &online, &siblings).is_empty());
}
