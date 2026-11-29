//! Background and OS services backing the quick-settings panel.

pub mod audio;
pub mod awake;
pub mod media;
pub mod notify;
pub mod pomodoro;
pub mod system;

use windows::Win32::UI::WindowsAndMessaging::WM_APP;

/// Posted by `audio::MicWatch` when the default microphone mute state changes.
pub const WM_APP_MIC: u32 = WM_APP + 7;

/// Posted by `media::MediaService` when the current media session snapshot updates.
pub const WM_APP_MEDIA: u32 = WM_APP + 8;

/// Posted by `system::SystemSampler` when a new CPU/memory/GPU sample is ready.
pub const WM_APP_SYSTEM: u32 = WM_APP + 9;
