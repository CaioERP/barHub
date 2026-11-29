//! Core Audio microphone mute control, output enumeration, and output cycling.
//!
//! All Core Audio functions in this module expect COM to already be initialized on the calling
//! thread (for example via `CoInitializeEx(None, COINIT_APARTMENTTHREADED)` on the UI thread).

use std::ffi::c_void;
use std::sync::atomic::{fence, AtomicU32, AtomicU8, Ordering};

use windows::core::{w, IUnknown, IUnknown_Vtbl, Interface, Result, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, HWND, LPARAM, S_OK, WPARAM};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Vtbl,
};
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, ERole, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL};

/// Outcome of attempting to cycle the default audio output device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CycleResult {
    /// Default output was switched to the device with this friendly name.
    Switched(String),
    /// Fewer than two active output devices exist; nothing was changed.
    Unchanged,
    /// Switching via `IPolicyConfig` failed, so Windows Sound Settings was opened instead.
    OpenedSettings,
}

// Clean-room declaration of Windows' undocumented IPolicyConfig COM interface from its public
// description (CLSID 870AF99C-171D-4F9E-AF0D-E63DF40C2BC9, IID F8679F50-850A-41CF-9C72-430F290290C8,
// SetDefaultEndpoint at vtable slot 13); reimplemented from specification, not copied.
const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

#[repr(transparent)]
#[derive(Clone)]
struct IPolicyConfig(IUnknown);

#[repr(C)]
struct IPolicyConfigVtbl {
    base__: IUnknown_Vtbl,
    // Slots 3..=12: GetMixFormat, GetDeviceFormat, ResetDeviceFormat, SetDeviceFormat,
    // GetProcessingPeriod, SetProcessingPeriod, GetShareMode, SetShareMode,
    // GetPropertyValue, SetPropertyValue (not called here).
    _reserved: [*const c_void; 10],
    // Slot 13: SetDefaultEndpoint(PCWSTR wszDeviceId, ERole eRole) -> HRESULT.
    set_default_endpoint:
        unsafe extern "system" fn(this: *mut c_void, device_id: PCWSTR, role: ERole) -> HRESULT,
}

const _: () = assert!(
    std::mem::offset_of!(IPolicyConfigVtbl, set_default_endpoint) == 13 * std::mem::size_of::<usize>()
);

unsafe impl Interface for IPolicyConfig {
    type Vtable = IPolicyConfigVtbl;
    const IID: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
}

impl IPolicyConfig {
    unsafe fn set_default_endpoint(&self, device_id: PCWSTR, role: ERole) -> Result<()> {
        unsafe { (self.vtable().set_default_endpoint)(self.as_raw(), device_id, role).ok() }
    }
}

/// RAII guard for a COM task-memory wide string (`PWSTR`) allocated by Core Audio.
struct CoTaskPwstr(PWSTR);

impl Drop for CoTaskPwstr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Allocated by the COM task allocator (`IMMDevice::GetId`).
            unsafe { CoTaskMemFree(Some(self.0 .0 as *const c_void)) };
        }
    }
}

/// RAII guard that calls `PropVariantClear` on drop.
struct OwnedPropVariant(PROPVARIANT);

impl Drop for OwnedPropVariant {
    fn drop(&mut self) {
        // SAFETY: `self.0` was populated by `IPropertyStore::GetValue`.
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }
}

fn create_enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: Caller guarantees COM is initialized on this thread.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn default_capture_volume() -> Result<IAudioEndpointVolume> {
    let enumerator = create_enumerator()?;
    // SAFETY: Standard Core Audio default capture endpoint query and volume activation.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }?;
    unsafe { device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }
}

fn read_friendly_name(device: &IMMDevice) -> Option<String> {
    // SAFETY: Opening read-only property store and reading `PKEY_Device_FriendlyName`.
    let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
    let prop = OwnedPropVariant(unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.ok()?);
    let vt = unsafe { prop.0.Anonymous.Anonymous.vt };
    if vt != VT_LPWSTR {
        return None;
    }
    let pwstr = unsafe { prop.0.Anonymous.Anonymous.Anonymous.pwszVal };
    if pwstr.is_null() {
        return None;
    }
    unsafe { pwstr.to_string() }.ok()
}

fn read_device_entry(device: &IMMDevice) -> Option<(String, String)> {
    // SAFETY: `GetId` allocates a null-terminated UTF-16 string via the COM task allocator.
    let raw_id = CoTaskPwstr(unsafe { device.GetId() }.ok()?);
    let id = unsafe { raw_id.0.to_string() }.ok()?;
    let name = read_friendly_name(device)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.clone());
    Some((id, name))
}

/// Return whether the default capture endpoint (`eCapture`, `eConsole`) is currently muted.
///
/// Returns `None` when no capture device is available or Core Audio fails.
/// Requires COM to already be initialized on the calling thread.
pub fn mic_muted() -> Option<bool> {
    let volume = default_capture_volume().ok()?;
    // SAFETY: Valid `IAudioEndpointVolume` pointer on a COM-initialized thread.
    unsafe { volume.GetMute() }.ok().map(|b| b.as_bool())
}

/// Mute or unmute the default capture endpoint (`eCapture`, `eConsole`).
///
/// Requires COM to already be initialized on the calling thread.
pub fn set_mic_muted(muted: bool) -> Result<()> {
    let volume = default_capture_volume()?;
    // SAFETY: Valid `IAudioEndpointVolume` pointer; null context GUID is permitted by MSDN.
    unsafe { volume.SetMute(muted, std::ptr::null()) }
}

/// List active audio render endpoints as `(endpoint_id, friendly_name)` pairs.
///
/// Returns an empty vector if enumeration fails.
/// Requires COM to already be initialized on the calling thread.
pub fn output_devices() -> Vec<(String, String)> {
    let Ok(enumerator) = create_enumerator() else {
        return Vec::new();
    };
    // SAFETY: Standard Core Audio enumeration of active render devices.
    let Ok(collection) = (unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) })
    else {
        return Vec::new();
    };
    let Ok(count) = (unsafe { collection.GetCount() }) else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        if let Ok(device) = unsafe { collection.Item(i) } {
            if let Some(entry) = read_device_entry(&device) {
                out.push(entry);
            }
        }
    }
    out
}

/// Return the default audio render endpoint (`eRender`, `eConsole`) as `(endpoint_id, friendly_name)`.
///
/// Returns `None` when no active output device is available.
/// Requires COM to already be initialized on the calling thread.
pub fn default_output() -> Option<(String, String)> {
    let enumerator = create_enumerator().ok()?;
    // SAFETY: Standard Core Audio query for default console render endpoint.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?;
    read_device_entry(&device)
}

/// Choose the next output device index to switch to when cycling through `devices`.
///
/// Returns `None` when fewer than 2 devices are available. Otherwise returns the next index
/// wrapping around, or `Some(0)` when `current_id` is `None` or absent from `devices`.
pub fn cycle_target(devices: &[(String, String)], current_id: Option<&str>) -> Option<usize> {
    if devices.len() < 2 {
        return None;
    }
    match current_id.and_then(|cur| devices.iter().position(|(id, _)| id == cur)) {
        Some(idx) => Some((idx + 1) % devices.len()),
        None => Some(0),
    }
}

fn set_default_output_via_policy_config(device_id: &str) -> Result<()> {
    let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
    let id_ptr = PCWSTR(wide.as_ptr());
    // SAFETY: Caller guarantees COM is initialized; `IPolicyConfig` vtable slot 13 is verified at
    // compile time to match `SetDefaultEndpoint(PCWSTR, ERole)`.
    let policy: IPolicyConfig =
        unsafe { CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL) }?;
    for role in [eConsole, eMultimedia, eCommunications] {
        unsafe { policy.set_default_endpoint(id_ptr, role) }?;
    }
    Ok(())
}

fn open_sound_settings() {
    // SAFETY: Null-terminated UTF-16 literals passed to `ShellExecuteW`.
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            w!("ms-settings:sound"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Cycle the default audio output device across active render endpoints.
///
/// Sets `eConsole`, `eMultimedia`, and `eCommunications` via `IPolicyConfig`. When fewer than
/// two active output devices exist, returns [`CycleResult::Unchanged`]. If `IPolicyConfig` fails,
/// opens `ms-settings:sound` and returns [`CycleResult::OpenedSettings`].
///
/// Requires COM to already be initialized on the calling thread.
pub fn cycle_output() -> CycleResult {
    let devices = output_devices();
    let current = default_output();
    let Some(next_idx) = cycle_target(&devices, current.as_ref().map(|(id, _)| id.as_str())) else {
        return CycleResult::Unchanged;
    };
    let (next_id, next_name) = &devices[next_idx];
    if set_default_output_via_policy_config(next_id).is_ok() {
        CycleResult::Switched(next_name.clone())
    } else {
        open_sound_settings();
        CycleResult::OpenedSettings
    }
}

const MUTE_UNKNOWN: u8 = 2;

/// Manual COM implementation of `IAudioEndpointVolumeCallback` (avoids needing `windows-core`
/// directly in `Cargo.toml` for the `#[implement]` macro).
#[repr(C)]
struct MicCallbackObj {
    vtbl: *const IAudioEndpointVolumeCallback_Vtbl,
    ref_count: AtomicU32,
    notify: isize,
    msg: u32,
    last_muted: AtomicU8,
}

static MIC_CALLBACK_VTBL: IAudioEndpointVolumeCallback_Vtbl = IAudioEndpointVolumeCallback_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: mic_callback_query_interface,
        AddRef: mic_callback_add_ref,
        Release: mic_callback_release,
    },
    OnNotify: mic_callback_on_notify,
};

unsafe extern "system" fn mic_callback_query_interface(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if this.is_null() || iid.is_null() {
        unsafe { *out = std::ptr::null_mut() };
        return E_NOINTERFACE;
    }
    let requested = unsafe { *iid };
    if requested == IUnknown::IID || requested == IAudioEndpointVolumeCallback::IID {
        unsafe { mic_callback_add_ref(this) };
        unsafe { *out = this };
        S_OK
    } else {
        unsafe { *out = std::ptr::null_mut() };
        E_NOINTERFACE
    }
}

unsafe extern "system" fn mic_callback_add_ref(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    let obj = unsafe { &*(this as *const MicCallbackObj) };
    obj.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn mic_callback_release(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    let obj_ptr = this as *mut MicCallbackObj;
    let prev = unsafe { (*obj_ptr).ref_count.fetch_sub(1, Ordering::Release) };
    if prev == 1 {
        fence(Ordering::Acquire);
        // SAFETY: `obj_ptr` was allocated with `Box::into_raw` and its ref count reached 0.
        unsafe { drop(Box::from_raw(obj_ptr)) };
    }
    prev.saturating_sub(1)
}

unsafe extern "system" fn mic_callback_on_notify(
    this: *mut c_void,
    pnotify: *mut AUDIO_VOLUME_NOTIFICATION_DATA,
) -> HRESULT {
    if this.is_null() {
        return E_POINTER;
    }
    let obj = unsafe { &*(this as *const MicCallbackObj) };
    let should_post = if pnotify.is_null() {
        true
    } else {
        let muted = u8::from(unsafe { (*pnotify).bMuted.as_bool() });
        obj.last_muted.swap(muted, Ordering::Relaxed) != muted
    };
    if should_post {
        let hwnd = HWND(obj.notify as *mut c_void);
        if !hwnd.0.is_null() {
            // SAFETY: `PostMessageW` is thread-safe and non-blocking from Core Audio callback threads.
            let _ = unsafe { PostMessageW(Some(hwnd), obj.msg, WPARAM(0), LPARAM(0)) };
        }
    }
    S_OK
}

impl MicCallbackObj {
    fn into_interface(notify: HWND, msg: u32, initial_muted: u8) -> IAudioEndpointVolumeCallback {
        let boxed = Box::new(Self {
            vtbl: &MIC_CALLBACK_VTBL,
            ref_count: AtomicU32::new(1),
            notify: notify.0 as isize,
            msg,
            last_muted: AtomicU8::new(initial_muted),
        });
        let raw = Box::into_raw(boxed) as *mut c_void;
        // SAFETY: `raw` points to a `#[repr(C)]` struct whose first field is a valid
        // `IAudioEndpointVolumeCallback_Vtbl` pointer and starts with ref count 1.
        unsafe { IAudioEndpointVolumeCallback::from_raw(raw) }
    }
}

/// Active subscription to default-microphone mute notifications.
///
/// Unregisters its `IAudioEndpointVolumeCallback` automatically when dropped.
pub struct MicWatch {
    callback: IAudioEndpointVolumeCallback,
    volume: IAudioEndpointVolume,
}

impl MicWatch {
    /// Subscribe to mute-state changes on the default capture endpoint (`eCapture`, `eConsole`).
    ///
    /// Posts `msg` to `notify` whenever the microphone mute state changes. Returns `None` if
    /// `notify` is null, no capture device exists, or registration fails.
    ///
    /// Requires COM to already be initialized on the calling thread.
    pub fn start(notify: HWND, msg: u32) -> Option<Self> {
        if notify.0.is_null() {
            return None;
        }
        let volume = default_capture_volume().ok()?;
        let initial_muted = unsafe { volume.GetMute() }
            .map(|b| u8::from(b.as_bool()))
            .unwrap_or(MUTE_UNKNOWN);
        let callback = MicCallbackObj::into_interface(notify, msg, initial_muted);
        // SAFETY: Valid COM callback interface registered against `volume`.
        unsafe { volume.RegisterControlChangeNotify(&callback) }.ok()?;
        Some(Self { callback, volume })
    }
}

impl Drop for MicWatch {
    fn drop(&mut self) {
        // SAFETY: Matches the `RegisterControlChangeNotify` performed in `MicWatch::start`.
        let _ = unsafe { self.volume.UnregisterControlChangeNotify(&self.callback) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn devs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(id, name)| ((*id).to_string(), (*name).to_string()))
            .collect()
    }

    #[test]
    fn cycle_target_zero_and_one_device() {
        let empty = devs(&[]);
        assert_eq!(cycle_target(&empty, None), None);
        assert_eq!(cycle_target(&empty, Some("a")), None);

        let one = devs(&[("a", "Headset")]);
        assert_eq!(cycle_target(&one, Some("a")), None);
        assert_eq!(cycle_target(&one, Some("missing")), None);
        assert_eq!(cycle_target(&one, None), None);
    }

    #[test]
    fn cycle_target_two_devices_wraps() {
        let two = devs(&[("a", "Headset"), ("b", "Speakers")]);
        assert_eq!(cycle_target(&two, Some("a")), Some(1));
        assert_eq!(cycle_target(&two, Some("b")), Some(0));
    }

    #[test]
    fn cycle_target_three_devices_wraps() {
        let three = devs(&[("a", "Headset"), ("b", "Speakers"), ("c", "Monitor")]);
        assert_eq!(cycle_target(&three, Some("a")), Some(1));
        assert_eq!(cycle_target(&three, Some("b")), Some(2));
        assert_eq!(cycle_target(&three, Some("c")), Some(0));
    }

    #[test]
    fn cycle_target_absent_or_none_starts_at_zero() {
        let three = devs(&[("a", "Headset"), ("b", "Speakers"), ("c", "Monitor")]);
        assert_eq!(cycle_target(&three, Some("unknown")), Some(0));
        assert_eq!(cycle_target(&three, None), Some(0));
    }

    #[test]
    fn mic_callback_com_identity_and_refcount() {
        let cb = MicCallbackObj::into_interface(HWND(std::ptr::null_mut()), 0, 0);
        // QueryInterface for IUnknown and IAudioEndpointVolumeCallback must succeed.
        let unk: IUnknown = cb.cast().expect("IUnknown QI");
        let same: IAudioEndpointVolumeCallback = unk.cast().expect("callback QI");
        assert_eq!(cb.as_raw(), same.as_raw());
        // QueryInterface for an unrelated interface must fail with E_NOINTERFACE.
        let wrong: Result<IMMDeviceEnumerator> = cb.cast();
        assert!(wrong.is_err());
        // OnNotify with null HWND must succeed cleanly without posting.
        let mut data = AUDIO_VOLUME_NOTIFICATION_DATA {
            bMuted: true.into(),
            ..Default::default()
        };
        unsafe { cb.OnNotify(&mut data) }.expect("OnNotify");
    }

    #[test]
    #[ignore]
    fn audio_smoke_live() {
        use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE};
        use windows::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
        };

        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    unsafe { CoUninitialize() };
                }
            }
        }

        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let _com = if hr == S_OK || hr == S_FALSE {
            ComGuard(true)
        } else if hr == RPC_E_CHANGED_MODE {
            ComGuard(false)
        } else {
            panic!("CoInitializeEx failed: {hr:?}");
        };

        let mic = mic_muted();
        let outputs = output_devices();
        let default = default_output();
        let next = cycle_target(&outputs, default.as_ref().map(|(id, _)| id.as_str()));
        let policy_ok =
            unsafe { CoCreateInstance::<_, IPolicyConfig>(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL) }
                .is_ok();

        println!("mic_muted: {mic:?}");
        println!("output_devices ({}): {outputs:#?}", outputs.len());
        println!("default_output: {default:?}");
        println!("next cycle_target index: {next:?}");
        println!("IPolicyConfig CoCreateInstance ok: {policy_ok}");
    }
}
