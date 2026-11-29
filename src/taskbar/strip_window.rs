//! Layered child window rendered with Direct2D and DirectWrite for the taskbar strip.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Once;

use windows::core::{w, Error, PCWSTR, PWSTR, Result};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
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
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, TOOLTIPS_CLASSW, TTF_IDISHWND,
    TTF_SUBCLASS, TTM_ADDTOOLW, TTM_SETMAXTIPWIDTH, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP,
    TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, LoadCursorW, PostMessageW,
    RegisterClassW, SendMessageW, SetParent, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    UpdateLayeredWindow, CW_USEDEFAULT, GWLP_USERDATA, HWND_TOP, IDC_ARROW, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WINDOW_STYLE, WM_APP, WM_ERASEBKGND, WM_LBUTTONUP,
    WM_RBUTTONUP, WNDCLASSW, WS_CHILD, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_VISIBLE,
};

use crate::model::DeviceKind;
use crate::strip_text::{StripItem, Tone};
use crate::taskbar::geometry::Rect;
use crate::taskbar::theme::Theme;

/// Posted to `notify_target` when the user clicks the strip window.
///
/// `wparam` is `0` for left click and `1` for right click.
/// `lparam` packs the screen coordinates `(x, y)` as `(y << 16) | (x & 0xffff)`.
pub const WM_APP_STRIP_CLICK: u32 = WM_APP + 3;

const CLASS_NAME: PCWSTR = w!("barHubStrip");

// Layout dimensions in 96-DPI DIPs; Direct2D scales them automatically via SetDpi.
const TEXT_SIZE_DIP: f32 = 12.0;
const ICON_SIZE_DIP: f32 = 13.0;
const BOLT_SIZE_DIP: f32 = 11.0;
const ICON_TEXT_GAP_DIP: f32 = 6.0;
const ICON_BOLT_GAP_DIP: f32 = 2.0;
const COMPACT_BOLT_TEXT_GAP_DIP: f32 = 3.0;
const ITEM_GAP_DIP: f32 = 14.0;
const PAD_X_DIP: f32 = 6.0;

// Segoe Fluent Icons code points.
const GLYPH_HEADPHONE: &str = "\u{E7F6}";
const GLYPH_MOUSE: &str = "\u{E962}";
const GLYPH_LIGHTNING: &str = "\u{E945}";

static REGISTER_CLASS: Once = Once::new();
static INIT_COMMON_CONTROLS: Once = Once::new();

/// Offscreen 32-bpp top-down premultiplied DIB backing the layered window.
struct DibSurface {
    dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    #[cfg(test)]
    bits: *const u8,
    width: i32,
    height: i32,
}

impl DibSurface {
    fn new(width: i32, height: i32) -> Result<Self> {
        let width = width.max(1);
        let height = height.max(1);
        unsafe {
            let screen_dc = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen_dc));
            if !screen_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
            }
            if dc.is_invalid() {
                return Err(Error::from_thread());
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(
                Some(dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            ) {
                Ok(bmp) => bmp,
                Err(e) => {
                    let _ = DeleteDC(dc);
                    return Err(e);
                }
            };

            let old_bitmap = SelectObject(dc, HGDIOBJ(bitmap.0));
            Ok(Self {
                dc,
                bitmap,
                old_bitmap,
                #[cfg(test)]
                bits: bits.cast::<u8>(),
                width,
                height,
            })
        }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_bitmap);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Layered child window of the Windows 11 taskbar displaying battery items via Direct2D/DirectWrite.
pub struct StripWindow {
    hwnd: HWND,
    tooltip_hwnd: Option<HWND>,
    tooltip_struct_size: u32,
    _d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    render_target: ID2D1DCRenderTarget,
    text_format: IDWriteTextFormat,
    icon_format: IDWriteTextFormat,
    bolt_format: IDWriteTextFormat,
    surface: Option<DibSurface>,
}

impl StripWindow {
    /// Create the strip window as a layered child of `parent` (`Shell_TrayWnd`),
    /// posting click notifications to `notify_target`.
    pub fn create(parent: HWND, notify_target: HWND) -> Result<Self> {
        let hinstance = unsafe { GetModuleHandleW(None)? };
        let hinstance = HINSTANCE(hinstance.0);

        register_window_class(hinstance);

        // Try direct WS_CHILD | WS_EX_LAYERED first (works when the binary embeds a Win8+
        // compatibility manifest). Without a manifest, Windows rejects WS_EX_LAYERED on
        // WS_CHILD at creation time, so fall back to creating a layered WS_POPUP and
        // reparenting it into `parent` with SetParent.
        let hwnd = unsafe {
            match CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                CLASS_NAME,
                w!("barHub"),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                1,
                1,
                Some(parent),
                None,
                Some(hinstance),
                None,
            ) {
                Ok(h) => h,
                Err(_) => {
                    let h = CreateWindowExW(
                        WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                        CLASS_NAME,
                        w!("barHub"),
                        WS_POPUP | WS_VISIBLE,
                        0,
                        0,
                        1,
                        1,
                        None,
                        None,
                        Some(hinstance),
                        None,
                    )?;
                    let _ = SetParent(h, Some(parent));
                    h
                }
            }
        };

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, notify_target.0 as isize);
        }

        let (tooltip_hwnd, tooltip_struct_size) = create_tooltip(hwnd, hinstance);

        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

        // Use software rasterization for the CPU DIB target to avoid loading D3D11/DXGI/GPU
        // user-mode driver DLLs (~50 MB private bytes) for a tiny 2D text strip.
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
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
        let render_target = unsafe { d2d_factory.CreateDCRenderTarget(&rt_props)? };
        unsafe {
            render_target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }

        let text_format =
            create_text_format(&dwrite_factory, w!("Segoe UI Variable Text"), TEXT_SIZE_DIP)?;
        let icon_format =
            create_text_format(&dwrite_factory, w!("Segoe Fluent Icons"), ICON_SIZE_DIP)?;
        let bolt_format =
            create_text_format(&dwrite_factory, w!("Segoe Fluent Icons"), BOLT_SIZE_DIP)?;

        Ok(Self {
            hwnd,
            tooltip_hwnd,
            tooltip_struct_size,
            _d2d_factory: d2d_factory,
            dwrite_factory,
            render_target,
            text_format,
            icon_format,
            bolt_format,
            surface: None,
        })
    }

    /// Measure the required pixel widths `(full_w, compact_w)` for `items` at `dpi`.
    pub fn measure(&self, items: &[StripItem], dpi: u32) -> (i32, i32) {
        if items.is_empty() {
            return (0, 0);
        }
        let full_dip = self.measure_dip(items, false);
        let compact_dip = self.measure_dip(items, true);
        (dip_to_px_ceil(full_dip, dpi), dip_to_px_ceil(compact_dip, dpi))
    }

    /// Position, render, and display the strip window at `rect` (client-relative to the taskbar).
    pub fn show(&mut self, rect: Rect, items: &[StripItem], compact: bool, theme: Theme, dpi: u32) {
        if let Err(e) = self.show_inner(rect, items, compact, theme, dpi) {
            log::error!("StripWindow::show failed: {e}");
        }
    }

    fn show_inner(
        &mut self,
        rect: Rect,
        items: &[StripItem],
        compact: bool,
        theme: Theme,
        dpi: u32,
    ) -> Result<()> {
        let width = rect.width().max(1);
        let height = rect.height().max(1);
        let dpi = dpi.max(96);

        let needs_new_surface = match &self.surface {
            Some(s) => s.width != width || s.height != height,
            None => true,
        };
        if needs_new_surface {
            self.surface = Some(DibSurface::new(width, height)?);
        }

        let surface = self.surface.as_ref().expect("DIB surface initialized");
        self.draw_into_surface(surface.dc, width, height, items, compact, theme, dpi)?;

        unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOP),
                rect.left,
                rect.top,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;

            let size = SIZE {
                cx: width,
                cy: height,
            };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            UpdateLayeredWindow(
                self.hwnd,
                None,
                None,
                Some(&size),
                Some(surface.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
        }
        Ok(())
    }

    /// Update the native tooltip text shown when hovering over the strip window.
    pub fn set_tooltip(&mut self, text: &str) {
        let Some(tooltip_hwnd) = self.tooltip_hwnd else {
            return;
        };
        let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let ti = TTTOOLINFOW {
            cbSize: self.tooltip_struct_size,
            uFlags: TTF_IDISHWND | TTF_SUBCLASS,
            hwnd: self.hwnd,
            uId: self.hwnd.0 as usize,
            lpszText: PWSTR(wide.as_mut_ptr()),
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                tooltip_hwnd,
                TTM_UPDATETIPTEXTW,
                None,
                Some(LPARAM(&ti as *const TTTOOLINFOW as isize)),
            );
        }
    }

    /// Hide the strip window without destroying it.
    pub fn hide(&mut self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// Return the underlying Win32 window handle.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    fn measure_dip(&self, items: &[StripItem], compact: bool) -> f32 {
        let mut total = PAD_X_DIP * 2.0;
        for (idx, item) in items.iter().enumerate() {
            if idx > 0 {
                total += ITEM_GAP_DIP;
            }
            total += self.measure_item_dip(item, compact);
        }
        total
    }

    fn measure_item_dip(&self, item: &StripItem, compact: bool) -> f32 {
        let mut w = 0.0f32;
        if !compact {
            let glyph = device_glyph(item.kind);
            w += self.measure_run_dip(glyph, &self.icon_format);
            if item.charging {
                w += ICON_BOLT_GAP_DIP;
                w += self.measure_run_dip(GLYPH_LIGHTNING, &self.bolt_format);
            }
            w += ICON_TEXT_GAP_DIP;
        } else if item.charging {
            w += self.measure_run_dip(GLYPH_LIGHTNING, &self.bolt_format);
            w += COMPACT_BOLT_TEXT_GAP_DIP;
        }
        w += self.measure_run_dip(&item.text, &self.text_format);
        w
    }

    fn measure_run_dip(&self, s: &str, format: &IDWriteTextFormat) -> f32 {
        let Ok(layout) = self.create_layout(s, format, 1000.0, 100.0) else {
            return 0.0;
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        if unsafe { layout.GetMetrics(&mut metrics) }.is_ok() {
            metrics.widthIncludingTrailingWhitespace
        } else {
            0.0
        }
    }

    fn create_layout(
        &self,
        s: &str,
        format: &IDWriteTextFormat,
        max_width: f32,
        max_height: f32,
    ) -> Result<IDWriteTextLayout> {
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.dwrite_factory
                .CreateTextLayout(&wide, format, max_width, max_height)
        }
    }

    fn draw_into_surface(
        &self,
        dc: HDC,
        width: i32,
        height: i32,
        items: &[StripItem],
        compact: bool,
        theme: Theme,
        dpi: u32,
    ) -> Result<()> {
        let subrect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        let dip_w = px_to_dip(width, dpi);
        let dip_h = px_to_dip(height, dpi);

        unsafe {
            self.render_target.BindDC(dc, &subrect)?;
            self.render_target.SetDpi(dpi as f32, dpi as f32);
            self.render_target.BeginDraw();

            // Nearly-zero alpha (1/255) is visually transparent while keeping the entire
            // strip rectangle hit-testable for mouse clicks and tooltips.
            self.render_target.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0 / 255.0,
            }));

            let content_w = self.measure_dip(items, compact);
            let mut x = ((dip_w - content_w) * 0.5).max(0.0) + PAD_X_DIP;

            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    x += ITEM_GAP_DIP;
                }
                let color = color_for(theme, item.tone);
                let brush = self.render_target.CreateSolidColorBrush(&color, None)?;

                if !compact {
                    let glyph = device_glyph(item.kind);
                    x += self.draw_run(glyph, &self.icon_format, &brush, x, dip_h);
                    if item.charging {
                        x += ICON_BOLT_GAP_DIP;
                        x += self.draw_run(GLYPH_LIGHTNING, &self.bolt_format, &brush, x, dip_h);
                    }
                    x += ICON_TEXT_GAP_DIP;
                } else if item.charging {
                    x += self.draw_run(GLYPH_LIGHTNING, &self.bolt_format, &brush, x, dip_h);
                    x += COMPACT_BOLT_TEXT_GAP_DIP;
                }

                x += self.draw_run(&item.text, &self.text_format, &brush, x, dip_h);
            }

            self.render_target.EndDraw(None, None)?;
        }

        Ok(())
    }

    fn draw_run(
        &self,
        s: &str,
        format: &IDWriteTextFormat,
        brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
        x: f32,
        height_dip: f32,
    ) -> f32 {
        let wide: Vec<u16> = s.encode_utf16().collect();
        let width = self.measure_run_dip(s, format);
        let layout_rect = D2D_RECT_F {
            left: x,
            top: 0.0,
            right: x + width + 4.0,
            bottom: height_dip,
        };
        unsafe {
            self.render_target.DrawText(
                &wide,
                format,
                &layout_rect,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        width
    }
}

impl Drop for StripWindow {
    fn drop(&mut self) {
        unsafe {
            if let Some(tt) = self.tooltip_hwnd.take() {
                let _ = DestroyWindow(tt);
            }
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
                self.hwnd = HWND::default();
            }
        }
    }
}

fn device_glyph(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Headset => GLYPH_HEADPHONE,
        DeviceKind::Mouse => GLYPH_MOUSE,
    }
}

fn create_text_format(
    factory: &IDWriteFactory,
    family: PCWSTR,
    size_dip: f32,
) -> Result<IDWriteTextFormat> {
    unsafe {
        let format = factory.CreateTextFormat(
            family,
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size_dip,
            w!(""),
        )?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(format)
    }
}

fn register_window_class(hinstance: HINSTANCE) {
    REGISTER_CLASS.call_once(|| unsafe {
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(strip_wnd_proc),
            hInstance: hinstance,
            hCursor: cursor,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

fn create_tooltip(strip_hwnd: HWND, hinstance: HINSTANCE) -> (Option<HWND>, u32) {
    INIT_COMMON_CONTROLS.call_once(|| unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_WIN95_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);
    });

    let tooltip_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            None,
            WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX | TTS_ALWAYSTIP),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            Some(strip_hwnd),
            None,
            Some(hinstance),
            None,
        )
    };

    let Ok(tooltip_hwnd) = tooltip_hwnd else {
        return (None, 0);
    };

    // Enable multi-line tooltips when the text contains '\n'.
    unsafe {
        SendMessageW(tooltip_hwnd, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(400)));
    }

    // Try full TTTOOLINFOW size first; fall back to V1 size when running without a ComCtl32 v6 manifest.
    let full_size = size_of::<TTTOOLINFOW>() as u32;
    let v1_size = (size_of::<TTTOOLINFOW>() - size_of::<*mut c_void>()) as u32;

    for struct_size in [full_size, v1_size] {
        let mut empty: [u16; 1] = [0];
        let ti = TTTOOLINFOW {
            cbSize: struct_size,
            uFlags: TTF_IDISHWND | TTF_SUBCLASS,
            hwnd: strip_hwnd,
            uId: strip_hwnd.0 as usize,
            lpszText: PWSTR(empty.as_mut_ptr()),
            ..Default::default()
        };
        let added = unsafe {
            SendMessageW(
                tooltip_hwnd,
                TTM_ADDTOOLW,
                None,
                Some(LPARAM(&ti as *const TTTOOLINFOW as isize)),
            )
        };
        if added.0 != 0 {
            return (Some(tooltip_hwnd), struct_size);
        }
    }

    log::warn!("failed to register tooltip tool on strip window");
    unsafe {
        let _ = DestroyWindow(tooltip_hwnd);
    }
    (None, 0)
}

unsafe extern "system" fn strip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_LBUTTONUP => {
            post_click(hwnd, 0, lparam);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            post_click(hwnd, 1, lparam);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn post_click(hwnd: HWND, button: usize, client_lparam: LPARAM) {
    let target_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if target_raw == 0 {
        return;
    }
    let notify_target = HWND(target_raw as *mut c_void);
    let mut pt = POINT {
        x: (client_lparam.0 & 0xFFFF) as i16 as i32,
        y: ((client_lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    let _ = unsafe { ClientToScreen(hwnd, &mut pt) };
    let packed = pack_screen_coords(pt.x, pt.y);
    let _ = unsafe { PostMessageW(Some(notify_target), WM_APP_STRIP_CLICK, WPARAM(button), packed) };
}

fn color_for(theme: Theme, tone: Tone) -> D2D1_COLOR_F {
    let (r, g, b, a) = match (theme, tone) {
        (Theme::Dark, Tone::Normal) => (0xFF, 0xFF, 0xFF, 1.0),
        (Theme::Dark, Tone::Low) => (0xF7, 0xB9, 0x55, 1.0),
        (Theme::Dark, Tone::Dimmed) => (0xFF, 0xFF, 0xFF, 0.5),
        (Theme::Light, Tone::Normal) => (0x1B, 0x1B, 0x1B, 1.0),
        (Theme::Light, Tone::Low) => (0xB0, 0x6D, 0x00, 1.0),
        (Theme::Light, Tone::Dimmed) => (0x1B, 0x1B, 0x1B, 0.5),
    };
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

fn pack_screen_coords(x: i32, y: i32) -> LPARAM {
    let lo = (x as i16 as u16) as usize;
    let hi = ((y as i16 as u16) as usize) << 16;
    LPARAM((lo | hi) as isize)
}

fn dip_to_px_ceil(dip: f32, dpi: u32) -> i32 {
    let dpi = dpi.max(96) as f32;
    (dip * dpi / 96.0).ceil() as i32
}

fn px_to_dip(px: i32, dpi: u32) -> f32 {
    let dpi = dpi.max(96) as f32;
    px as f32 * 96.0 / dpi
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_theme_colors() {
        let normal = color_for(Theme::Dark, Tone::Normal);
        assert_eq!((normal.r, normal.g, normal.b, normal.a), (1.0, 1.0, 1.0, 1.0));

        let low = color_for(Theme::Dark, Tone::Low);
        assert!((low.r - 0xF7 as f32 / 255.0).abs() < 1e-6);
        assert!((low.g - 0xB9 as f32 / 255.0).abs() < 1e-6);
        assert!((low.b - 0x55 as f32 / 255.0).abs() < 1e-6);
        assert_eq!(low.a, 1.0);

        let dimmed = color_for(Theme::Dark, Tone::Dimmed);
        assert_eq!((dimmed.r, dimmed.g, dimmed.b, dimmed.a), (1.0, 1.0, 1.0, 0.5));
    }

    #[test]
    fn light_theme_colors() {
        let normal = color_for(Theme::Light, Tone::Normal);
        let c = 0x1B as f32 / 255.0;
        assert!((normal.r - c).abs() < 1e-6);
        assert!((normal.g - c).abs() < 1e-6);
        assert!((normal.b - c).abs() < 1e-6);
        assert_eq!(normal.a, 1.0);

        let low = color_for(Theme::Light, Tone::Low);
        assert!((low.r - 0xB0 as f32 / 255.0).abs() < 1e-6);
        assert!((low.g - 0x6D as f32 / 255.0).abs() < 1e-6);
        assert_eq!(low.b, 0.0);
        assert_eq!(low.a, 1.0);

        let dimmed = color_for(Theme::Light, Tone::Dimmed);
        assert!((dimmed.r - c).abs() < 1e-6);
        assert_eq!(dimmed.a, 0.5);
    }

    #[test]
    fn packs_positive_and_negative_screen_coords() {
        let p = pack_screen_coords(1600, 1050);
        assert_eq!((p.0 & 0xFFFF) as i16, 1600);
        assert_eq!(((p.0 >> 16) & 0xFFFF) as i16, 1050);

        let neg = pack_screen_coords(-120, -40);
        assert_eq!((neg.0 & 0xFFFF) as i16, -120);
        assert_eq!(((neg.0 >> 16) & 0xFFFF) as i16, -40);
    }

    #[test]
    fn dip_conversion_scales_with_dpi() {
        assert_eq!(dip_to_px_ceil(100.0, 96), 100);
        assert_eq!(dip_to_px_ceil(100.0, 144), 150);
        assert!((px_to_dip(150, 144) - 100.0).abs() < 1e-5);
    }

    #[test]
    fn create_measure_render_and_drop_strip_window() {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowRect, IsWindow, IsWindowVisible, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        };

        unsafe extern "system" fn test_parent_wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        let hinstance = unsafe { HINSTANCE(GetModuleHandleW(None).unwrap().0) };
        let parent_class = w!("barHubStripTestParent");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(test_parent_wnd_proc),
            hInstance: hinstance,
            lpszClassName: parent_class,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }

        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                parent_class,
                w!("test_parent"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                0,
                0,
                1920,
                80,
                None,
                None,
                Some(hinstance),
                None,
            )
            .expect("create test parent window")
        };

        let items_set1 = vec![
            StripItem {
                kind: DeviceKind::Headset,
                text: "30%".to_string(),
                tone: Tone::Normal,
                charging: false,
            },
            StripItem {
                kind: DeviceKind::Mouse,
                text: "93%".to_string(),
                tone: Tone::Normal,
                charging: true,
            },
        ];
        let items_set2 = vec![
            StripItem {
                kind: DeviceKind::Headset,
                text: "12%".to_string(),
                tone: Tone::Low,
                charging: false,
            },
            StripItem {
                kind: DeviceKind::Mouse,
                text: "—".to_string(),
                tone: Tone::Dimmed,
                charging: false,
            },
        ];

        let strip_hwnd;
        {
            let mut strip = StripWindow::create(parent, parent).expect("create StripWindow");
            strip_hwnd = strip.hwnd();
            assert!(unsafe { IsWindow(Some(strip_hwnd)).as_bool() });
            assert!(strip.tooltip_hwnd.is_some(), "tooltip tool should register");

            let (full_96, compact_96) = strip.measure(&items_set1, 96);
            let (full_144, compact_144) = strip.measure(&items_set1, 144);
            assert!(full_96 > compact_96 && compact_96 > 0);
            assert!(full_144 > full_96 && compact_144 > compact_96);

            let rect = Rect {
                left: 1500,
                top: 0,
                right: 1500 + full_96,
                bottom: 48,
            };
            strip
                .show_inner(rect, &items_set1, false, Theme::Dark, 96)
                .expect("show_inner set 1 should succeed");
            strip.set_tooltip("Fone · 30%\nMouse · 93%");
            assert!(unsafe { IsWindowVisible(strip_hwnd).as_bool() });

            let surface = strip.surface.as_ref().expect("DIB surface created");
            assert_eq!((surface.width, surface.height), (full_96, 48));
            let bytes = unsafe {
                std::slice::from_raw_parts(surface.bits, (surface.width * surface.height * 4) as usize)
            };
            assert_eq!(bytes[3], 1, "top-left background pixel should have alpha=1");
            let mut bright_pixels = 0usize;
            let mut min_y = surface.height;
            let mut max_y = 0;
            for y in 0..surface.height {
                for x in 0..surface.width {
                    let idx = ((y * surface.width + x) * 4) as usize;
                    let a = bytes[idx + 3];
                    if a > 128 {
                        bright_pixels += 1;
                        min_y = min_y.min(y);
                        max_y = max_y.max(y);
                    }
                }
            }
            assert!(bright_pixels > 50, "expected rendered glyph pixels, got {bright_pixels}");
            let center_y = (min_y + max_y) as f32 / 2.0;
            assert!(
                (center_y - 24.0).abs() <= 4.0,
                "rendered content should be vertically centered around y=24, got min_y={min_y} max_y={max_y} center={center_y}"
            );

            let (full2, compact2) = strip.measure(&items_set2, 96);
            let rect2 = Rect {
                left: 1500,
                top: 0,
                right: 1500 + full2,
                bottom: 48,
            };
            strip
                .show_inner(rect2, &items_set2, false, Theme::Light, 96)
                .expect("show_inner set 2 should succeed");
            let surface2 = strip.surface.as_ref().expect("DIB surface resized");
            let bytes2 = unsafe {
                std::slice::from_raw_parts(surface2.bits, (surface2.width * surface2.height * 4) as usize)
            };
            let has_amber = bytes2
                .chunks_exact(4)
                .any(|bgra| bgra[3] > 150 && bgra[2] > bgra[1] && bgra[1] > bgra[0] && bgra[0] < 30);
            assert!(has_amber, "expected amber Tone::Low pixels in Light theme");

            let mut parent_origin = POINT { x: 0, y: 0 };
            let _ = unsafe { ClientToScreen(parent, &mut parent_origin) };
            let mut win_rect = RECT::default();
            unsafe { GetWindowRect(strip_hwnd, &mut win_rect).unwrap() };
            assert_eq!(win_rect.left - parent_origin.x, rect2.left);
            assert_eq!(win_rect.top - parent_origin.y, rect2.top);
            assert_eq!(win_rect.right - win_rect.left, full2);
            assert_eq!(win_rect.bottom - win_rect.top, 48);

            assert!(compact2 < full2 && compact2 > 0);
            let rect_compact = Rect {
                left: 1500,
                top: 0,
                right: 1500 + compact2,
                bottom: 48,
            };
            strip
                .show_inner(rect_compact, &items_set2, true, Theme::Dark, 96)
                .expect("show_inner compact should succeed");

            strip.hide();
            assert!(!unsafe { IsWindowVisible(strip_hwnd).as_bool() });
        }

        assert!(
            !unsafe { IsWindow(Some(strip_hwnd)).as_bool() },
            "Drop should destroy StripWindow HWND"
        );
        unsafe {
            let _ = DestroyWindow(parent);
        }
    }
}
