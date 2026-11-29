//! Fallback notification-area tray icons when the taskbar has no space.

use std::path::{Path, PathBuf};

use log::warn;
use windows::core::{w, Result};
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, RECT, TRUE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, HICON, ICONINFO, WM_APP,
};

use crate::model::DeviceInfo;
use crate::strip_text::{StripItem, Tone, GLYPH_OTHER};
use crate::taskbar::geometry::scale;

/// Callback message sent to the owner window when a fallback tray icon is clicked.
pub const WM_APP_TRAY: u32 = WM_APP + 2;

/// Dedicated tray icon identifier used for the single plain icon shown when all devices are hidden.
const PLAIN_ICON_UID: u32 = 10_000;

const PIN_HINT_TITLE: &str = "barHub está na bandeja";
const PIN_HINT_BODY: &str =
    "Arraste os ícones do barHub para fora da setinha ^ para deixá-los sempre visíveis.";
const PIN_HINT_MARKER: &str = "pin_hint_shown";

/// Owns one `Shell_NotifyIconW` tray icon per device when the taskbar strip cannot fit,
/// or a single plain tray icon when all devices are hidden from the bar.
pub struct FallbackTray {
    owner: HWND,
    active: Vec<ActiveIcon>,
    plain: Option<ActiveIcon>,
    renderer: Option<IconRenderer>,
}

struct ActiveIcon {
    uid: u32,
    hicon: HICON,
}

impl FallbackTray {
    /// Creates an empty tray controller bound to `owner` (no icons added yet).
    pub fn new(owner: HWND) -> FallbackTray {
        FallbackTray {
            owner,
            active: Vec::new(),
            plain: None,
            renderer: None,
        }
    }

    fn ensure_renderer(&mut self) -> Option<&IconRenderer> {
        if self.renderer.is_none() {
            match IconRenderer::new() {
                Ok(r) => self.renderer = Some(r),
                Err(err) => {
                    warn!("fallback_tray: failed to initialize Direct2D renderer: {err}");
                    return None;
                }
            }
        }
        self.renderer.as_ref()
    }

    fn clear_device_icons(&mut self) {
        for icon in self.active.drain(..) {
            delete_notify_icon(self.owner, icon.uid);
            destroy_icon(icon.hicon);
        }
    }

    fn clear_plain_icon(&mut self) {
        if let Some(icon) = self.plain.take() {
            delete_notify_icon(self.owner, icon.uid);
            destroy_icon(icon.hicon);
        }
    }

    /// Adds or updates one tray icon per entry in `items`, destroying replaced `HICON`s.
    pub fn show(&mut self, items: &[(DeviceInfo, StripItem, String)], dpi: u32) {
        self.clear_plain_icon();
        if items.is_empty() {
            self.hide();
            return;
        }

        if self.ensure_renderer().is_none() {
            return;
        }

        let light_theme = system_uses_light_theme();
        let size = icon_size_px(dpi);

        for (idx, (_info, item, tooltip)) in items.iter().enumerate() {
            let uid = idx as u32;
            let label = icon_label(item);
            let color = tone_color(item.tone, light_theme);

            let new_hicon = match self.renderer.as_ref().unwrap().render_icon(label, color, size) {
                Ok(icon) => icon,
                Err(err) => {
                    warn!("fallback_tray: failed to render icon {uid} ({label}): {err}");
                    continue;
                }
            };

            let mut nid = base_nid(self.owner, uid);
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_APP_TRAY;
            nid.hIcon = new_hicon;
            nid.szTip = encode_utf16_fixed(tooltip);

            if let Some(slot) = self.active.iter_mut().find(|s| s.uid == uid) {
                let modified = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() };
                let ok = if modified {
                    true
                } else {
                    // Explorer may have restarted; re-add the icon.
                    unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() }
                };

                if ok {
                    let old_hicon = std::mem::replace(&mut slot.hicon, new_hicon);
                    destroy_icon(old_hicon);
                } else {
                    warn!("fallback_tray: Shell_NotifyIconW modify/add failed for uid {uid}");
                    destroy_icon(new_hicon);
                }
            } else {
                let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
                if added {
                    self.active.push(ActiveIcon {
                        uid,
                        hicon: new_hicon,
                    });
                } else {
                    warn!("fallback_tray: Shell_NotifyIconW(NIM_ADD) failed for uid {uid}");
                    destroy_icon(new_hicon);
                }
            }
        }

        // Remove any surplus icons if the item count shrank.
        let limit = items.len() as u32;
        let owner = self.owner;
        self.active.retain(|icon| {
            if icon.uid >= limit {
                delete_notify_icon(owner, icon.uid);
                destroy_icon(icon.hicon);
                false
            } else {
                true
            }
        });
    }

    /// Shows a single plain battery tray icon (used when all devices are hidden)
    /// so the user can still right-click to open the menu.
    pub fn show_plain(&mut self, tooltip: &str, dpi: u32) {
        self.clear_device_icons();

        if self.ensure_renderer().is_none() {
            return;
        }

        let light_theme = system_uses_light_theme();
        let size = icon_size_px(dpi);
        let color = tone_color(Tone::Normal, light_theme);

        let new_hicon = match self.renderer.as_ref().unwrap().render_plain_icon(color, size) {
            Ok(icon) => icon,
            Err(err) => {
                warn!("fallback_tray: failed to render plain tray icon: {err}");
                return;
            }
        };

        let mut nid = base_nid(self.owner, PLAIN_ICON_UID);
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = new_hicon;
        nid.szTip = encode_utf16_fixed(tooltip);

        if let Some(slot) = self.plain.as_mut() {
            let modified = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() };
            let ok = if modified {
                true
            } else {
                unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() }
            };

            if ok {
                let old_hicon = std::mem::replace(&mut slot.hicon, new_hicon);
                destroy_icon(old_hicon);
            } else {
                warn!("fallback_tray: Shell_NotifyIconW modify/add failed for plain icon");
                destroy_icon(new_hicon);
            }
        } else {
            let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
            if added {
                self.plain = Some(ActiveIcon {
                    uid: PLAIN_ICON_UID,
                    hicon: new_hicon,
                });
            } else {
                warn!("fallback_tray: Shell_NotifyIconW(NIM_ADD) failed for plain icon");
                destroy_icon(new_hicon);
            }
        }
    }

    /// Removes all tray icons (per-device and plain) and releases icon and Direct2D resources.
    pub fn hide(&mut self) {
        self.clear_device_icons();
        self.clear_plain_icon();
        self.renderer = None;
    }

    /// Sends a one-time balloon explaining how to pin the icons out of the `^` overflow,
    /// recording `state_dir/pin_hint_shown` so it never repeats.
    pub fn show_pin_hint_once(&mut self, state_dir: &Path) {
        let marker = pin_hint_marker_path(state_dir);
        if marker.exists() {
            return;
        }

        let Some(first) = self.active.first() else {
            warn!("fallback_tray: show_pin_hint_once called with no active tray icons");
            return;
        };

        let mut nid = base_nid(self.owner, first.uid);
        nid.uFlags = NIF_INFO;
        nid.szInfoTitle = encode_utf16_fixed(PIN_HINT_TITLE);
        nid.szInfo = encode_utf16_fixed(PIN_HINT_BODY);
        nid.dwInfoFlags = NIIF_INFO;

        let sent = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() };
        if !sent {
            warn!("fallback_tray: failed to display pin hint balloon");
            return;
        }

        if let Err(err) = write_pin_hint_marker(state_dir) {
            warn!(
                "fallback_tray: failed to create marker {}: {err}",
                marker.display()
            );
        }
    }
}

impl Drop for FallbackTray {
    fn drop(&mut self) {
        self.hide();
    }
}

/// Extracts the compact label drawn inside a 16×16 tray icon (number without `%`, or `"—"`).
fn icon_label(item: &StripItem) -> &str {
    let stripped = item.text.strip_suffix('%').unwrap_or(item.text.as_str());
    if stripped.is_empty() {
        "—"
    } else {
        stripped
    }
}

/// Computes the square tray icon size in pixels for `dpi` (16 px at 96 DPI).
fn icon_size_px(dpi: u32) -> i32 {
    scale(16, dpi.max(96)).max(16)
}

/// Maps `Tone` and taskbar theme to Direct2D RGBA color, matching Task 8 rules.
fn tone_color(tone: Tone, light_theme: bool) -> D2D1_COLOR_F {
    match (light_theme, tone) {
        // Dark theme: #ffffff normal, #f7b955 low, #ffffff@50% dimmed.
        (false, Tone::Normal) => rgba(0xff, 0xff, 0xff, 1.0),
        (false, Tone::Low) => rgba(0xf7, 0xb9, 0x55, 1.0),
        (false, Tone::Dimmed) => rgba(0xff, 0xff, 0xff, 0.5),
        // Light theme: #1b1b1b normal, #b06d00 low, #1b1b1b@50% dimmed.
        (true, Tone::Normal) => rgba(0x1b, 0x1b, 0x1b, 1.0),
        (true, Tone::Low) => rgba(0xb0, 0x6d, 0x00, 1.0),
        (true, Tone::Dimmed) => rgba(0x1b, 0x1b, 0x1b, 0.5),
    }
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

/// Encodes `text` as NUL-terminated UTF-16 inside a fixed-size array, never splitting surrogates.
fn encode_utf16_fixed<const N: usize>(text: &str) -> [u16; N] {
    let mut buf = [0u16; N];
    if N == 0 {
        return buf;
    }
    let max_units = N - 1;
    let mut pos = 0;
    let mut tmp = [0u16; 2];
    for ch in text.chars() {
        let encoded = ch.encode_utf16(&mut tmp);
        if pos + encoded.len() > max_units {
            break;
        }
        buf[pos..pos + encoded.len()].copy_from_slice(encoded);
        pos += encoded.len();
    }
    buf
}

/// Converts premultiplied BGRA pixels from Direct2D to straight BGRA expected by `CreateIconIndirect`.
fn unpremultiply_bgra(pixels: &mut [u8]) {
    for px in pixels.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a > 0 && a < 255 {
            px[0] = ((px[0] as u32 * 255 + a / 2) / a).min(255) as u8;
            px[1] = ((px[1] as u32 * 255 + a / 2) / a).min(255) as u8;
            px[2] = ((px[2] as u32 * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

fn pin_hint_marker_path(state_dir: &Path) -> PathBuf {
    state_dir.join(PIN_HINT_MARKER)
}

fn write_pin_hint_marker(state_dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(state_dir)?;
    std::fs::write(pin_hint_marker_path(state_dir), b"1\n")
}

fn base_nid(owner: HWND, uid: u32) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: owner,
        uID: uid,
        ..Default::default()
    }
}

fn delete_notify_icon(owner: HWND, uid: u32) {
    let nid = base_nid(owner, uid);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn destroy_icon(hicon: HICON) {
    if !hicon.is_invalid() {
        unsafe {
            let _ = DestroyIcon(hicon);
        }
    }
}

/// Reads `HKCU\...\Personalize\SystemUsesLightTheme` (1 = Light; missing/0 = Dark).
fn system_uses_light_theme() -> bool {
    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    status == ERROR_SUCCESS && value == 1
}

/// Direct2D/DirectWrite renderer that rasterizes compact text into 32-bpp ARGB `HICON`s.
struct IconRenderer {
    _d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    target: ID2D1DCRenderTarget,
}

impl IconRenderer {
    fn new() -> Result<Self> {
        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

        // Use software rasterization for the CPU DIB target to avoid loading GPU driver DLLs.
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let target = unsafe { d2d_factory.CreateDCRenderTarget(&props)? };
        unsafe {
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }

        Ok(Self {
            _d2d_factory: d2d_factory,
            dwrite_factory,
            target,
        })
    }

    fn make_text_format(&self, font_size: f32) -> Result<IDWriteTextFormat> {
        unsafe {
            let fmt = self.dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size,
                w!("pt-BR"),
            )?;
            fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(fmt)
        }
    }

    fn fit_text_format(&self, wide: &[u16], size: f32) -> Result<IDWriteTextFormat> {
        let initial_size = if wide.len() >= 3 {
            size * 0.56
        } else {
            size * 0.72
        };
        let fmt = self.make_text_format(initial_size)?;
        let layout = unsafe {
            self.dwrite_factory
                .CreateTextLayout(wide, &fmt, size, size)?
        };
        let mut metrics = Default::default();
        unsafe { layout.GetMetrics(&mut metrics)? };

        let max_width = (size - 1.0).max(1.0);
        if metrics.width > max_width {
            let shrunk = (initial_size * (max_width / metrics.width)).max(6.0);
            self.make_text_format(shrunk)
        } else {
            Ok(fmt)
        }
    }

    fn make_glyph_format(&self, font_size: f32) -> Result<IDWriteTextFormat> {
        unsafe {
            let fmt = self.dwrite_factory.CreateTextFormat(
                w!("Segoe Fluent Icons"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size,
                w!("pt-BR"),
            )?;
            fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(fmt)
        }
    }

    fn render_bgra(&self, label: &str, color: D2D1_COLOR_F, size: i32) -> Result<(OwnedDib, Vec<u8>)> {
        let wide: Vec<u16> = label.encode_utf16().collect();
        let format = self.fit_text_format(&wide, size as f32)?;
        self.render_formatted_bgra(&wide, &format, color, size)
    }

    fn render_plain_bgra(&self, color: D2D1_COLOR_F, size: i32) -> Result<(OwnedDib, Vec<u8>)> {
        let wide: Vec<u16> = GLYPH_OTHER.encode_utf16().collect();
        let format = self.make_glyph_format((size as f32 * 0.80).max(8.0))?;
        self.render_formatted_bgra(&wide, &format, color, size)
    }

    fn render_formatted_bgra(
        &self,
        wide: &[u16],
        format: &IDWriteTextFormat,
        color: D2D1_COLOR_F,
        size: i32,
    ) -> Result<(OwnedDib, Vec<u8>)> {
        let dc = OwnedDc::new()?;
        let (color_bmp, pixels) = OwnedDib::new_bgra(dc.0, size, size)?;

        {
            let _selected = SelectedObject::select(dc.0, color_bmp.0.into());
            let bounds = RECT {
                left: 0,
                top: 0,
                right: size,
                bottom: size,
            };
            unsafe {
                self.target.BindDC(dc.0, &bounds)?;
                self.target.BeginDraw();
                self.target.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }));
            }

            let draw_result = unsafe {
                let brush = self.target.CreateSolidColorBrush(&color, None)?;
                let layout_rect = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: size as f32,
                    bottom: size as f32,
                };
                self.target.DrawText(
                    wide,
                    format,
                    &layout_rect,
                    &brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                self.target.EndDraw(None, None)
            };
            draw_result?;
            unsafe {
                let _ = GdiFlush();
            }
        }

        // Convert premultiplied BGRA from D2D to straight BGRA required by CreateIconIndirect.
        unpremultiply_bgra(pixels);
        let snapshot = if cfg!(test) { pixels.to_vec() } else { Vec::new() };
        Ok((color_bmp, snapshot))
    }

    fn icon_from_dib(color_bmp: &OwnedDib, size: i32) -> Result<HICON> {
        let mask_bmp = OwnedBitmap::new_zero_mask(size, size)?;
        let info = ICONINFO {
            fIcon: TRUE,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp.0,
            hbmColor: color_bmp.0,
        };
        unsafe { CreateIconIndirect(&info) }
    }

    fn render_icon(&self, label: &str, color: D2D1_COLOR_F, size: i32) -> Result<HICON> {
        let (color_bmp, _) = self.render_bgra(label, color, size)?;
        Self::icon_from_dib(&color_bmp, size)
    }

    fn render_plain_icon(&self, color: D2D1_COLOR_F, size: i32) -> Result<HICON> {
        let (color_bmp, _) = self.render_plain_bgra(color, size)?;
        Self::icon_from_dib(&color_bmp, size)
    }
}

/// RAII wrapper for a memory `HDC`.
struct OwnedDc(HDC);

impl OwnedDc {
    fn new() -> Result<Self> {
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            Err(windows::core::Error::from_thread())
        } else {
            Ok(Self(dc))
        }
    }
}

impl Drop for OwnedDc {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

/// RAII guard restoring the previous GDI object selected into an `HDC`.
struct SelectedObject {
    dc: HDC,
    prev: HGDIOBJ,
}

impl SelectedObject {
    fn select(dc: HDC, obj: HGDIOBJ) -> Self {
        let prev = unsafe { SelectObject(dc, obj) };
        Self { dc, prev }
    }
}

impl Drop for SelectedObject {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.dc, self.prev);
        }
    }
}

/// RAII wrapper for an `HBITMAP`.
struct OwnedBitmap(HBITMAP);

impl OwnedBitmap {
    fn new_zero_mask(width: i32, height: i32) -> Result<Self> {
        // 1-bpp rows are word-aligned (2 bytes per 16 pixels).
        let stride = ((width as usize + 15) / 16) * 2;
        let bits = vec![0u8; stride * height as usize];
        let bmp = unsafe { CreateBitmap(width, height, 1, 1, Some(bits.as_ptr().cast())) };
        if bmp.is_invalid() {
            Err(windows::core::Error::from_thread())
        } else {
            Ok(Self(bmp))
        }
    }
}

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

/// RAII wrapper for a 32-bpp top-down DIB section and its pixel buffer.
struct OwnedDib(HBITMAP);

impl OwnedDib {
    fn new_bgra<'a>(dc: HDC, width: i32, height: i32) -> Result<(Self, &'a mut [u8])> {
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };

        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp =
            unsafe { CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)? };
        if bmp.is_invalid() || bits.is_null() {
            return Err(windows::core::Error::from_thread());
        }

        let len = (width as usize) * (height as usize) * 4;
        let slice = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), len) };
        slice.fill(0);
        Ok((Self(bmp), slice))
    }
}

impl Drop for OwnedDib {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DeviceKind;

    fn item(text: &str, tone: Tone) -> StripItem {
        StripItem {
            kind: DeviceKind::Headset,
            text: text.to_string(),
            tone,
            charging: false,
        }
    }

    #[test]
    fn icon_label_strips_percent_and_preserves_dash() {
        assert_eq!(icon_label(&item("30%", Tone::Normal)), "30");
        assert_eq!(icon_label(&item("93%", Tone::Normal)), "93");
        assert_eq!(icon_label(&item("100%", Tone::Normal)), "100");
        assert_eq!(icon_label(&item("—", Tone::Dimmed)), "—");
        assert_eq!(icon_label(&item("", Tone::Dimmed)), "—");
    }

    #[test]
    fn icon_size_scales_with_dpi() {
        assert_eq!(icon_size_px(96), 16);
        assert_eq!(icon_size_px(120), 20);
        assert_eq!(icon_size_px(144), 24);
        assert_eq!(icon_size_px(192), 32);
        assert_eq!(icon_size_px(0), 16);
    }

    #[test]
    fn tone_colors_match_task_8_spec() {
        let dark_normal = tone_color(Tone::Normal, false);
        assert_eq!((dark_normal.r, dark_normal.g, dark_normal.b, dark_normal.a), (1.0, 1.0, 1.0, 1.0));

        let dark_low = tone_color(Tone::Low, false);
        assert_eq!(dark_low.r, 0xf7 as f32 / 255.0);
        assert_eq!(dark_low.g, 0xb9 as f32 / 255.0);
        assert_eq!(dark_low.b, 0x55 as f32 / 255.0);
        assert_eq!(dark_low.a, 1.0);

        let dark_dim = tone_color(Tone::Dimmed, false);
        assert_eq!((dark_dim.r, dark_dim.g, dark_dim.b, dark_dim.a), (1.0, 1.0, 1.0, 0.5));

        let light_normal = tone_color(Tone::Normal, true);
        assert_eq!(light_normal.r, 0x1b as f32 / 255.0);
        assert_eq!(light_normal.a, 1.0);

        let light_low = tone_color(Tone::Low, true);
        assert_eq!(light_low.r, 0xb0 as f32 / 255.0);
        assert_eq!(light_low.g, 0x6d as f32 / 255.0);
        assert_eq!(light_low.b, 0.0);

        let light_dim = tone_color(Tone::Dimmed, true);
        assert_eq!(light_dim.r, 0x1b as f32 / 255.0);
        assert_eq!(light_dim.a, 0.5);
    }

    #[test]
    fn encode_utf16_fixed_truncates_safely_with_nul() {
        let title: [u16; 64] = encode_utf16_fixed(PIN_HINT_TITLE);
        let decoded = String::from_utf16_lossy(
            &title[..title.iter().position(|&c| c == 0).unwrap()],
        );
        assert_eq!(decoded, PIN_HINT_TITLE);

        let body: [u16; 256] = encode_utf16_fixed(PIN_HINT_BODY);
        let decoded_body = String::from_utf16_lossy(
            &body[..body.iter().position(|&c| c == 0).unwrap()],
        );
        assert_eq!(decoded_body, PIN_HINT_BODY);

        // Surrogate pair (😀 = 2 UTF-16 code units) must not be split in a 3-unit buffer.
        let small: [u16; 3] = encode_utf16_fixed("a😀");
        assert_eq!(small, ['a' as u16, 0, 0]);
    }

    #[test]
    fn unpremultiply_bgra_restores_straight_rgb() {
        let mut px = [
            0, 0, 0, 0, // transparent
            128, 128, 128, 128, // ~50% premultiplied white
            0x55, 0xb9, 0xf7, 255, // opaque amber
        ];
        unpremultiply_bgra(&mut px);
        assert_eq!(&px[0..4], &[0, 0, 0, 0]);
        assert_eq!(&px[4..8], &[255, 255, 255, 128]);
        assert_eq!(&px[8..12], &[0x55, 0xb9, 0xf7, 255]);
    }

    #[test]
    fn render_icon_produces_valid_hicons_for_all_labels_and_tones() {
        let renderer = IconRenderer::new().expect("D2D/DWrite renderer");
        for &(label, tone, light, dpi) in &[
            ("30", Tone::Normal, false, 96u32),
            ("93", Tone::Normal, true, 96u32),
            ("100", Tone::Normal, false, 96u32),
            ("12", Tone::Low, false, 144u32),
            ("—", Tone::Dimmed, false, 96u32),
        ] {
            let hicon = renderer
                .render_icon(label, tone_color(tone, light), icon_size_px(dpi))
                .expect("render_icon");
            assert!(!hicon.is_invalid());
            destroy_icon(hicon);
        }
    }

    #[test]
    fn render_bgra_draws_crisp_straight_alpha_glyphs() {
        let renderer = IconRenderer::new().expect("D2D/DWrite renderer");

        // Dark normal "30" at 16x16: transparent corners, white glyphs.
        let (_bmp, px) = renderer
            .render_bgra("30", tone_color(Tone::Normal, false), 16)
            .expect("render 30");
        assert_eq!(px[3], 0, "top-left corner should be transparent");
        let opaque_white = px
            .chunks_exact(4)
            .filter(|p| p[3] >= 128 && p[0] >= 245 && p[1] >= 245 && p[2] >= 245)
            .count();
        assert!(opaque_white >= 10, "expected crisp white pixels for '30', got {opaque_white}");

        // Dark low "12" at 16x16: amber (#f7b955 -> BGRA 0x55, 0xb9, 0xf7).
        let (_bmp, px_low) = renderer
            .render_bgra("12", tone_color(Tone::Low, false), 16)
            .expect("render 12");
        let amber_px = px_low
            .chunks_exact(4)
            .filter(|p| {
                p[3] >= 128
                    && (p[2] as i32 - 0xf7).abs() <= 4
                    && (p[1] as i32 - 0xb9).abs() <= 4
                    && (p[0] as i32 - 0x55).abs() <= 4
            })
            .count();
        assert!(amber_px >= 8, "expected amber pixels for low '12', got {amber_px}");

        // Dark dimmed "—" at 16x16: max alpha ~50% (<= 132), straight RGB stays white.
        let (_bmp, px_dim) = renderer
            .render_bgra("—", tone_color(Tone::Dimmed, false), 16)
            .expect("render dash");
        let max_alpha = px_dim.chunks_exact(4).map(|p| p[3]).max().unwrap_or(0);
        assert!(
            (64..=132).contains(&max_alpha),
            "expected dimmed alpha ~128, got {max_alpha}"
        );
        let straight_white_dim = px_dim
            .chunks_exact(4)
            .filter(|p| p[3] >= 64 && p[0] >= 240 && p[1] >= 240 && p[2] >= 240)
            .count();
        assert!(
            straight_white_dim >= 4,
            "expected straight white RGB in dimmed dash, got {straight_white_dim}"
        );

        // 3-digit "100" at 16x16: renders without error and draws visible pixels.
        let (_bmp, px_100) = renderer
            .render_bgra("100", tone_color(Tone::Normal, false), 16)
            .expect("render 100");
        let drawn_100 = px_100.chunks_exact(4).filter(|p| p[3] >= 64).count();
        assert!(drawn_100 >= 15, "expected visible pixels for '100', got {drawn_100}");
    }

    #[test]
    fn pin_hint_marker_created_in_state_dir() {
        let dir = std::env::temp_dir().join(format!("barhub-test-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let marker = pin_hint_marker_path(&dir);
        assert!(!marker.exists());

        write_pin_hint_marker(&dir).expect("write marker");
        assert!(marker.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_plain_icon_produces_valid_hicon_and_visible_glyph() {
        let renderer = IconRenderer::new().expect("D2D/DWrite renderer");

        for &(light, dpi) in &[(false, 96u32), (true, 96u32), (false, 144u32)] {
            let color = tone_color(Tone::Normal, light);
            let size = icon_size_px(dpi);
            let hicon = renderer
                .render_plain_icon(color, size)
                .expect("render_plain_icon");
            assert!(!hicon.is_invalid());
            destroy_icon(hicon);
        }

        let (_bmp, px) = renderer
            .render_plain_bgra(tone_color(Tone::Normal, false), 16)
            .expect("render plain bgra");
        let drawn = px.chunks_exact(4).filter(|p| p[3] >= 64).count();
        assert!(drawn >= 8, "expected visible pixels for plain battery glyph, got {drawn}");
    }
}
