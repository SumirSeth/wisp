//! Bluetooth: radio state and paired devices.

use windows::{
    Devices::{
        Bluetooth::{BluetoothDevice, BluetoothLEDevice},
        Enumeration::DeviceInformation,
        Radios::RadioKind,
    },
    Foundation::IPropertyValue,
    Win32::{
        Devices::{
            DeviceAndDriverInstallation::{
                DIGCF_ALLCLASSES, DIGCF_PRESENT, GUID_DEVCLASS_BLUETOOTH, HDEVINFO, SP_DEVINFO_DATA,
                SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDevicePropertyW,
            },
            Properties::{DEVPKEY_Device_ContainerId, DEVPROP_TYPE_BYTE, DEVPROP_TYPE_GUID, DEVPROPTYPE},
        },
        Foundation::DEVPROPKEY,
    },
    core::{GUID, HSTRING, Interface, PCWSTR, w},
};
use windows_collections::IIterable;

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
    pub container: Option<GUID>,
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
    const LMP_VERSION: DEVPROPKEY = DEVPROPKEY {
        fmtid: GUID::from_u128(0xa92f26ca_eda7_4b1d_9db2_27b68aa5a2eb),
        pid: 4,
    };
    let mut found = None;
    each_node(Some(&GUID_DEVCLASS_BLUETOOTH), PCWSTR::null(), |set, node| {
        found = found.or(node_property::<1>(set, node, &LMP_VERSION, DEVPROP_TYPE_BYTE));
    });
    found.map(|[version]| version)
}

/// Battery levels by container. Windows keeps them on the device nodes, for
/// headsets and for Low Energy devices, and the last one stays after a device
/// disconnects. This property is not in its headers either.
fn batteries() -> Vec<(GUID, u32)> {
    const BATTERY: DEVPROPKEY = DEVPROPKEY {
        fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
        pid: 2,
    };
    let mut found = Vec::new();
    for enumerator in [w!("BTHENUM"), w!("BTHLE")] {
        each_node(None, enumerator, |set, node| {
            if let Some([level @ 0..=100]) = node_property(set, node, &BATTERY, DEVPROP_TYPE_BYTE)
                && let Some(container) = node_property(set, node, &DEVPKEY_Device_ContainerId, DEVPROP_TYPE_GUID)
            {
                // The bytes of a GUID as Windows lays it out.
                let container = unsafe { std::mem::transmute::<[u8; 16], GUID>(container) };
                found.push((container, u32::from(level)));
            }
        });
    }
    found
}

/// Calls `visit` for each device node that is present, of a class or of an
/// enumerator.
fn each_node(class: Option<&GUID>, enumerator: PCWSTR, mut visit: impl FnMut(HDEVINFO, &SP_DEVINFO_DATA)) {
    let every_class = if class.is_none() {
        DIGCF_ALLCLASSES
    } else {
        Default::default()
    };
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(
            class.map(std::ptr::from_ref),
            enumerator,
            None,
            DIGCF_PRESENT | every_class,
        ) else {
            return;
        };
        for index in 0.. {
            let mut node = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInfo(set, index, &mut node).is_err() {
                break;
            }
            visit(set, &node);
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
}

fn node_property<const N: usize>(
    set: HDEVINFO,
    node: &SP_DEVINFO_DATA,
    key: &DEVPROPKEY,
    wanted: DEVPROPTYPE,
) -> Option<[u8; N]> {
    let (mut kind, mut value) = (DEVPROPTYPE::default(), [0; N]);
    unsafe { SetupDiGetDevicePropertyW(set, node, key, &mut kind, Some(&mut value), None, 0) }.ok()?;
    (kind == wanted).then_some(value)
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
    let selectors = [
        BluetoothDevice::GetDeviceSelectorFromPairingState(true),
        BluetoothLEDevice::GetDeviceSelectorFromPairingState(true),
    ];
    let devices = selectors
        .into_iter()
        .filter_map(|selector| find(&selector.ok()?).ok())
        .flatten()
        .collect();
    let mut devices = model(devices);
    if devices.iter().any(|device| device.connected) {
        add_batteries(&mut devices, &batteries());
    }
    connected_cache().put(Instant::now(), names_of_connected(&devices));
    devices
}

fn add_batteries(devices: &mut [Device], levels: &[(GUID, u32)]) {
    for device in devices.iter_mut().filter(|device| device.connected) {
        let level = levels
            .iter()
            .find(|(container, _)| device.container == Some(*container));
        device.battery = level.map(|(_, level)| *level);
    }
}

const IS_CONNECTED: &str = "System.Devices.Aep.IsConnected";
/// `System.Devices.ContainerId` is empty for paired devices.
const CONTAINER: &str = "System.Devices.Aep.ContainerId";

/// The devices a selector matches. The properties come with the list, so
/// Windows is not asked about each device. One unknown name fails the lot.
fn find(selector: &HSTRING) -> windows::core::Result<Vec<Device>> {
    let properties: IIterable<HSTRING> = Vec::from([IS_CONNECTED, CONTAINER].map(HSTRING::from)).into();
    let found = DeviceInformation::FindAllAsyncAqsFilterAndAdditionalProperties(selector, &properties)?.join()?;
    let devices = found.into_iter().filter_map(|info| {
        let name = info.Name().map(|n| n.to_string()).unwrap_or_default();
        Some(Device {
            id: info.Id().ok()?.to_string(),
            // Windows names some LE halves of dual-mode devices "LE-<name>".
            name: name.strip_prefix("LE-").map(str::to_owned).unwrap_or(name),
            connected: value(&info, IS_CONNECTED).is_some_and(|v| v.GetBoolean().unwrap_or(false)),
            battery: None,
            container: value(&info, CONTAINER)
                .and_then(|v| v.GetGuid().ok())
                .filter(|id| *id != GUID::zeroed()),
            audio_id: None,
        })
    });
    Ok(devices.collect())
}

fn value(info: &DeviceInformation, key: &str) -> Option<IPropertyValue> {
    info.Properties().ok()?.Lookup(&HSTRING::from(key)).ok()?.cast().ok()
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

#[cfg(test)]
mod tests {
    use super::*;
    fn device(id: &str, container: u128, connected: bool) -> Device {
        Device {
            id: id.into(),
            name: "Headphones".into(),
            connected,
            battery: None,
            container: Some(GUID::from_u128(container)),
            audio_id: None,
        }
    }
    /// Windows refuses the whole list for one name it does not know. (#265)
    #[test]
    fn windows_knows_the_properties() {
        let selector = BluetoothDevice::GetDeviceSelectorFromPairingState(true).unwrap();
        find(&selector).unwrap();
    }
    #[test]
    fn only_connected_devices_show_a_battery() {
        let mut devices = [device("a", 1, true), device("b", 2, false), device("c", 3, true)];
        let levels = [(GUID::from_u128(2), 80), (GUID::from_u128(1), 60)];
        add_batteries(&mut devices, &levels);
        assert_eq!(devices.map(|device| device.battery), [Some(60), None, None]);
    }
    #[test]
    #[ignore = "reads this PC's devices"]
    fn devices_of_this_pc() {
        let start = Instant::now();
        let mut devices = devices();
        println!("{} devices in {:?}", devices.len(), start.elapsed());
        let start = Instant::now();
        let levels = batteries();
        println!(
            "{} batteries in {:?}, version {:?}",
            levels.len(),
            start.elapsed(),
            version()
        );
        super::super::bluetooth_audio::identify(&mut devices);
        for d in &mut devices {
            let connected = std::mem::replace(&mut d.connected, true);
            add_batteries(std::slice::from_mut(d), &levels);
            println!(
                "connected {connected}, sound {}, battery {:?}",
                d.audio_id.is_some(),
                d.battery
            );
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
