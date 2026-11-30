use super::*;

#[test]
fn contenders_share_the_games_cpus_and_the_separated_control_uses_only_the_others() {
    let online: Vec<u32> = (0..16).collect();
    let game: Vec<u32> = (0..8).collect();
    let shared = case_cpus(DiagnosisCase::Contention, &game, &online);
    assert!(!shared.is_empty() && shared.iter().all(|cpu| game.contains(cpu)));
    let apart = case_cpus(DiagnosisCase::Separated, &game, &online);
    assert!(!apart.is_empty() && apart.iter().all(|cpu| !game.contains(cpu)));
    // A game allowed everywhere leaves the separated control nowhere to put a contender.
    assert!(case_cpus(DiagnosisCase::Separated, &online, &online).is_empty());
    assert!(case_cpus(DiagnosisCase::GpuSaturated, &game, &online).is_empty());
}
