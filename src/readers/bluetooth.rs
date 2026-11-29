//! Bluetooth battery reader via Windows PnP device properties (`DEVPKEY_Bluetooth_Battery`).
//!
//! Polls present `BTHENUM\` and `BTHLE\` (plus `BTHLEDEVICE\`) device nodes every 60 s and on
//! `RescanSignal`, reads the Windows-maintained battery percentage property, groups nodes by
//! `DEVPKEY_Device_ContainerId`, and emits `Seen` + `Reading` messages. Devices without a valid
//! battery property are ignored completely.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GETIDLIST_FILTER_PRESENT, CM_Get_Child, CM_Get_DevNode_PropertyW, CM_Get_Device_IDW,
    CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_Size, CM_Get_Sibling,
    CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_BUFFER_SMALL, CR_SUCCESS,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_DeviceContainer_FriendlyName, DEVPKEY_Device_Class, DEVPKEY_Device_ContainerId,
    DEVPKEY_Device_DeviceDesc, DEVPKEY_Device_FriendlyName, DEVPKEY_Device_HardwareIds,
    DEVPROPTYPE, DEVPROP_TYPE_BYTE, DEVPROP_TYPE_GUID, DEVPROP_TYPE_STRING,
    DEVPROP_TYPE_STRING_LIST,
};
use windows::Win32::Foundation::DEVPROPKEY;

use crate::model::{BatteryReading, BatteryState, DeviceId, DeviceInfo, DeviceKind};
use crate::readers::ReaderCtx;

const POLL_INTERVAL: Duration = Duration::from_secs(60);
const MAX_LIST_RETRIES: usize = 3;
const MAX_CHILD_DEPTH: usize = 3;

/// `DEVPKEY_Bluetooth_Battery`: `{104EA319-6EE2-4701-BD47-8DDBF425BBE5}`, pid 2 (`BYTE` 0..=100).
const DEVPKEY_BLUETOOTH_BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
    pid: 2,
};

/// Bluetooth Classic audio/telephony service UUID prefixes in `BTHENUM` instance/hardware IDs.
const BT_AUDIO_PROFILE_UUIDS: &[&str] = &[
    "0000111e-0000-1000-8000-00805f9b34fb", // Hands-Free Profile (HFP)
    "0000111f-0000-1000-8000-00805f9b34fb", // HFP Audio Gateway
    "00001108-0000-1000-8000-00805f9b34fb", // Headset Profile (HSP)
    "00001112-0000-1000-8000-00805f9b34fb", // HSP Audio Gateway
    "0000110b-0000-1000-8000-00805f9b34fb", // A2DP Audio Sink
    "0000110a-0000-1000-8000-00805f9b34fb", // A2DP Audio Source
    "0000110e-0000-1000-8000-00805f9b34fb", // AVRCP
    "0000110c-0000-1000-8000-00805f9b34fb", // AVRCP Target
];

/// Snapshot of properties read from a single Windows PnP device node.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RawNode {
    instance_id: String,
    container_id: Option<String>,
    battery: Option<u8>,
    friendly_name: Option<String>,
    container_name: Option<String>,
    device_desc: Option<String>,
    class: Option<String>,
    hardware_ids: Vec<String>,
}

/// Resolved physical Bluetooth device after container grouping.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedBtDevice {
    group_key: String,
    info: DeviceInfo,
    percent: u8,
}

/// Spawn the Bluetooth battery reader thread.
pub fn spawn(ctx: ReaderCtx) -> JoinHandle<()> {
    match thread::Builder::new()
        .name("reader-bluetooth".to_string())
        .spawn(move || run(ctx))
    {
        Ok(handle) => handle,
        Err(e) => {
            log::error!("Failed to spawn Bluetooth reader thread: {e}");
            thread::spawn(|| {})
        }
    }
}

fn run(ctx: ReaderCtx) {
    log::info!("Starting Bluetooth battery reader");
    let mut tracker = BluetoothTracker::new();

    while !ctx.is_stopped() {
        let gen = ctx.rescan.generation();
        let devices = enumerate_bluetooth_devices();
        tracker.apply_scan(devices, &ctx);
        ctx.wait_or_stop(gen, POLL_INTERVAL);
    }

    log::info!("Stopped Bluetooth battery reader");
}

struct TrackedDevice {
    info: DeviceInfo,
    last_sent: Option<BatteryReading>,
}

/// Tracks previously seen Bluetooth containers across polls so updates dedup and
/// vanished containers emit `Disconnected`.
struct BluetoothTracker {
    tracked: HashMap<String, TrackedDevice>,
}

impl BluetoothTracker {
    fn new() -> Self {
        Self {
            tracked: HashMap::new(),
        }
    }

    fn apply_scan(&mut self, found: Vec<ResolvedBtDevice>, ctx: &ReaderCtx) {
        let now = SystemTime::now();
        let mut present_keys = HashSet::with_capacity(found.len());

        for dev in found {
            present_keys.insert(dev.group_key.clone());
            let entry = self
                .tracked
                .entry(dev.group_key)
                .or_insert_with(|| TrackedDevice {
                    info: dev.info,
                    last_sent: None,
                });

            let reading = BatteryReading {
                device: entry.info.id.clone(),
                percent: Some(dev.percent),
                state: BatteryState::Discharging,
                at: now,
            };
            ctx.emit(&entry.info, reading, &mut entry.last_sent);
        }

        for (key, entry) in &mut self.tracked {
            if !present_keys.contains(key) {
                ctx.emit_disconnected(&entry.info, &mut entry.last_sent);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Pure parsing, grouping, and classification helpers
// ---------------------------------------------------------------------------

/// Build the stable Bluetooth `DeviceId` (`bt:<PnP instance id>`).
fn device_id_from_instance(instance_id: &str) -> DeviceId {
    DeviceId::new(&format!("bt:{instance_id}"))
}

/// Return whether a PnP instance ID belongs to a Bluetooth enumerator.
fn is_bluetooth_instance(instance_id: &str) -> bool {
    let upper = instance_id.to_ascii_uppercase();
    upper.starts_with("BTHENUM\\")
        || upper.starts_with("BTHLE\\")
        || upper.starts_with("BTHLEDEVICE\\")
}

/// Return whether a PnP instance ID belongs to a HID enumerator.
fn is_hid_instance(instance_id: &str) -> bool {
    instance_id.to_ascii_uppercase().starts_with("HID\\")
}

/// Parse a `DEVPKEY_Bluetooth_Battery` raw byte buffer.
///
/// Expects a 1-byte unsigned percentage in `0..=100`. Empty buffers, multi-byte
/// buffers, and values above 100 are ignored.
fn parse_battery_buffer(buf: &[u8]) -> Option<u8> {
    if buf.len() != 1 {
        return None;
    }
    let pct = buf[0];
    (pct <= 100).then_some(pct)
}

/// Parse a 16-byte Windows `GUID` property buffer into canonical `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`.
///
/// Returns `None` for wrong-sized buffers or the all-zero null GUID.
fn parse_guid_buffer(buf: &[u8]) -> Option<String> {
    if buf.len() != 16 || buf.iter().all(|&b| b == 0) {
        return None;
    }
    let d1 = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let d2 = u16::from_le_bytes([buf[4], buf[5]]);
    let d3 = u16::from_le_bytes([buf[6], buf[7]]);
    Some(format!(
        "{{{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}}}",
        d1, d2, d3, buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15]
    ))
}

/// Decode a UTF-16LE NUL-terminated string property buffer into a trimmed `String`.
fn parse_utf16_string(buf: &[u8]) -> Option<String> {
    if buf.len() < 2 {
        return None;
    }
    let units: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    let s = String::from_utf16_lossy(&units).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Decode a UTF-16LE `REG_MULTI_SZ` / `DEVPROP_TYPE_STRING_LIST` buffer.
fn parse_utf16_multi_sz(buf: &[u8]) -> Vec<String> {
    let units: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    parse_multi_sz(&units)
}

/// Decode a double-NUL-terminated UTF-16 slice into individual non-empty strings.
fn parse_multi_sz(units: &[u16]) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < units.len() {
        let Some(rel_end) = units[start..].iter().position(|&u| u == 0) else {
            let tail = String::from_utf16_lossy(&units[start..]);
            if !tail.is_empty() {
                out.push(tail);
            }
            break;
        };
        if rel_end == 0 {
            break;
        }
        out.push(String::from_utf16_lossy(&units[start..start + rel_end]));
        start += rel_end + 1;
    }
    out
}

/// Group scanned Bluetooth nodes (and optional associated HID child nodes) by
/// `DEVPKEY_Device_ContainerId`.
///
/// Containers with no node carrying a valid `battery` value are omitted completely.
/// Within a container, the node carrying the battery property is preferred for the
/// device id and percentage; sibling nodes supply fallback names and kind hints.
fn group_nodes(bt_nodes: &[RawNode], extra_nodes: &[RawNode]) -> Vec<ResolvedBtDevice> {
    let mut groups: BTreeMap<String, Vec<&RawNode>> = BTreeMap::new();

    for node in bt_nodes {
        let key = node
            .container_id
            .clone()
            .unwrap_or_else(|| format!("instance:{}", node.instance_id));
        groups.entry(key).or_default().push(node);
    }

    let mut extra_by_container: HashMap<&str, Vec<&RawNode>> = HashMap::new();
    for node in extra_nodes {
        if let Some(cid) = node.container_id.as_deref() {
            extra_by_container.entry(cid).or_default().push(node);
        }
    }

    let mut resolved = Vec::new();
    for (group_key, nodes) in groups {
        let Some(winner) = select_battery_node(&nodes) else {
            continue;
        };
        let Some(percent) = winner.battery else {
            continue;
        };

        let related_extra = winner
            .container_id
            .as_deref()
            .and_then(|cid| extra_by_container.get(cid))
            .map(|v| v.as_slice())
            .unwrap_or(&[]);

        let name = resolve_name(winner, &nodes);
        let model = non_empty(winner.device_desc.as_deref())
            .map(str::to_string)
            .unwrap_or_else(|| name.clone());
        let kind = infer_kind(&nodes, related_extra);

        resolved.push(ResolvedBtDevice {
            group_key,
            info: DeviceInfo {
                id: device_id_from_instance(&winner.instance_id),
                kind,
                name,
                model,
            },
            percent,
        });
    }

    resolved
}

/// Pick the deterministic representative node among those in a container that have
/// a valid battery property. Prefers `BTHENUM\` / `BTHLE\` over `BTHLEDEVICE\`, then
/// lowest instance ID.
fn select_battery_node<'a>(nodes: &[&'a RawNode]) -> Option<&'a RawNode> {
    nodes
        .iter()
        .copied()
        .filter(|n| n.battery.is_some())
        .min_by(|a, b| {
            let rank = |id: &str| {
                let u = id.to_ascii_uppercase();
                if u.starts_with("BTHENUM\\") || u.starts_with("BTHLE\\") {
                    0u8
                } else {
                    1u8
                }
            };
            rank(&a.instance_id)
                .cmp(&rank(&b.instance_id))
                .then_with(|| a.instance_id.cmp(&b.instance_id))
        })
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|t| !t.is_empty())
}

fn is_root_bt_dev_node(instance_id: &str) -> bool {
    let u = instance_id.to_ascii_uppercase();
    u.starts_with("BTHENUM\\DEV_") || u.starts_with("BTHLE\\DEV_")
}

/// Resolve the display name for a Bluetooth device:
/// 1. Winning node's `DEVPKEY_Device_FriendlyName`,
/// 2. Winning node's `DEVPKEY_DeviceContainer_FriendlyName`,
/// 3. Container sibling's `DEVPKEY_Device_FriendlyName` (root `Dev_` node first),
/// 4. Container sibling's `DEVPKEY_DeviceContainer_FriendlyName`,
/// 5. `DEVPKEY_Device_DeviceDesc` (winner, then sibling),
/// 6. `"Bluetooth"`.
fn resolve_name(winner: &RawNode, siblings: &[&RawNode]) -> String {
    if let Some(name) = non_empty(winner.friendly_name.as_deref()) {
        return name.to_string();
    }
    if let Some(name) = non_empty(winner.container_name.as_deref()) {
        return name.to_string();
    }

    let mut ordered: Vec<&RawNode> = siblings.to_vec();
    ordered.sort_by(|a, b| {
        (!is_root_bt_dev_node(&a.instance_id))
            .cmp(&(!is_root_bt_dev_node(&b.instance_id)))
            .then_with(|| a.instance_id.cmp(&b.instance_id))
    });

    for node in &ordered {
        if let Some(name) = non_empty(node.friendly_name.as_deref()) {
            return name.to_string();
        }
    }
    for node in &ordered {
        if let Some(name) = non_empty(node.container_name.as_deref()) {
            return name.to_string();
        }
    }
    if let Some(desc) = non_empty(winner.device_desc.as_deref()) {
        return desc.to_string();
    }
    for node in &ordered {
        if let Some(desc) = non_empty(node.device_desc.as_deref()) {
            return desc.to_string();
        }
    }
    "Bluetooth".to_string()
}

/// Best-effort device kind inference from Bluetooth container nodes and associated HID children.
///
/// Precedence:
/// 1. `BTHENUM` audio / HFP profile or audio class → `Headset`
/// 2. HID child with mouse usage (`0001:0002` / `HID_DEVICE_SYSTEM_MOUSE`) or `Mouse` class → `Mouse`
/// 3. HID child with telephony usage (`000B:*`) → `Headset`
/// 4. HID child with keyboard usage (`0001:0006` / `HID_DEVICE_SYSTEM_KEYBOARD`) or `Keyboard` class → `Keyboard`
/// 5. Otherwise → `Other`
fn infer_kind(bt_nodes: &[&RawNode], extra_nodes: &[&RawNode]) -> DeviceKind {
    if bt_nodes.iter().any(|n| is_bthenum_audio_node(n)) {
        return DeviceKind::Headset;
    }

    let mut has_mouse = false;
    let mut has_telephony = false;
    let mut has_keyboard = false;

    for node in bt_nodes.iter().chain(extra_nodes.iter()) {
        let class_lower = node
            .class
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let is_hid_like = is_hid_instance(&node.instance_id)
            || class_lower == "hidclass"
            || class_lower == "mouse"
            || class_lower == "keyboard";

        if class_lower == "mouse" {
            has_mouse = true;
        } else if class_lower == "keyboard" {
            has_keyboard = true;
        }

        if is_hid_like {
            for hw in &node.hardware_ids {
                let u = hw.to_ascii_uppercase();
                if u.contains("HID_DEVICE_UP:0001_U:0002") || u.contains("HID_DEVICE_SYSTEM_MOUSE")
                {
                    has_mouse = true;
                }
                if u.contains("HID_DEVICE_UP:000B_") {
                    has_telephony = true;
                }
                if u.contains("HID_DEVICE_UP:0001_U:0006")
                    || u.contains("HID_DEVICE_SYSTEM_KEYBOARD")
                {
                    has_keyboard = true;
                }
            }
        }
    }

    if has_mouse {
        DeviceKind::Mouse
    } else if has_telephony {
        DeviceKind::Headset
    } else if has_keyboard {
        DeviceKind::Keyboard
    } else {
        DeviceKind::Other
    }
}

fn is_bthenum_audio_node(node: &RawNode) -> bool {
    let inst_lower = node.instance_id.to_ascii_lowercase();
    if !inst_lower.starts_with("bthenum\\") {
        return false;
    }
    if BT_AUDIO_PROFILE_UUIDS
        .iter()
        .any(|uuid| inst_lower.contains(uuid))
    {
        return true;
    }
    if node.hardware_ids.iter().any(|hw| {
        let hw_lower = hw.to_ascii_lowercase();
        BT_AUDIO_PROFILE_UUIDS
            .iter()
            .any(|uuid| hw_lower.contains(uuid))
    }) {
        return true;
    }
    matches!(
        node.class
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "audioendpoint" | "media"
    )
}

// ---------------------------------------------------------------------------
// Thin Win32 CfgMgr32 layer
// ---------------------------------------------------------------------------

/// Enumerate all present Bluetooth devices with a valid `DEVPKEY_Bluetooth_Battery`.
fn enumerate_bluetooth_devices() -> Vec<ResolvedBtDevice> {
    let all_ids = list_present_device_ids();
    if all_ids.is_empty() {
        return Vec::new();
    }

    let mut bt_nodes = Vec::new();
    let mut bt_devinsts: Vec<(u32, Option<String>)> = Vec::new();

    for id in &all_ids {
        if !is_bluetooth_instance(id) {
            continue;
        }
        let Some(devinst) = locate_devnode(id) else {
            continue;
        };
        let node = read_raw_node(devinst, id.clone(), true);
        bt_devinsts.push((devinst, node.container_id.clone()));
        bt_nodes.push(node);
    }

    // Fast path: if no Bluetooth node exposes a valid battery property, skip HID child queries.
    let active_containers: HashSet<String> = bt_nodes
        .iter()
        .filter(|n| n.battery.is_some())
        .filter_map(|n| n.container_id.clone())
        .collect();

    if active_containers.is_empty() && !bt_nodes.iter().any(|n| n.battery.is_some()) {
        return Vec::new();
    }

    let mut extra_nodes = Vec::new();
    let mut seen_extra_ids = HashSet::new();

    // 1. Inspect present HID nodes belonging to any active Bluetooth container.
    if !active_containers.is_empty() {
        for id in &all_ids {
            if !is_hid_instance(id) {
                continue;
            }
            let Some(devinst) = locate_devnode(id) else {
                continue;
            };
            let Some(cid) = read_guid_property(devinst, &DEVPKEY_Device_ContainerId) else {
                continue;
            };
            if active_containers.contains(&cid) && seen_extra_ids.insert(id.clone()) {
                let mut node = read_raw_node(devinst, id.clone(), false);
                node.container_id = Some(cid);
                extra_nodes.push(node);
            }
        }
    }

    // 2. Also walk direct PnP children of active Bluetooth nodes (catches HID children
    //    even if a child does not repeat the container ID).
    for (devinst, parent_cid) in &bt_devinsts {
        let Some(cid) = parent_cid else {
            continue;
        };
        if !active_containers.contains(cid) {
            continue;
        }
        collect_child_hid_nodes(
            *devinst,
            cid,
            MAX_CHILD_DEPTH,
            &mut seen_extra_ids,
            &mut extra_nodes,
        );
    }

    group_nodes(&bt_nodes, &extra_nodes)
}

fn collect_child_hid_nodes(
    parent: u32,
    container_id: &str,
    depth: usize,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<RawNode>,
) {
    if depth == 0 {
        return;
    }

    let mut child: u32 = 0;
    // SAFETY: `CM_Get_Child` writes to `child` and returns a `CONFIGRET` status.
    let cr = unsafe { CM_Get_Child(&mut child, parent, 0) };
    if cr != CR_SUCCESS {
        return;
    }

    let mut cur = child;
    loop {
        if let Some(id) = get_device_id(cur) {
            if is_hid_instance(&id) && seen_ids.insert(id.clone()) {
                let mut node = read_raw_node(cur, id, false);
                node.container_id = Some(container_id.to_string());
                out.push(node);
            }
        }
        collect_child_hid_nodes(cur, container_id, depth - 1, seen_ids, out);

        let mut next: u32 = 0;
        // SAFETY: `CM_Get_Sibling` writes to `next` and returns a `CONFIGRET` status.
        let cr = unsafe { CM_Get_Sibling(&mut next, cur, 0) };
        if cr != CR_SUCCESS {
            break;
        }
        cur = next;
    }
}

fn list_present_device_ids() -> Vec<String> {
    for _ in 0..MAX_LIST_RETRIES {
        let mut len: u32 = 0;
        // SAFETY: Queries required UTF-16 buffer length for all present device IDs.
        let cr = unsafe {
            CM_Get_Device_ID_List_SizeW(&mut len, PCWSTR::null(), CM_GETIDLIST_FILTER_PRESENT)
        };
        if cr != CR_SUCCESS {
            log::warn!("CM_Get_Device_ID_List_SizeW failed: CONFIGRET({})", cr.0);
            return Vec::new();
        }
        if len == 0 {
            return Vec::new();
        }

        let mut buf = vec![0u16; len as usize];
        // SAFETY: `buf` has length `len` UTF-16 code units as requested by Windows.
        let cr =
            unsafe { CM_Get_Device_ID_ListW(PCWSTR::null(), &mut buf, CM_GETIDLIST_FILTER_PRESENT) };
        if cr == CR_SUCCESS {
            return parse_multi_sz(&buf);
        }
        if cr != CR_BUFFER_SMALL {
            log::warn!("CM_Get_Device_ID_ListW failed: CONFIGRET({})", cr.0);
            return Vec::new();
        }
    }
    log::warn!("CM_Get_Device_ID_ListW repeatedly returned CR_BUFFER_SMALL");
    Vec::new()
}

fn locate_devnode(instance_id: &str) -> Option<u32> {
    let wide: Vec<u16> = instance_id
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut devinst: u32 = 0;
    // SAFETY: `wide` is NUL-terminated UTF-16 and lives across the FFI call.
    let cr =
        unsafe { CM_Locate_DevNodeW(&mut devinst, PCWSTR(wide.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) };
    (cr == CR_SUCCESS).then_some(devinst)
}

fn get_device_id(devinst: u32) -> Option<String> {
    let mut len: u32 = 0;
    // SAFETY: Queries character count (excluding NUL) for `devinst`.
    let cr = unsafe { CM_Get_Device_ID_Size(&mut len, devinst, 0) };
    if cr != CR_SUCCESS || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    // SAFETY: `buf` has space for `len` characters plus NUL terminator.
    let cr = unsafe { CM_Get_Device_IDW(devinst, &mut buf, 0) };
    if cr != CR_SUCCESS {
        return None;
    }
    let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]);
    (!s.is_empty()).then_some(s)
}

fn read_raw_node(devinst: u32, instance_id: String, read_battery: bool) -> RawNode {
    let battery = if read_battery {
        read_battery_property(devinst)
    } else {
        None
    };

    RawNode {
        instance_id,
        container_id: read_guid_property(devinst, &DEVPKEY_Device_ContainerId),
        battery,
        friendly_name: read_string_property(devinst, &DEVPKEY_Device_FriendlyName),
        container_name: read_string_property(devinst, &DEVPKEY_DeviceContainer_FriendlyName),
        device_desc: read_string_property(devinst, &DEVPKEY_Device_DeviceDesc),
        class: read_string_property(devinst, &DEVPKEY_Device_Class),
        hardware_ids: read_string_list_property(devinst, &DEVPKEY_Device_HardwareIds),
    }
}

fn get_devnode_property(devinst: u32, key: &DEVPROPKEY) -> Option<(DEVPROPTYPE, Vec<u8>)> {
    let mut prop_type = DEVPROPTYPE(0);
    let mut size: u32 = 0;
    // SAFETY: First call queries the required byte size by passing `None` for the buffer.
    let cr =
        unsafe { CM_Get_DevNode_PropertyW(devinst, key, &mut prop_type, None, &mut size, 0) };
    if cr != CR_BUFFER_SMALL && cr != CR_SUCCESS {
        return None;
    }
    if size == 0 {
        return None;
    }

    let mut buf = vec![0u8; size as usize];
    // SAFETY: `buf` has `size` writable bytes matching the queried requirement.
    let cr = unsafe {
        CM_Get_DevNode_PropertyW(
            devinst,
            key,
            &mut prop_type,
            Some(buf.as_mut_ptr()),
            &mut size,
            0,
        )
    };
    if cr != CR_SUCCESS {
        return None;
    }
    buf.truncate(size as usize);
    Some((prop_type, buf))
}

fn read_battery_property(devinst: u32) -> Option<u8> {
    let (prop_type, buf) = get_devnode_property(devinst, &DEVPKEY_BLUETOOTH_BATTERY)?;
    if prop_type != DEVPROP_TYPE_BYTE {
        return None;
    }
    parse_battery_buffer(&buf)
}

fn read_guid_property(devinst: u32, key: &DEVPROPKEY) -> Option<String> {
    let (prop_type, buf) = get_devnode_property(devinst, key)?;
    if prop_type != DEVPROP_TYPE_GUID {
        return None;
    }
    parse_guid_buffer(&buf)
}

fn read_string_property(devinst: u32, key: &DEVPROPKEY) -> Option<String> {
    let (prop_type, buf) = get_devnode_property(devinst, key)?;
    if prop_type != DEVPROP_TYPE_STRING {
        return None;
    }
    parse_utf16_string(&buf)
}

fn read_string_list_property(devinst: u32, key: &DEVPROPKEY) -> Vec<String> {
    let Some((prop_type, buf)) = get_devnode_property(devinst, key) else {
        return Vec::new();
    };
    if prop_type == DEVPROP_TYPE_STRING_LIST {
        parse_utf16_multi_sz(&buf)
    } else if prop_type == DEVPROP_TYPE_STRING {
        parse_utf16_string(&buf).into_iter().collect()
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::readers::{ReaderMsg, RescanSignal};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};

    fn make_ctx() -> (ReaderCtx, mpsc::Receiver<ReaderMsg>) {
        let (tx, rx) = mpsc::channel();
        let ctx = ReaderCtx {
            tx,
            notify: Arc::new(|| {}),
            rescan: RescanSignal::new(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        (ctx, rx)
    }

    #[test]
    fn parse_battery_buffer_accepts_0_to_100_and_rejects_invalid() {
        assert_eq!(parse_battery_buffer(&[0]), Some(0));
        assert_eq!(parse_battery_buffer(&[57]), Some(57));
        assert_eq!(parse_battery_buffer(&[100]), Some(100));
        assert_eq!(parse_battery_buffer(&[101]), None);
        assert_eq!(parse_battery_buffer(&[255]), None);
        assert_eq!(parse_battery_buffer(&[]), None);
        assert_eq!(parse_battery_buffer(&[50, 0]), None);
    }

    #[test]
    fn device_id_uses_bt_prefix_and_instance_id() {
        let inst = r"BTHENUM\{0000111e-0000-1000-8000-00805f9b34fb}_LOCALMFG&0002\7&1234&0&AABBCCDDEEFF";
        assert_eq!(
            device_id_from_instance(inst),
            DeviceId::new(&format!("bt:{inst}"))
        );
    }

    #[test]
    fn is_bluetooth_instance_matches_bthenum_and_bthle_only() {
        assert!(is_bluetooth_instance(r"BTHENUM\Dev_AABBCCDDEEFF\8&1234"));
        assert!(is_bluetooth_instance(r"bthenum\{0000111e-0000-1000-8000-00805f9b34fb}\1"));
        assert!(is_bluetooth_instance(r"BTHLE\Dev_aabbccddeeff\8&1234"));
        assert!(is_bluetooth_instance(
            r"BTHLEDEVICE\{0000180f-0000-1000-8000-00805f9b34fb}_1234\9&5678"
        ));
        assert!(!is_bluetooth_instance(r"USB\VID_24AE&PID_1413\5&1234"));
        assert!(!is_bluetooth_instance(r"HID\VID_24AE&PID_1413\6&1234"));
    }

    #[test]
    fn parse_guid_and_utf16_helpers_decode_windows_buffers() {
        let zero = [0u8; 16];
        assert_eq!(parse_guid_buffer(&zero), None);
        assert_eq!(parse_guid_buffer(&[1, 2, 3]), None);

        // {104ea319-6ee2-4701-bd47-8ddbf425bbe5} in little-endian Windows GUID layout.
        let guid_bytes = [
            0x19, 0xa3, 0x4e, 0x10, // data1
            0xe2, 0x6e, // data2
            0x01, 0x47, // data3
            0xbd, 0x47, 0x8d, 0xdb, 0xf4, 0x25, 0xbb, 0xe5, // data4
        ];
        assert_eq!(
            parse_guid_buffer(&guid_bytes).as_deref(),
            Some("{104ea319-6ee2-4701-bd47-8ddbf425bbe5}")
        );

        let wide: Vec<u8> = "Sony WH-1000XM5\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(parse_utf16_string(&wide).as_deref(), Some("Sony WH-1000XM5"));

        let multi: Vec<u8> = "HID_DEVICE_UP:0001_U:0002\0HID_DEVICE_SYSTEM_MOUSE\0\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            parse_utf16_multi_sz(&multi),
            vec!["HID_DEVICE_UP:0001_U:0002", "HID_DEVICE_SYSTEM_MOUSE"]
        );
    }

    #[test]
    fn group_nodes_merges_container_prefers_battery_node_and_falls_back_to_container_name() {
        let cid = "{11111111-2222-3333-4444-555555555555}".to_string();
        let nodes = vec![
            RawNode {
                instance_id: r"BTHENUM\Dev_AABBCCDDEEFF\8&1234&0&BluetoothDevice_AABBCCDDEEFF"
                    .to_string(),
                container_id: Some(cid.clone()),
                battery: None,
                friendly_name: Some("WH-1000XM5".to_string()),
                class: Some("Bluetooth".to_string()),
                ..Default::default()
            },
            RawNode {
                instance_id:
                    r"BTHENUM\{0000111e-0000-1000-8000-00805f9b34fb}_LOCALMFG&0002\8&1234&0&AABB"
                        .to_string(),
                container_id: Some(cid.clone()),
                battery: Some(85),
                friendly_name: None,
                device_desc: Some("Bluetooth Hands-Free AG".to_string()),
                class: Some("System".to_string()),
                ..Default::default()
            },
        ];

        let grouped = group_nodes(&nodes, &[]);
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].group_key, cid);
        assert_eq!(grouped[0].percent, 85);
        assert_eq!(
            grouped[0].info.id,
            DeviceId::new(
                r"bt:BTHENUM\{0000111e-0000-1000-8000-00805f9b34fb}_LOCALMFG&0002\8&1234&0&AABB"
            )
        );
        assert_eq!(grouped[0].info.name, "WH-1000XM5");
        assert_eq!(grouped[0].info.kind, DeviceKind::Headset);
    }

    #[test]
    fn group_nodes_omits_devices_without_battery_property() {
        let nodes = vec![RawNode {
            instance_id: r"BTHENUM\Dev_112233445566\8&1".to_string(),
            container_id: Some("{aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee}".to_string()),
            battery: None,
            friendly_name: Some("Speaker Without Battery".to_string()),
            ..Default::default()
        }];

        assert!(group_nodes(&nodes, &[]).is_empty());
    }

    #[test]
    fn group_nodes_detects_mouse_from_hid_child_and_other_when_unknown() {
        let mouse_cid = "{22222222-2222-2222-2222-222222222222}".to_string();
        let other_cid = "{33333333-3333-3333-3333-333333333333}".to_string();

        let bt_nodes = vec![
            RawNode {
                instance_id: r"BTHLE\Dev_aabbccddeeff\8&1".to_string(),
                container_id: Some(mouse_cid.clone()),
                battery: Some(72),
                friendly_name: Some("MX Anywhere".to_string()),
                class: Some("Bluetooth".to_string()),
                ..Default::default()
            },
            RawNode {
                instance_id: r"BTHLE\Dev_ffeeddccbbaa\8&2".to_string(),
                container_id: Some(other_cid.clone()),
                battery: Some(40),
                friendly_name: Some("Smart Pen".to_string()),
                class: Some("Bluetooth".to_string()),
                ..Default::default()
            },
        ];

        let hid_children = vec![RawNode {
            instance_id: r"HID\{00001812-0000-1000-8000-00805f9b34fb}_DEV\9&1".to_string(),
            container_id: Some(mouse_cid),
            class: Some("HIDClass".to_string()),
            hardware_ids: vec![
                "HID_DEVICE_UP:0001_U:0002".to_string(),
                "HID_DEVICE_SYSTEM_MOUSE".to_string(),
            ],
            ..Default::default()
        }];

        let grouped = group_nodes(&bt_nodes, &hid_children);
        assert_eq!(grouped.len(), 2);

        let mouse = grouped
            .iter()
            .find(|d| d.info.name == "MX Anywhere")
            .unwrap();
        assert_eq!(mouse.info.kind, DeviceKind::Mouse);
        assert_eq!(mouse.percent, 72);

        let pen = grouped.iter().find(|d| d.info.name == "Smart Pen").unwrap();
        assert_eq!(pen.info.kind, DeviceKind::Other);
        assert_eq!(pen.percent, 40);
    }

    #[test]
    fn tracker_emits_seen_reading_disconnected_and_reuses_id_on_reconnect() {
        let (ctx, rx) = make_ctx();
        let mut tracker = BluetoothTracker::new();

        let cid = "{44444444-4444-4444-4444-444444444444}".to_string();
        let dev = |percent| ResolvedBtDevice {
            group_key: cid.clone(),
            info: DeviceInfo {
                id: device_id_from_instance(r"BTHLE\Dev_010203040506\8&1"),
                kind: DeviceKind::Mouse,
                name: "BT Mouse".to_string(),
                model: "BT Mouse".to_string(),
            },
            percent,
        };

        // First scan: Seen + Reading(80).
        tracker.apply_scan(vec![dev(80)], &ctx);
        // Duplicate scan: nothing emitted.
        tracker.apply_scan(vec![dev(80)], &ctx);
        // Updated percent: Reading(75) only.
        tracker.apply_scan(vec![dev(75)], &ctx);
        // Container disappears: Disconnected once.
        tracker.apply_scan(vec![], &ctx);
        tracker.apply_scan(vec![], &ctx);
        // Container returns: Reading(75) with the same id, no second Seen.
        tracker.apply_scan(vec![dev(75)], &ctx);

        let msgs: Vec<_> = rx.try_iter().collect();
        assert_eq!(msgs.len(), 5);
        assert!(matches!(&msgs[0], ReaderMsg::Seen(info) if info.id == dev(80).info.id));
        assert!(matches!(
            &msgs[1],
            ReaderMsg::Reading(r) if r.percent == Some(80) && r.state == BatteryState::Discharging
        ));
        assert!(matches!(
            &msgs[2],
            ReaderMsg::Reading(r) if r.percent == Some(75) && r.state == BatteryState::Discharging
        ));
        assert!(matches!(
            &msgs[3],
            ReaderMsg::Reading(r) if r.percent.is_none() && r.state == BatteryState::Disconnected
        ));
        assert!(matches!(
            &msgs[4],
            ReaderMsg::Reading(r) if r.device == dev(75).info.id
                && r.percent == Some(75)
                && r.state == BatteryState::Discharging
        ));
    }

    #[test]
    #[ignore = "live Windows PnP enumeration smoke test"]
    fn live_enumerate_and_spawn_smoke_test() {
        let all_ids = list_present_device_ids();
        let bt_count = all_ids.iter().filter(|id| is_bluetooth_instance(id)).count();
        assert!(
            !all_ids.is_empty(),
            "CM_Get_Device_ID_ListW should return present PnP devices on Windows"
        );

        let devices = enumerate_bluetooth_devices();
        println!(
            "PnP present nodes: {}, BT nodes: {}, Bluetooth battery devices found: {}",
            all_ids.len(),
            bt_count,
            devices.len()
        );
        for d in &devices {
            println!(
                "  {} ({:?}) [{}] = {}%",
                d.info.name, d.info.kind, d.info.id.0, d.percent
            );
        }

        let (ctx, _rx) = make_ctx();
        let stop = Arc::clone(&ctx.stop);
        let handle = spawn(ctx);
        std::thread::sleep(Duration::from_millis(200));
        stop.store(true, Ordering::Relaxed);
        handle.join().expect("Bluetooth reader thread panicked");
    }
}
