//! The device name the `Writer-Device:` trailer carries: the device's one name (`crate::device`,
//! the `workspace.device-name` setting, else the host name).

pub fn name() -> String {
    crate::device::name()
}
