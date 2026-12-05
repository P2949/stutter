use super::*;

#[test]
fn a_work_unit_definition_changes_with_the_owned_session_and_focus_configuration() {
    let rig = Rig::new();
    let config = rig.config(|_| {});
    let base = driver_from(&config, uid()).unwrap().definition().unwrap();

    let focus_changed = rig.config(|value| {
        value["focus_probe"]["sway_socket"] = rig
            .dir
            .path()
            .join("another-sway.sock")
            .to_string_lossy()
            .to_string()
            .into();
    });
    let focus_definition = driver_from(&focus_changed, uid())
        .unwrap()
        .definition()
        .unwrap();
    assert_ne!(base, focus_definition);

    let process_changed = rig.config(|value| {
        value["owned_processes"] = serde_json::json!([{
            "argv": [std::env::current_exe().unwrap(), "--version"],
            "wait_for": null
        }]);
    });
    let process_definition = driver_from(&process_changed, uid())
        .unwrap()
        .definition()
        .unwrap();
    assert_ne!(base, process_definition);
    assert_ne!(focus_definition, process_definition);
}
