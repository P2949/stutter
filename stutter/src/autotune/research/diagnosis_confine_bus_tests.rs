use std::collections::VecDeque;

use super::*;
use crate::autotune::research::launch_txn::LaunchPermit;

type Call = (String, String, String, Vec<u8>);

struct Bus {
    calls: std::sync::Arc<std::sync::Mutex<Vec<Call>>>,
    replies: VecDeque<Result<Vec<Value>, BusFault>>,
}

impl ManagerBus for Bus {
    fn call(
        &mut self,
        path: &str,
        _interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
    ) -> Result<Vec<Value>, BusFault> {
        self.calls.lock().unwrap().push((
            path.to_owned(),
            member.to_owned(),
            signature.to_owned(),
            body.to_vec(),
        ));
        self.replies.pop_front().unwrap_or(Err(BusFault::Uncertain))
    }

    fn call_permitted(
        &mut self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &[u8],
        _: &mut LaunchPermit,
    ) -> Result<Vec<Value>, BusFault> {
        Err(BusFault::NotSent)
    }
}

fn port(
    replies: Vec<Result<Vec<Value>, BusFault>>,
) -> (
    DbusUnitCpus<Bus>,
    std::sync::Arc<std::sync::Mutex<Vec<Call>>>,
) {
    let calls = std::sync::Arc::default();
    let bus = Bus {
        calls: std::sync::Arc::clone(&calls),
        replies: replies.into(),
    };
    (DbusUnitCpus::new(bus, 1000), calls)
}

fn variant(value: Value) -> Result<Vec<Value>, BusFault> {
    Ok(vec![Value::Variant(Box::new(value))])
}

fn bytes(bytes: &[u8]) -> Value {
    Value::Array(bytes.iter().copied().map(Value::Byte).collect())
}

fn unit_path() -> Result<Vec<Value>, BusFault> {
    Ok(vec![Value::Path("/u".to_owned())])
}

#[test]
fn the_restriction_is_sent_as_a_runtime_allowed_cpus_property() {
    let (mut port, calls) = port(vec![Ok(Vec::new())]);
    port.write("a.scope", &[0, 1, 9]).unwrap();
    let calls = calls.lock().unwrap();
    let (path, member, signature, body) = &calls[0];
    assert_eq!(path, MANAGER_PATH);
    assert_eq!(member, "SetUnitProperties");
    assert_eq!(signature, "sba(sv)");
    // The name, `runtime` true, one (sv) entry holding the two-byte mask.
    let mut reader = crate::integrations::dbus::Reader::new(body);
    assert_eq!(reader.value("s").unwrap(), Value::Str("a.scope".to_owned()));
    assert_eq!(reader.value("b").unwrap(), Value::Bool(true));
    assert_eq!(
        reader.value("a(sv)").unwrap(),
        Value::Array(vec![Value::Struct(vec![
            Value::Str("AllowedCPUs".to_owned()),
            Value::Variant(Box::new(bytes(&[0b11, 0b10]))),
        ])])
    );
    assert!(mask_of(&[]).is_empty());
}

#[test]
fn a_unit_is_read_with_its_invocation_restriction_and_the_managers_controllers() {
    let dir = tempfile::tempdir().unwrap();
    let controllers = dir.path().join("cgroup.controllers");
    for (text, delegated) in [("cpu memory pids\n", false), ("cpuset cpu\n", true)] {
        std::fs::write(&controllers, text).unwrap();
        let (port, _) = port(vec![
            unit_path(),
            variant(bytes(&[0xab; 16])),
            variant(bytes(&[0b101])),
        ]);
        let unit = port
            .with_controllers(controllers.clone())
            .read("a.scope")
            .unwrap()
            .unwrap();
        assert_eq!(unit.invocation, "ab".repeat(16));
        assert_eq!(unit.allowed, [0, 2]);
        assert_eq!(unit.cpuset, delegated);
    }
}

#[test]
fn only_the_managers_own_answer_makes_a_unit_absent() {
    let absent = BusFault::Remote(NO_SUCH_UNIT.to_owned());
    assert_eq!(port(vec![Err(absent)]).0.read("a.scope").unwrap(), None);
    assert!(
        port(vec![Err(BusFault::Uncertain)])
            .0
            .read("a.scope")
            .is_err()
    );
    // An invocation of all zeroes names no run of the unit.
    let (mut port, _) = port(vec![unit_path(), variant(bytes(&[0; 16]))]);
    assert!(port.read("a.scope").is_err());
}
