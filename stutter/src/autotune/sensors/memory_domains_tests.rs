use std::fs;

use super::*;

fn put(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn a_numastat_counter_that_disappears_is_lost() {
    let dir = tempfile::tempdir().unwrap();
    put(
        dir.path(),
        "node/node0/numastat",
        "numa_hit 1\nlocal_node 1\n",
    );
    let mut sensor = NumaSensor::new(dir.path());
    sensor.start().unwrap();
    sensor.sample(1);
    put(dir.path(), "node/node0/numastat", "numa_hit 2\n");
    let reading = sensor.sample(2);
    assert_eq!(reading.lost, 1);
    assert_eq!(reading.values["numa_hit_delta"], 1.0);
    assert!(matches!(sensor.health(), SensorHealth::Degraded(_)));
}

#[test]
fn a_resctrl_inventory_that_stops_reading_is_not_healthy() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "resctrl/info/L3/num_closids", "16\n");
    let mut sensor = ResctrlSensor::new(dir.path());
    sensor.start().unwrap();
    assert_eq!(sensor.sample(1).values["l3_closids"], 16.0);
    assert_eq!(sensor.health(), SensorHealth::Healthy);
    put(dir.path(), "resctrl/info/L3/num_closids", "unreadable\n");
    assert!(sensor.sample(2).values.is_empty());
    assert!(matches!(sensor.health(), SensorHealth::Failed(_)));
    put(dir.path(), "resctrl/info/L3/num_closids", "16\n");
    sensor.sample(3);
    assert_eq!(sensor.health(), SensorHealth::Healthy);
}
