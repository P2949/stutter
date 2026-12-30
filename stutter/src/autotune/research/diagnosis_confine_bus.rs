//! D2's three requests to the authenticated user manager: which unit holds a process, what CPUs the unit is restricted
//! to, and restrict it (`SetUnitProperties`, runtime only). Nothing else is asked and no thread is touched.

use std::path::PathBuf;

use super::{UnitCpuPort, UnitCpus};
use crate::{
    autotune::research::{
        user_launcher::{array, property},
        user_manager_port::{BusFault, ManagerBus},
    },
    integrations::dbus::{Value, Writer},
};

const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const MANAGER_INTERFACE: &str = "org.freedesktop.systemd1.Manager";
const UNIT_INTERFACE: &str = "org.freedesktop.systemd1.Unit";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const NO_SUCH_UNIT: &str = "org.freedesktop.systemd1.NoSuchUnit";

pub(crate) struct DbusUnitCpus<B: ManagerBus> {
    bus: B,
    /// The user manager's own control group controllers: what it can restrict at all.
    controllers: PathBuf,
}

/// The CPU set as systemd sends it: bit `j` of byte `i` is CPU `8i + j`.
fn mask_of(cpus: &[u32]) -> Vec<u8> {
    let mut mask = vec![0u8; cpus.iter().max().map_or(0, |cpu| *cpu as usize / 8 + 1)];
    for &cpu in cpus {
        mask[cpu as usize / 8] |= 1 << (cpu % 8);
    }
    mask
}

fn bytes_of(value: Value) -> anyhow::Result<Vec<u8>> {
    let Value::Array(values) = value else {
        anyhow::bail!("expected a byte array");
    };
    values
        .into_iter()
        .map(|value| match value {
            Value::Byte(byte) => Ok(byte),
            _ => anyhow::bail!("expected a byte array"),
        })
        .collect()
}

impl<B: ManagerBus> DbusUnitCpus<B> {
    pub(crate) fn new(bus: B, uid: u32) -> Self {
        Self {
            bus,
            controllers: PathBuf::from(format!(
                "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/cgroup.controllers"
            )),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_controllers(mut self, path: PathBuf) -> Self {
        self.controllers = path;
        self
    }

    fn manager(
        &mut self,
        member: &str,
        signature: &str,
        body: &Writer,
    ) -> Result<Vec<Value>, BusFault> {
        self.bus.call(
            MANAGER_PATH,
            MANAGER_INTERFACE,
            member,
            signature,
            &body.buf,
        )
    }

    fn property(&mut self, path: &str, interface: &str, name: &str) -> anyhow::Result<Value> {
        let mut body = Writer::default();
        body.string(interface);
        body.string(name);
        let values = self
            .bus
            .call(path, PROPERTIES, "Get", "ss", &body.buf)
            .map_err(|fault| anyhow::anyhow!("unit property query failed: {fault:?}"))?;
        match values.into_iter().next() {
            Some(Value::Variant(inner)) => Ok(*inner),
            _ => anyhow::bail!("unexpected unit property reply"),
        }
    }

    fn string_property(
        &mut self,
        path: &str,
        interface: &str,
        name: &str,
    ) -> anyhow::Result<String> {
        match self.property(path, interface, name)? {
            Value::Str(text) => Ok(text),
            _ => anyhow::bail!("unexpected {name} type"),
        }
    }
}

impl<B: ManagerBus + Send> UnitCpuPort for DbusUnitCpus<B> {
    fn unit_of(&mut self, pid: u32) -> anyhow::Result<String> {
        let mut body = Writer::default();
        body.u32(pid);
        let values = self
            .manager("GetUnitByPID", "u", &body)
            .map_err(|fault| anyhow::anyhow!("unit of process query failed: {fault:?}"))?;
        let [Value::Path(path)] = values.as_slice() else {
            anyhow::bail!("unexpected unit lookup reply");
        };
        self.string_property(path, UNIT_INTERFACE, "Id")
    }

    fn read(&mut self, unit: &str) -> anyhow::Result<Option<UnitCpus>> {
        let mut body = Writer::default();
        body.string(unit);
        let values = match self.manager("GetUnit", "s", &body) {
            Ok(values) => values,
            Err(BusFault::Remote(error)) if error == NO_SUCH_UNIT => return Ok(None),
            Err(fault) => anyhow::bail!("unit lookup failed: {fault:?}"),
        };
        let [Value::Path(path)] = values.as_slice() else {
            anyhow::bail!("unexpected unit lookup reply");
        };
        let invocation = bytes_of(self.property(path, UNIT_INTERFACE, "InvocationID")?)?;
        anyhow::ensure!(
            invocation.iter().any(|byte| *byte != 0),
            "the unit has no invocation"
        );
        let kind = match unit.rsplit_once('.') {
            Some((_, "scope")) => "org.freedesktop.systemd1.Scope",
            _ => anyhow::bail!("not a scope"),
        };
        let mask = bytes_of(self.property(path, kind, "AllowedCPUs")?)?;
        let allowed = (0..mask.len() * 8)
            .filter(|cpu| mask[cpu / 8] & (1 << (cpu % 8)) != 0)
            .map(|cpu| cpu as u32)
            .collect();
        let cpuset = std::fs::read_to_string(&self.controllers)?
            .split_whitespace()
            .any(|controller| controller == "cpuset");
        Ok(Some(UnitCpus {
            invocation: invocation
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            allowed,
            cpuset,
        }))
    }

    fn write(&mut self, unit: &str, cpus: &[u32]) -> anyhow::Result<()> {
        let mask = mask_of(cpus);
        let mut body = Writer::default();
        body.string(unit);
        body.bool(true);
        array(&mut body, 8, |writer| {
            property(writer, "AllowedCPUs", "ay", |writer| {
                array(writer, 1, |writer| {
                    for &byte in &mask {
                        writer.u8(byte);
                    }
                });
            });
        });
        self.manager("SetUnitProperties", "sba(sv)", &body)
            .map(|_| ())
            .map_err(|fault| anyhow::anyhow!("setting the unit's CPUs failed: {fault:?}"))
    }
}

#[cfg(test)]
#[path = "diagnosis_confine_bus_tests.rs"]
mod tests;
