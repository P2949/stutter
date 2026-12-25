//! The virtual keyboard of the isolated session. A uinput device is a kernel-wide input device: unless udev attaches it
//! to a seat of its own, the running compositor of seat0 picks it up and delivers its keys to the focused window. So no
//! event is ever written through it until the device's own udev record says it is attached to the isolated seat:
//!
//! * `DeviceInjector::new` takes the udev record of the created device and refuses unless it carries `ID_SEAT=<the
//!   isolated seat>`, which must be a seat other than `seat0` (a device with no `ID_SEAT` is on `seat0` by default);
//! * it also takes the `IsolatedSeat` attestation, so it cannot be built for the live session at all;
//! * a device that fails the check is never written to (the caller destroys it).
//!
//! `UinputDevice::create` is the only part that touches the kernel: it opens the node it is given and issues the
//! documented ioctl sequence. It is never called by this build (no sink is wired and it needs a session of its own to run
//! in); the request numbers and every other part are checked here without a device.

use std::{io::Write, os::fd::OwnedFd, path::Path};

use super::{Key, encode_key, isolated_seat::IsolatedSeat, seat_helper::Injector};

/// A created kernel device, destroyed when dropped.
pub struct UinputDevice {
    fd: OwnedFd,
}

impl UinputDevice {
    /// Create a keyboard on `node` (normally `/dev/uinput`) that can press exactly the keys a route may use. Only for a
    /// session of its own: the seat attestation is required, and the device must still pass `DeviceInjector::new`
    /// before anything is written through it.
    pub fn create(node: &Path, seat: &IsolatedSeat) -> Result<Self, &'static str> {
        let codes: Vec<u16> = Key::ALL.iter().map(|key| key.code()).collect();
        let name = format!("stutter-route-{}", seat.display());
        crate::syscall::uinput_keyboard(node, &codes, &name).map(|fd| Self { fd })
    }
}

impl UinputDevice {
    /// The kernel's own name (`inputN`) for this very device: what a udev record must name to be this device's.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "staged: the helper inside the isolated session asks for the name of the device it creates"
        )
    )]
    pub fn sysname(&self) -> Result<String, &'static str> {
        crate::syscall::uinput_sysname(&self.fd)
    }
}

impl Write for UinputDevice {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut file = std::fs::File::from(self.fd.try_clone()?);
        file.write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for UinputDevice {
    fn drop(&mut self) {
        crate::syscall::uinput_destroy(&self.fd);
    }
}

/// The seat a udev record (`E:` property lines) puts a device on: `ID_SEAT=`, or `seat0` when none is set.
pub fn udev_seat(record: &str) -> String {
    record
        .lines()
        .find_map(|line| line.strip_prefix("E:ID_SEAT="))
        .map_or_else(|| "seat0".to_owned(), |seat| seat.trim().to_owned())
}

/// Whether the name is the kernel's `inputN` form.
fn is_input_name(name: &str) -> bool {
    name.strip_prefix("input")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether the record's kernel path (`E:DEVPATH=`) has `sysname` as one of its components: the input device itself or one of
/// its children (the `eventN` node), never a device whose path merely contains the text.
fn udev_devpath_names(record: &str, sysname: &str) -> bool {
    record
        .lines()
        .find_map(|line| line.strip_prefix("E:DEVPATH="))
        .is_some_and(|path| path.trim().split('/').any(|part| part == sysname))
}

/// Writes key events to a device proven attached to the isolated seat.
pub struct DeviceInjector<W: Write, R: FnMut() -> Option<String>> {
    writer: W,
    /// Reads the device's udev record as it is now.
    record: R,
    seat: String,
    sysname: String,
}

/// Whether `record` is the record of the device `sysname` and puts it on `seat`.
fn on_seat(record: &str, seat: &str, sysname: &str) -> Result<(), &'static str> {
    // The record must be the created device's own: its kernel path names the `inputN` the kernel gave the device
    // (`UI_GET_SYSNAME`), so another device's record, with a seat that happens to be right, is refused.
    if !is_input_name(sysname) || !udev_devpath_names(record, sysname) {
        return Err("RecordNotTheCreatedDevices");
    }
    if udev_seat(record) != seat {
        return Err("DeviceNotOnTheIsolatedSeat");
    }
    Ok(())
}

impl<W: Write, R: FnMut() -> Option<String>> DeviceInjector<W, R> {
    /// `record` reads the device\'s own udev record. The seat it must be on is the attested seat's own (the game session's
    /// logind seat), never a name the caller supplies, and that seat is never `seat0` (the live session's).
    pub fn new(
        writer: W,
        seat: &IsolatedSeat,
        mut record: R,
        sysname: &str,
    ) -> Result<Self, &'static str> {
        let name = seat.seat();
        if name.is_empty() || name == "seat0" {
            return Err("IsolatedSeatNameIsTheLiveSeat");
        }
        on_seat(
            &record().ok_or("RecordNotTheCreatedDevices")?,
            name,
            sysname,
        )?;
        Ok(Self {
            writer,
            seat: name.to_owned(),
            sysname: sysname.to_owned(),
            record,
        })
    }
}

impl<W: Write, R: FnMut() -> Option<String>> Injector for DeviceInjector<W, R> {
    fn inject(&mut self, key: Key, down: bool) -> Result<(), &'static str> {
        // A device can be retagged or replaced after it was checked, and then its events reach another seat.
        let current = (self.record)().ok_or("RecordNotTheCreatedDevices")?;
        on_seat(&current, &self.seat, &self.sysname)?;
        self.writer
            .write_all(&encode_key(key, down))
            .and_then(|()| self.writer.flush())
            .map_err(|_| "InjectionFailed")
    }
}

#[cfg(test)]
#[path = "uinput_injector_tests.rs"]
mod tests;
