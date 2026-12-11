//! Bluetooth: radio state and paired devices.

use windows::Devices::{
    Bluetooth::{BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice},
    Enumeration::DeviceInformation,
    Radios::RadioKind,
};

use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::radio;

/// How long the names of connected devices are reused. The launcher reads
/// the state after every command and each time it opens, and the dock reads
/// it on a timer, while listing paired devices asks Windows about each one.
const CONNECTED_MAX_AGE: Duration = Duration::from_secs(5);

static CONNECTED: Mutex<Cached<Vec<String>>> = Mutex::new(Cached::new());

/// A reading kept for a while after it was taken.
struct Cached<T>(Option<(Instant, T)>);

impl<T: Clone> Cached<T> {
    const fn new() -> Self {
        Self(None)
    }

    /// The reading, if one was taken within `max_age` before `now`.
    fn get(&self, now: Instant, max_age: Duration) -> Option<T> {
        let (taken, value) = self.0.as_ref()?;
        (now.saturating_duration_since(*taken) < max_age).then(|| value.clone())
    }

    fn put(&mut self, now: Instant, value: T) {
        self.0 = Some((now, value));
    }

    fn clear(&mut self) {
        self.0 = None;
    }
}

fn connected_cache() -> std::sync::MutexGuard<'static, Cached<Vec<String>>> {
    CONNECTED.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub on: bool,
    /// Names of connected devices.
    pub connected: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub connected: bool,
    pub battery: Option<u32>,
    pub container: Option<windows::core::GUID>,
    pub audio_id: Option<String>,
}

/// `None` if the PC has no Bluetooth adapter.
pub fn state() -> Option<State> {
    let on = radio::is_on(RadioKind::Bluetooth)?;
    let connected = if on { connected_names() } else { Vec::new() };
    Some(State { on, connected })
}

/// Names of connected devices, from the last list if it is recent. The lock
/// is not held while Windows is asked, so no reader waits behind another.
fn connected_names() -> Vec<String> {
    let recent = connected_cache().get(Instant::now(), CONNECTED_MAX_AGE);
    recent.unwrap_or_else(|| names_of_connected(&devices()))
}

fn names_of_connected(devices: &[Device]) -> Vec<String> {
    devices
        .iter()
        .filter(|device| device.connected)
        .map(|device| device.name.clone())
        .collect()
}

/// The adapter's Bluetooth version ("5.4"), from the LMP version Device
/// Manager shows on its Advanced tab. Kept once known: the adapter stays.
pub fn version() -> Option<&'static str> {
    static KNOWN: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    if let Some(version) = KNOWN.get() {
        return Some(version);
    }
    let version = lmp_version().and_then(version_of_lmp)?;
    Some(KNOWN.get_or_init(|| version))
}

/// The version an LMP version stands for, from the core specification's table.
fn version_of_lmp(lmp: u8) -> Option<&'static str> {
    Some(match lmp {
        6 => "4.0",
        7 => "4.1",
        8 => "4.2",
        9 => "5.0",
        10 => "5.1",
        11 => "5.2",
        12 => "5.3",
        13 => "5.4",
        14 => "6.0",
        15 => "6.1",
        _ => return None,
    })
}

/// The LMP version on the adapter's own device node. The property is not in
/// Windows' headers; it is the one Device Manager reads.
fn lmp_version() -> Option<u8> {
    use windows::{
        Win32::{
            Devices::{
                DeviceAndDriverInstallation::{
                    DIGCF_PRESENT, GUID_DEVCLASS_BLUETOOTH, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
                    SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDevicePropertyW,
                },
                Properties::{DEVPROP_TYPE_BYTE, DEVPROPTYPE},
            },
            Foundation::DEVPROPKEY,
        },
        core::{GUID, PCWSTR},
    };
    const LMP_VERSION: DEVPROPKEY = DEVPROPKEY {
        fmtid: GUID::from_u128(0xa92f26ca_eda7_4b1d_9db2_27b68aa5a2eb),
        pid: 4,
    };
    unsafe {
        let set = SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_BLUETOOTH), PCWSTR::null(), None, DIGCF_PRESENT).ok()?;
        let mut found = None;
        for index in 0.. {
            let mut device = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInfo(set, index, &mut device).is_err() {
                break;
            }
            let (mut kind, mut value) = (DEVPROPTYPE::default(), [0u8; 1]);
            if SetupDiGetDevicePropertyW(set, &device, &LMP_VERSION, &mut kind, Some(&mut value), None, 0).is_ok()
                && kind == DEVPROP_TYPE_BYTE
            {
                found = Some(value[0]);
                break;
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        found
    }
}

pub fn set_power(on: bool) -> Result<(), String> {
    // Devices drop and return with the radio.
    forget_connected();
    radio::set(RadioKind::Bluetooth, "Bluetooth", on)
}

/// Makes the next `state` ask Windows again, after a change to what is
/// connected.
pub fn forget_connected() {
    connected_cache().clear();
}

/// Paired devices, classic and Low Energy, connected ones first. Always asks
/// Windows, and `state` reuses the answer for a few seconds.
pub fn devices() -> Vec<Device> {
    let mut devices = Vec::new();
    let classic = BluetoothDevice::GetDeviceSelectorFromPairingState(true);
    if let Ok(found) =
        classic.and_then(|s| DeviceInformation::FindAllAsyncAqsFilterAndAdditionalProperties(&s, &properties())?.join())
    {
        for info in found {
            let Ok(id) = info.Id() else { continue };
            let connected = BluetoothDevice::FromIdAsync(&id)
                .and_then(|op| op.join())
                .and_then(|d| d.ConnectionStatus())
                .is_ok_and(|s| s == BluetoothConnectionStatus::Connected);
            devices.push(Device {
                id: id.to_string(),
                battery: battery(&info),
                container: container(&info),
                audio_id: None,
                name: info.Name().map(|n| n.to_string()).unwrap_or_default(),
                connected,
            });
        }
    }
    let low_energy = BluetoothLEDevice::GetDeviceSelectorFromPairingState(true);
    if let Ok(found) = low_energy
        .and_then(|s| DeviceInformation::FindAllAsyncAqsFilterAndAdditionalProperties(&s, &properties())?.join())
    {
        for info in found {
            let Ok(id) = info.Id() else { continue };
            let connected = BluetoothLEDevice::FromIdAsync(&id)
                .and_then(|op| op.join())
                .and_then(|d| d.ConnectionStatus())
                .is_ok_and(|s| s == BluetoothConnectionStatus::Connected);
            let name = info.Name().map(|n| n.to_string()).unwrap_or_default();
            // Windows names some LE halves of dual-mode devices "LE-<name>".
            let name = name.strip_prefix("LE-").map(str::to_owned).unwrap_or(name);
            devices.push(Device {
                id: id.to_string(),
                name,
                connected,
                battery: battery(&info),
                container: container(&info),
                audio_id: None,
            });
        }
    }
    let devices = model(devices);
    connected_cache().put(Instant::now(), names_of_connected(&devices));
    devices
}

/// Merge dual-mode halves by physical identity, preserving distinct same-named devices.
pub fn model(devices: Vec<Device>) -> Vec<Device> {
    let mut merged: Vec<Device> = Vec::new();
    for device in devices.into_iter().filter(|d| !d.name.is_empty()) {
        if let Some(existing) = merged
            .iter_mut()
            .find(|d| d.id == device.id || (device.container.is_some() && d.container == device.container))
        {
            existing.connected |= device.connected;
            existing.battery = existing.battery.or(device.battery);
            existing.audio_id = existing.audio_id.take().or(device.audio_id);
        } else {
            merged.push(device);
        }
    }
    let mut devices = merged;
    devices.retain(|d| !d.name.is_empty());
    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    devices
}

fn battery(info: &DeviceInformation) -> Option<u32> {
    use windows::{Foundation::IPropertyValue, core::Interface};
    let properties = info.Properties().ok()?;
    ["System.Devices.BatteryLifePercent", "System.Devices.BatteryLife"]
        .into_iter()
        .find_map(|key| {
            let value = properties
                .Lookup(&windows::core::HSTRING::from(key))
                .ok()?
                .cast::<IPropertyValue>()
                .ok()?;
            value
                .GetUInt32()
                .ok()
                .or_else(|| value.GetUInt8().ok().map(u32::from))
                .filter(|v| *v <= 100)
        })
}

fn properties() -> windows_collections::IIterable<windows::core::HSTRING> {
    [
        "System.Devices.BatteryLifePercent",
        "System.Devices.BatteryLife",
        "System.Devices.ContainerId",
    ]
    .into_iter()
    .map(windows::core::HSTRING::from)
    .collect::<Vec<_>>()
    .into()
}
fn container(info: &DeviceInformation) -> Option<windows::core::GUID> {
    use windows::{Foundation::IPropertyValue, core::Interface};
    info.Properties()
        .ok()?
        .Lookup(&windows::core::HSTRING::from("System.Devices.ContainerId"))
        .ok()?
        .cast::<IPropertyValue>()
        .ok()?
        .GetGuid()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn device(id: &str, container: u128, connected: bool) -> Device {
        Device {
            id: id.into(),
            name: "Headphones".into(),
            connected,
            battery: None,
            container: Some(windows::core::GUID::from_u128(container)),
            audio_id: None,
        }
    }
    #[test]
    fn merges_dual_mode_but_keeps_same_named_hardware() {
        let mut le = device("le", 1, true);
        le.battery = Some(72);
        let devices = model(vec![device("classic", 1, false), device("other", 2, false), le]);
        assert_eq!(devices.len(), 2);
        assert!(devices[0].connected);
        assert_eq!(devices[0].battery, Some(72));
    }
    #[test]
    fn a_reading_is_reused_until_it_ages_or_is_cleared() {
        let max_age = Duration::from_secs(5);
        let taken = Instant::now();
        let mut cached = Cached::new();
        assert_eq!(cached.get(taken, max_age), None::<Vec<String>>);
        cached.put(taken, vec!["Headphones".to_owned()]);
        let young = taken + Duration::from_secs(4);
        assert_eq!(cached.get(young, max_age), Some(vec!["Headphones".to_owned()]));
        assert_eq!(cached.get(taken + max_age, max_age), None);
        // A newer reading replaces it and starts its own age.
        cached.put(young, Vec::new());
        assert_eq!(cached.get(taken + max_age, max_age), Some(Vec::new()));
        cached.clear();
        assert_eq!(cached.get(young, max_age), None);
    }
    #[test]
    fn only_connected_devices_are_named() {
        let devices = [device("a", 1, true), device("b", 2, false)];
        assert_eq!(names_of_connected(&devices), ["Headphones"]);
    }
    #[test]
    fn missing_container_never_merges_by_name() {
        let mut a = device("a", 1, false);
        a.container = None;
        let mut b = device("b", 1, false);
        b.container = None;
        assert_eq!(model(vec![a, b]).len(), 2);
    }
}

#[cfg(test)]
mod version_tests {
    #[test]
    fn lmp_versions_name_the_bluetooth_version() {
        assert_eq!(
            [6, 9, 12, 13, 14].map(super::version_of_lmp),
            [Some("4.0"), Some("5.0"), Some("5.3"), Some("5.4"), Some("6.0")]
        );
        assert_eq!(
            [0, 5, 200].map(super::version_of_lmp),
            [None; 3],
            "older and unknown numbers name none"
        );
    }
}
