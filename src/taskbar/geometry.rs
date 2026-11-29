//! Pure layout math for positioning the taskbar battery strip.

/// Rectangle in pixels (screen or client coordinates, depending on the caller).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// How the batteries are presented, from most to least room needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripMode {
    /// Device icon + number for each device.
    Full,
    /// Numbers only.
    Compact,
    /// Not enough room in the taskbar: use tray icons instead.
    Fallback,
}

/// Gap kept on each side of the strip, in pixels at 96 DPI.
pub const GAP_PX: i32 = 8;

/// Scales a length given at 96 DPI to `dpi`, rounding to nearest.
pub fn scale(px_at_96: i32, dpi: u32) -> i32 {
    (px_at_96 * dpi as i32 + 48) / 96
}

/// Picks the presentation that fits between `free_left` (right edge of the last
/// Windows button) and `tray_left` (left edge of the notification area).
pub fn choose_mode(free_left: i32, tray_left: i32, full_w: i32, compact_w: i32, dpi: u32) -> StripMode {
    let available = tray_left - free_left - 2 * scale(GAP_PX, dpi);
    if full_w <= available {
        StripMode::Full
    } else if compact_w <= available {
        StripMode::Compact
    } else {
        StripMode::Fallback
    }
}

/// Where the strip goes: right-aligned just left of the tray, full taskbar height.
/// Returned coordinates are client-relative to the taskbar.
pub fn strip_rect(taskbar: Rect, tray_left: i32, width: i32, dpi: u32) -> Rect {
    let right = tray_left - scale(2, dpi);
    Rect { left: right - width, top: 0, right, bottom: taskbar.height() }
}

/// Conservative guess for the right edge of the centered app buttons, used when
/// UI Automation cannot tell us (assumes up to ~600 px of centered buttons at 96 DPI).
pub fn fallback_free_left(taskbar: Rect, dpi: u32) -> i32 {
    taskbar.left + taskbar.width() / 2 + scale(300, dpi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_when_room() {
        assert_eq!(choose_mode(748, 1105, 150, 100, 96), StripMode::Full);
    }
    #[test]
    fn compact_when_tight() {
        assert_eq!(choose_mode(960, 1105, 150, 100, 96), StripMode::Compact); // avail 129
    }
    #[test]
    fn fallback_when_no_room() {
        assert_eq!(choose_mode(1040, 1105, 150, 100, 96), StripMode::Fallback); // avail 49
    }
    #[test]
    fn gap_scales_with_dpi() {
        assert_eq!(scale(8, 144), 12);
        assert_eq!(choose_mode(748, 1105, 333, 100, 144), StripMode::Full);
        assert_eq!(choose_mode(748, 1105, 334, 100, 144), StripMode::Compact);
    }
    #[test]
    fn strip_sits_left_of_tray() {
        let r = strip_rect(Rect { left: 0, top: 0, right: 1920, bottom: 48 }, 1680, 120, 96);
        assert_eq!(r, Rect { left: 1558, top: 0, right: 1678, bottom: 48 });
    }
    #[test]
    fn fallback_estimate() {
        assert_eq!(fallback_free_left(Rect { left: 0, top: 0, right: 1920, bottom: 48 }, 96), 1260);
    }
}
