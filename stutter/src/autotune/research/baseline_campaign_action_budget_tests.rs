use super::*;

#[test]
fn a_budget_record_that_understates_the_witnessed_sessions_is_refused_at_verification() {
    let mut run_of = campaign_with_an_action();
    run(&mut run_of);
    let path = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run_of.campaign)
    ))
    .unwrap();
    let study = std::fs::read_dir(path.join("studies"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.join(crate::autotune::research::action_coverage::ABSTENTION_RECORD)
                .is_file()
        })
        .expect("the action study");
    let verify = |run_of: &Campaign| {
        let results = run_of.results.path().to_path_buf();
        crate::autotune::research::child_verify::verify_children(
            &run_of.campaign,
            crate::syscall::geteuid(),
            &run_of.parent,
            &move |source| results.join(source.dir_name()),
        )
        .unwrap()
    };
    // As the campaign recorded it, the accounting is whole.
    assert!(verify(&run_of).budget_problem.is_none());
    // Lowering the active time the long child recorded below what its sealed sessions witnessed is caught.
    let budget = study.join("budget.json");
    let mut spent: crate::autotune::research::campaign_budget::Spent =
        serde_json::from_slice(&std::fs::read(&budget).unwrap()).unwrap();
    spent.active_seconds = 60;
    std::fs::set_permissions(&budget, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&budget, serde_json::to_vec(&spent).unwrap()).unwrap();
    let verified = verify(&run_of);
    assert!(
        verified
            .budget_problem
            .as_deref()
            .is_some_and(|problem| problem.starts_with("BudgetActiveSecondsUnderstated")),
        "{:?}",
        verified.budget_problem
    );
}
