//! Direct2D (software) and DirectWrite rendering for the quick-settings panel.

use std::ffi::c_void;

use windows::core::{w, PCWSTR, Result};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
    D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_BRUSH_PROPERTIES,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_BRUSH_PROPERTIES,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

/// Construct a 2D point matching Direct2D's `Vector2` without requiring the `Foundation_Numerics` feature.
macro_rules! pt2 {
    ($x:expr, $y:expr) => {{
        let mut p = D2D1_ELLIPSE::default().point;
        p.X = $x;
        p.Y = $y;
        p
    }};
}

use crate::panel::layout::{self, Layout};
use crate::panel::model::{fmt_mem, BatteryRow, PanelAction, PanelModel, Thumbnail, TileId, TileView};
use crate::strip_text::{device_glyph, Tone};
use crate::taskbar::geometry::Rect;
use crate::taskbar::theme::Theme;

// Segoe Fluent Icons code points specified for the panel.
const GLYPH_MIC_ON: &str = "\u{E720}";
const GLYPH_MIC_MUTED: &str = "\u{F781}";
const GLYPH_OUTPUT: &str = "\u{E7F5}";
const GLYPH_POMODORO: &str = "\u{E916}";
const GLYPH_AWAKE: &str = "\u{E708}";
const GLYPH_CAPTURE: &str = "\u{E924}";
const GLYPH_MUSIC: &str = "\u{EC4F}";
const GLYPH_PLAY: &str = "\u{E768}";
const GLYPH_PAUSE: &str = "\u{E769}";
const GLYPH_PREV: &str = "\u{E892}";
const GLYPH_NEXT: &str = "\u{E893}";

/// Transient mouse hover and keyboard focus state drawn over the panel model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InteractionState {
    pub hover: Option<PanelAction>,
    pub focus: Option<PanelAction>,
}

/// Software Direct2D + DirectWrite renderer owned by an open `PanelWindow`.
///
/// Created on panel open and dropped on panel close so no Direct2D resources stay resident
/// while the panel is closed.
pub struct PanelRenderer {
    d2d_factory: ID2D1Factory,
    _dwrite_factory: IDWriteFactory,
    rt: ID2D1HwndRenderTarget,
    theme: Theme,
    dpi: u32,

    // Text formats (sizes in 96-DPI DIPs; Direct2D scales automatically via SetDpi).
    fmt_tile_icon: IDWriteTextFormat,
    fmt_tile_label: IDWriteTextFormat,
    fmt_tile_sublabel: IDWriteTextFormat,
    fmt_section_title: IDWriteTextFormat,
    fmt_battery_icon: IDWriteTextFormat,
    fmt_battery_name: IDWriteTextFormat,
    fmt_battery_model: IDWriteTextFormat,
    fmt_battery_pct: IDWriteTextFormat,
    fmt_battery_state: IDWriteTextFormat,
    fmt_media_title: IDWriteTextFormat,
    fmt_media_sub: IDWriteTextFormat,
    fmt_media_placeholder: IDWriteTextFormat,
    fmt_media_icon_sm: IDWriteTextFormat,
    fmt_media_icon_lg: IDWriteTextFormat,
    fmt_sys_label: IDWriteTextFormat,
    fmt_sys_value: IDWriteTextFormat,
}

impl PanelRenderer {
    /// Create a software Direct2D HWND render target and all DirectWrite text formats for `hwnd`.
    pub fn new(hwnd: HWND, size: (i32, i32), theme: Theme, dpi: u32) -> Result<Self> {
        let dpi = dpi.max(96);
        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: dpi as f32,
            dpiY: dpi as f32,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: size.0.max(1) as u32,
                height: size.1.max(1) as u32,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        let rt = unsafe { d2d_factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)? };
        unsafe {
            rt.SetDpi(dpi as f32, dpi as f32);
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }

        let ui_font = w!("Segoe UI Variable Text");
        let icon_font = w!("Segoe Fluent Icons");

        let fmt_tile_icon = create_format(
            &dwrite_factory,
            icon_font,
            18.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            false,
        )?;
        let fmt_tile_label = create_format(
            &dwrite_factory,
            ui_font,
            12.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;
        let fmt_tile_sublabel = create_format(
            &dwrite_factory,
            ui_font,
            11.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;
        let fmt_section_title = create_format(
            &dwrite_factory,
            ui_font,
            12.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_battery_icon = create_format(
            &dwrite_factory,
            icon_font,
            16.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_battery_name = create_format(
            &dwrite_factory,
            ui_font,
            13.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;
        let fmt_battery_model = create_format(
            &dwrite_factory,
            ui_font,
            11.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;
        let fmt_battery_pct = create_format(
            &dwrite_factory,
            ui_font,
            13.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;
        let fmt_battery_state = create_format(
            &dwrite_factory,
            ui_font,
            11.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;
        let fmt_media_title = create_format(
            &dwrite_factory,
            ui_font,
            13.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;
        let fmt_media_sub = create_format(
            &dwrite_factory,
            ui_font,
            12.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;
        let fmt_media_placeholder = create_format(
            &dwrite_factory,
            icon_font,
            18.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_media_icon_sm = create_format(
            &dwrite_factory,
            icon_font,
            13.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_media_icon_lg = create_format(
            &dwrite_factory,
            icon_font,
            14.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_sys_label = create_format(
            &dwrite_factory,
            ui_font,
            12.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;
        let fmt_sys_value = create_format(
            &dwrite_factory,
            ui_font,
            14.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;

        Ok(Self {
            d2d_factory,
            _dwrite_factory: dwrite_factory,
            rt,
            theme,
            dpi,
            fmt_tile_icon,
            fmt_tile_label,
            fmt_tile_sublabel,
            fmt_section_title,
            fmt_battery_icon,
            fmt_battery_name,
            fmt_battery_model,
            fmt_battery_pct,
            fmt_battery_state,
            fmt_media_title,
            fmt_media_sub,
            fmt_media_placeholder,
            fmt_media_icon_sm,
            fmt_media_icon_lg,
            fmt_sys_label,
            fmt_sys_value,
        })
    }

    /// Resize the backing render target to physical pixel dimensions `size`.
    pub fn resize(&mut self, size: (i32, i32)) -> Result<()> {
        let pixel_size = D2D_SIZE_U {
            width: size.0.max(1) as u32,
            height: size.1.max(1) as u32,
        };
        unsafe { self.rt.Resize(&pixel_size) }
    }

    /// Render the complete panel frame into the HWND render target.
    pub fn draw(
        &self,
        model: &PanelModel,
        layout: &Layout,
        interaction: InteractionState,
    ) -> Result<()> {
        let palette = Palette::for_theme(self.theme);
        let panel_w = px_to_dip(layout.size.0, self.dpi);
        let panel_h = px_to_dip(layout.size.1, self.dpi);

        unsafe {
            self.rt.BeginDraw();
            self.rt.Clear(Some(&palette.panel_bg));
        }

        let draw_res = (|| -> Result<()> {
            self.draw_tiles(model, layout, interaction, &palette)?;
            self.draw_batteries(model, layout, &palette)?;
            self.draw_media(model, layout, interaction, &palette)?;
            self.draw_system(model, layout, &palette)?;
            self.draw_focus_ring(layout, interaction, &palette)?;
            self.draw_outer_border(panel_w, panel_h, &palette)?;
            Ok(())
        })();

        let end_res = unsafe { self.rt.EndDraw(None, None) };
        draw_res?;
        end_res
    }

    fn draw_tiles(
        &self,
        model: &PanelModel,
        layout: &Layout,
        interaction: InteractionState,
        palette: &Palette,
    ) -> Result<()> {
        for (idx, (id, rect)) in layout.tiles.iter().enumerate() {
            let Some(tile) = model.tiles.get(idx) else {
                continue;
            };
            let action = PanelAction::Tile(*id);
            let hovered = tile.enabled && interaction.hover == Some(action);
            self.draw_tile(tile, *rect, hovered, palette)?;
        }
        Ok(())
    }

    fn draw_tile(
        &self,
        tile: &TileView,
        rect: Rect,
        hovered: bool,
        palette: &Palette,
    ) -> Result<()> {
        let r = rect_to_dip(rect, self.dpi);
        let opacity = if tile.enabled { 1.0 } else { 0.40 };

        let bg = if tile.active {
            if hovered {
                palette.tile_active_hover_bg
            } else {
                palette.tile_active_bg
            }
        } else if hovered {
            palette.tile_inactive_hover_bg
        } else {
            palette.tile_inactive_bg
        };

        let fg = if tile.active {
            palette.tile_active_fg
        } else {
            palette.text_primary
        };
        let sub_fg = if tile.active {
            scale_alpha(palette.tile_active_fg, 0.80)
        } else {
            palette.text_muted
        };

        let bg_brush = self.brush(scale_alpha(bg, opacity))?;
        let fg_brush = self.brush(scale_alpha(fg, opacity))?;
        let sub_brush = self.brush(scale_alpha(sub_fg, opacity))?;

        let rounded = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: 8.0,
            radiusY: 8.0,
        };
        unsafe {
            self.rt.FillRoundedRectangle(&rounded, &bg_brush);
        }

        let pad = 10.0;
        let inner_left = r.left + pad;
        let inner_right = (r.right - pad).max(inner_left + 1.0);

        // Top-left icon (18 DIP).
        let icon_rect = D2D_RECT_F {
            left: inner_left,
            top: r.top + pad,
            right: inner_left + 24.0,
            bottom: r.top + pad + 22.0,
        };
        self.draw_text(tile_glyph(tile), &self.fmt_tile_icon, icon_rect, &fg_brush);

        // Bottom-left label (12 DIP) and optional sublabel (11.5 DIP).
        if tile.sublabel.is_empty() {
            let label_rect = D2D_RECT_F {
                left: inner_left,
                top: r.bottom - pad - 16.0,
                right: inner_right,
                bottom: r.bottom - pad + 1.0,
            };
            self.draw_text(&tile.label, &self.fmt_tile_label, label_rect, &fg_brush);
        } else {
            let sub_rect = D2D_RECT_F {
                left: inner_left,
                top: r.bottom - pad - 15.0,
                right: inner_right,
                bottom: r.bottom - pad + 1.0,
            };
            let label_rect = D2D_RECT_F {
                left: inner_left,
                top: sub_rect.top - 16.0,
                right: inner_right,
                bottom: sub_rect.top + 1.0,
            };
            self.draw_text(&tile.label, &self.fmt_tile_label, label_rect, &fg_brush);
            self.draw_text(&tile.sublabel, &self.fmt_tile_sublabel, sub_rect, &sub_brush);
        }

        Ok(())
    }

    fn draw_batteries(
        &self,
        model: &PanelModel,
        layout: &Layout,
        palette: &Palette,
    ) -> Result<()> {
        let muted_brush = self.brush(palette.text_muted)?;
        let header_rect = rect_to_dip(layout.batteries_header, self.dpi);
        self.draw_text("Baterias", &self.fmt_section_title, header_rect, &muted_brush);

        if let Some(empty_rect) = layout.batteries_empty {
            let r = rect_to_dip(empty_rect, self.dpi);
            self.draw_text("Nenhum aparelho", &self.fmt_media_sub, r, &muted_brush);
            return Ok(());
        }

        for (row, rect) in model.batteries.iter().zip(layout.battery_rows.iter()) {
            self.draw_battery_row(row, *rect, palette)?;
        }
        Ok(())
    }

    fn draw_battery_row(&self, row: &BatteryRow, rect: Rect, palette: &Palette) -> Result<()> {
        let r = rect_to_dip(rect, self.dpi);
        let row_h = r.bottom - r.top;

        let primary_color = if row.tone == Tone::Dimmed {
            scale_alpha(palette.text_primary, 0.55)
        } else {
            palette.text_primary
        };
        let pct_color = match row.tone {
            Tone::Normal => palette.text_primary,
            Tone::Low => palette.low,
            Tone::Dimmed => scale_alpha(palette.text_primary, 0.50),
        };
        let fill_color = match row.tone {
            Tone::Normal => palette.accent,
            Tone::Low => palette.low,
            Tone::Dimmed => scale_alpha(palette.text_primary, 0.35),
        };

        let primary_brush = self.brush(primary_color)?;
        let muted_brush = self.brush(palette.text_muted)?;
        let pct_brush = self.brush(pct_color)?;
        let track_brush = self.brush(palette.bar_track)?;
        let fill_brush = self.brush(fill_color)?;

        // Kind icon (16 DIP inside 20 DIP column).
        let icon_w = 20.0;
        let icon_rect = D2D_RECT_F {
            left: r.left,
            top: r.top,
            right: r.left + icon_w,
            bottom: r.bottom,
        };
        self.draw_text(
            device_glyph(row.kind),
            &self.fmt_battery_icon,
            icon_rect,
            &primary_brush,
        );

        // Name (13 DIP) over model (11.5 DIP muted) in a 118 DIP column.
        let name_left = icon_rect.right + 8.0;
        let name_right = name_left + 118.0;
        if row.model.is_empty() {
            let name_rect = D2D_RECT_F {
                left: name_left,
                top: r.top + (row_h - 17.5) * 0.5,
                right: name_right,
                bottom: r.top + (row_h + 17.5) * 0.5,
            };
            self.draw_text(&row.name, &self.fmt_battery_name, name_rect, &primary_brush);
        } else {
            let name_rect = D2D_RECT_F {
                left: name_left,
                top: r.top + 1.0,
                right: name_right,
                bottom: r.top + 18.5,
            };
            let model_rect = D2D_RECT_F {
                left: name_left,
                top: r.top + 19.0,
                right: name_right,
                bottom: r.bottom,
            };
            self.draw_text(&row.name, &self.fmt_battery_name, name_rect, &primary_brush);
            self.draw_text(&row.model, &self.fmt_battery_model, model_rect, &muted_brush);
        }

        // 64 DIP right column with percentage over state word.
        let right_col_w = 64.0;
        let right_col_left = (r.right - right_col_w).max(name_right + 16.0);
        let pct_text = match row.percent {
            Some(p) => format!("{p}%"),
            None => "—".to_string(),
        };
        let pct_rect = D2D_RECT_F {
            left: right_col_left,
            top: r.top + 1.0,
            right: r.right,
            bottom: r.top + 18.5,
        };
        let state_rect = D2D_RECT_F {
            left: right_col_left,
            top: r.top + 19.0,
            right: r.right,
            bottom: r.bottom,
        };
        self.draw_text(&pct_text, &self.fmt_battery_pct, pct_rect, &pct_brush);
        self.draw_text(&row.state_text, &self.fmt_battery_state, state_rect, &muted_brush);

        // Flex progress bar: 6 DIP tall, radius 3 DIP, between name column and right column.
        let bar_left = name_right + 10.0;
        let bar_right = (right_col_left - 10.0).max(bar_left + 4.0);
        let bar_h = 6.0;
        let bar_top = r.top + (row_h - bar_h) * 0.5;
        let track_rect = D2D_RECT_F {
            left: bar_left,
            top: bar_top,
            right: bar_right,
            bottom: bar_top + bar_h,
        };
        let track_rounded = D2D1_ROUNDED_RECT {
            rect: track_rect,
            radiusX: 3.0,
            radiusY: 3.0,
        };
        unsafe {
            self.rt.FillRoundedRectangle(&track_rounded, &track_brush);
        }

        if let Some(pct) = row.percent {
            let frac = (pct.min(100) as f32) / 100.0;
            let bar_w = bar_right - bar_left;
            let fill_w = (bar_w * frac).max(if pct > 0 { 6.0 } else { 0.0 }).min(bar_w);
            if fill_w > 0.0 {
                let fill_rounded = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: bar_left,
                        top: bar_top,
                        right: bar_left + fill_w,
                        bottom: bar_top + bar_h,
                    },
                    radiusX: 3.0,
                    radiusY: 3.0,
                };
                unsafe {
                    self.rt.FillRoundedRectangle(&fill_rounded, &fill_brush);
                }
            }
        }

        Ok(())
    }

    fn draw_media(
        &self,
        model: &PanelModel,
        layout: &Layout,
        interaction: InteractionState,
        palette: &Palette,
    ) -> Result<()> {
        let card = rect_to_dip(layout.media_card, self.dpi);
        let card_brush = self.brush(palette.media_card_bg)?;
        let card_rounded = D2D1_ROUNDED_RECT {
            rect: card,
            radiusX: 8.0,
            radiusY: 8.0,
        };
        unsafe {
            self.rt.FillRoundedRectangle(&card_rounded, &card_brush);
        }

        // 40×40 DIP thumbnail with radius 6 DIP on the left.
        let thumb_size = 40.0;
        let thumb_left = card.left + 10.0;
        let thumb_top = card.top + ((card.bottom - card.top) - thumb_size) * 0.5;
        let thumb_rect = D2D_RECT_F {
            left: thumb_left,
            top: thumb_top,
            right: thumb_left + thumb_size,
            bottom: thumb_top + thumb_size,
        };

        let drawn_thumb = model
            .media
            .as_ref()
            .and_then(|m| m.thumbnail.as_ref())
            .and_then(|t| self.draw_thumbnail(t, thumb_rect).ok());

        if drawn_thumb.is_none() {
            let ph_bg = self.brush(rgb(0x4A, 0x34, 0x70, 1.0))?;
            let ph_fg = self.brush(rgb(0xD3, 0xB8, 0xFF, 1.0))?;
            let ph_rounded = D2D1_ROUNDED_RECT {
                rect: thumb_rect,
                radiusX: 6.0,
                radiusY: 6.0,
            };
            unsafe {
                self.rt.FillRoundedRectangle(&ph_rounded, &ph_bg);
            }
            self.draw_text(
                GLYPH_MUSIC,
                &self.fmt_media_placeholder,
                thumb_rect,
                &ph_fg,
            );
        }

        // Text column sits between thumbnail and prev button.
        let prev_rect = rect_to_dip(layout.media_buttons[0].1, self.dpi);
        let text_left = thumb_rect.right + 10.0;
        let text_right = (prev_rect.left - 8.0).max(text_left + 1.0);

        let primary_brush = self.brush(palette.text_primary)?;
        let muted_brush = self.brush(palette.text_muted)?;

        if let Some(media) = &model.media {
            let has_progress = media
                .position
                .is_some_and(|(_, dur)| !dur.is_zero());
            let title_top = if has_progress {
                card.top + 10.0
            } else {
                card.top + 14.0
            };
            let title_rect = D2D_RECT_F {
                left: text_left,
                top: title_top,
                right: text_right,
                bottom: title_top + 18.0,
            };
            let sub_rect = D2D_RECT_F {
                left: text_left,
                top: title_top + 18.0,
                right: text_right,
                bottom: title_top + 35.0,
            };
            self.draw_text(&media.title, &self.fmt_media_title, title_rect, &primary_brush);
            self.draw_text(&media.subtitle, &self.fmt_media_sub, sub_rect, &muted_brush);

            if let Some((pos, dur)) = media.position {
                if !dur.is_zero() {
                    let prog_top = card.bottom - 13.0;
                    let prog_h = 3.0;
                    let track_brush = self.brush(palette.bar_track)?;
                    let fill_brush = self.brush(palette.accent)?;
                    let track_rect = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: text_left,
                            top: prog_top,
                            right: text_right,
                            bottom: prog_top + prog_h,
                        },
                        radiusX: 1.5,
                        radiusY: 1.5,
                    };
                    unsafe {
                        self.rt.FillRoundedRectangle(&track_rect, &track_brush);
                    }
                    let frac = (pos.as_secs_f32() / dur.as_secs_f32()).clamp(0.0, 1.0);
                    let fill_w = (text_right - text_left) * frac;
                    if fill_w > 0.5 {
                        let fill_rect = D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: text_left,
                                top: prog_top,
                                right: text_left + fill_w,
                                bottom: prog_top + prog_h,
                            },
                            radiusX: 1.5,
                            radiusY: 1.5,
                        };
                        unsafe {
                            self.rt.FillRoundedRectangle(&fill_rect, &fill_brush);
                        }
                    }
                }
            }
        } else {
            let empty_rect = D2D_RECT_F {
                left: text_left,
                top: card.top + ((card.bottom - card.top) - 18.0) * 0.5,
                right: text_right,
                bottom: card.top + ((card.bottom - card.top) + 18.0) * 0.5,
            };
            self.draw_text("Nada tocando", &self.fmt_media_sub, empty_rect, &muted_brush);
        }

        // Media transport buttons: Prev (32), Play/Pause (36, white bg + dark glyph), Next (32).
        let enabled = model.media.is_some();
        let playing = model.media.as_ref().is_some_and(|m| m.playing);
        let opacity = if enabled { 1.0 } else { 0.40 };

        for (action, rect) in &layout.media_buttons {
            let r = rect_to_dip(*rect, self.dpi);
            let hovered = enabled && interaction.hover == Some(*action);
            let cx = (r.left + r.right) * 0.5;
            let cy = (r.top + r.bottom) * 0.5;
            let radius = (r.right - r.left).min(r.bottom - r.top) * 0.5;
            let ellipse = D2D1_ELLIPSE {
                point: pt2!(cx, cy),
                radiusX: radius,
                radiusY: radius,
            };

            match action {
                PanelAction::MediaPlayPause => {
                    let bg = if hovered {
                        rgb(0xE8, 0xE8, 0xE8, opacity)
                    } else {
                        rgb(0xFF, 0xFF, 0xFF, opacity)
                    };
                    let bg_brush = self.brush(bg)?;
                    let fg_brush = self.brush(rgb(0x11, 0x11, 0x11, opacity))?;
                    unsafe {
                        self.rt.FillEllipse(&ellipse, &bg_brush);
                    }
                    if self.theme == Theme::Light {
                        let border_brush = self.brush(scale_alpha(palette.panel_border, opacity))?;
                        unsafe {
                            self.rt.DrawEllipse(&ellipse, &border_brush, 1.0, None);
                        }
                    }
                    let glyph = if playing { GLYPH_PAUSE } else { GLYPH_PLAY };
                    self.draw_text(glyph, &self.fmt_media_icon_lg, r, &fg_brush);
                }
                PanelAction::MediaPrev | PanelAction::MediaNext => {
                    if hovered {
                        let hover_brush = self.brush(palette.media_btn_hover_bg)?;
                        unsafe {
                            self.rt.FillEllipse(&ellipse, &hover_brush);
                        }
                    }
                    let fg_brush = self.brush(scale_alpha(palette.text_primary, opacity))?;
                    let glyph = if *action == PanelAction::MediaPrev {
                        GLYPH_PREV
                    } else {
                        GLYPH_NEXT
                    };
                    self.draw_text(glyph, &self.fmt_media_icon_sm, r, &fg_brush);
                }
                _ => {}
            }
        }

        Ok(())
    }

    fn draw_thumbnail(&self, thumb: &Thumbnail, dest: D2D_RECT_F) -> Result<()> {
        let expected_bytes = (thumb.width as usize)
            .checked_mul(thumb.height as usize)
            .and_then(|px| px.checked_mul(4))
            .unwrap_or(0);
        if thumb.width == 0 || thumb.height == 0 || thumb.bgra_premul.len() < expected_bytes {
            return Err(windows::core::Error::empty());
        }

        let bmp_props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let bitmap = unsafe {
            self.rt.CreateBitmap(
                D2D_SIZE_U {
                    width: thumb.width,
                    height: thumb.height,
                },
                Some(thumb.bgra_premul.as_ptr().cast::<c_void>()),
                thumb.width * 4,
                &bmp_props,
            )?
        };

        let bmp_brush_props = D2D1_BITMAP_BRUSH_PROPERTIES {
            extendModeX: D2D1_EXTEND_MODE_CLAMP,
            extendModeY: D2D1_EXTEND_MODE_CLAMP,
            interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
        };
        let dest_w = (dest.right - dest.left).max(1.0);
        let dest_h = (dest.bottom - dest.top).max(1.0);
        let mut brush_props = D2D1_BRUSH_PROPERTIES::default();
        brush_props.opacity = 1.0;
        brush_props.transform.M11 = dest_w / thumb.width as f32;
        brush_props.transform.M22 = dest_h / thumb.height as f32;
        brush_props.transform.M31 = dest.left;
        brush_props.transform.M32 = dest.top;
        let brush = unsafe {
            self.rt
                .CreateBitmapBrush(&bitmap, Some(&bmp_brush_props), Some(&brush_props))?
        };
        let rounded = D2D1_ROUNDED_RECT {
            rect: dest,
            radiusX: 6.0,
            radiusY: 6.0,
        };
        unsafe {
            self.rt.FillRoundedRectangle(&rounded, &brush);
        }
        Ok(())
    }

    fn draw_system(
        &self,
        model: &PanelModel,
        layout: &Layout,
        palette: &Palette,
    ) -> Result<()> {
        let sys = rect_to_dip(layout.system, self.dpi);
        let bg_brush = self.brush(palette.system_bg)?;
        let border_brush = self.brush(palette.panel_border)?;
        let muted_brush = self.brush(palette.text_muted)?;
        let primary_brush = self.brush(palette.text_primary)?;

        unsafe {
            self.rt.FillRectangle(&sys, &bg_brush);
            self.rt.DrawLine(
                pt2!(sys.left, sys.top + 0.5),
                pt2!(sys.right, sys.top + 0.5),
                &border_brush,
                1.0,
                None,
            );
        }

        let pad_x = 16.0;
        let pad_y = 12.0;
        let gap = 8.0;
        let inner_w = (sys.right - sys.left) - 2.0 * pad_x;

        // Allocate slightly wider middle column so "15,9 / 31,9 GB" fits without truncation,
        // while CPU and GPU comfortably fit "100%" + 44×16 sparkline.
        let mem_w = (inner_w * 0.37).round();
        let side_w = ((inner_w - mem_w - 2.0 * gap) * 0.5).max(80.0);

        let col0_left = sys.left + pad_x;
        let col0_right = col0_left + side_w;
        let col1_left = col0_right + gap;
        let col1_right = col1_left + mem_w;
        let col2_left = col1_right + gap;
        let col2_right = sys.right - pad_x;

        let label_top = sys.top + pad_y;
        let label_bottom = label_top + 16.0;
        let value_top = label_bottom + 4.0;
        let value_bottom = value_top + 20.0;

        // CPU column.
        self.draw_text(
            "CPU",
            &self.fmt_sys_label,
            D2D_RECT_F {
                left: col0_left,
                top: label_top,
                right: col0_right,
                bottom: label_bottom,
            },
            &muted_brush,
        );
        let cpu_val = model
            .system
            .cpu
            .map(|v| format!("{v}%"))
            .unwrap_or_else(|| "—".to_string());
        let spark_w = 44.0;
        let spark_h = 16.0;
        let spark_top = value_top + ((value_bottom - value_top) - spark_h) * 0.5;
        self.draw_text(
            &cpu_val,
            &self.fmt_sys_value,
            D2D_RECT_F {
                left: col0_left,
                top: value_top,
                right: (col0_right - spark_w - 4.0).max(col0_left + 1.0),
                bottom: value_bottom,
            },
            &primary_brush,
        );
        self.draw_sparkline(
            &model.system.cpu_hist,
            D2D_RECT_F {
                left: col0_right - spark_w,
                top: spark_top,
                right: col0_right,
                bottom: spark_top + spark_h,
            },
            palette,
        )?;

        // Memory column.
        self.draw_text(
            "Memória",
            &self.fmt_sys_label,
            D2D_RECT_F {
                left: col1_left,
                top: label_top,
                right: col1_right,
                bottom: label_bottom,
            },
            &muted_brush,
        );
        let mem_val = if model.system.mem_total_gb > 0.0 {
            fmt_mem(model.system.mem_used_gb, model.system.mem_total_gb)
        } else {
            "—".to_string()
        };
        self.draw_text(
            &mem_val,
            &self.fmt_sys_value,
            D2D_RECT_F {
                left: col1_left,
                top: value_top,
                right: col1_right,
                bottom: value_bottom,
            },
            &primary_brush,
        );

        // GPU column.
        self.draw_text(
            "GPU",
            &self.fmt_sys_label,
            D2D_RECT_F {
                left: col2_left,
                top: label_top,
                right: col2_right,
                bottom: label_bottom,
            },
            &muted_brush,
        );
        let gpu_val = model
            .system
            .gpu
            .map(|v| format!("{v}%"))
            .unwrap_or_else(|| "—".to_string());
        self.draw_text(
            &gpu_val,
            &self.fmt_sys_value,
            D2D_RECT_F {
                left: col2_left,
                top: value_top,
                right: (col2_right - spark_w - 4.0).max(col2_left + 1.0),
                bottom: value_bottom,
            },
            &primary_brush,
        );
        self.draw_sparkline(
            &model.system.gpu_hist,
            D2D_RECT_F {
                left: col2_right - spark_w,
                top: spark_top,
                right: col2_right,
                bottom: spark_top + spark_h,
            },
            palette,
        )?;

        Ok(())
    }

    fn draw_sparkline(&self, history: &[u8], rect: D2D_RECT_F, palette: &Palette) -> Result<()> {
        let baseline_brush = self.brush(palette.bar_track)?;
        let line_brush = self.brush(palette.accent)?;
        let fill_brush = self.brush(scale_alpha(palette.accent, 0.20))?;

        let w = (rect.right - rect.left).max(1.0);
        let h = (rect.bottom - rect.top).max(1.0);
        let usable_h = (h - 2.0).max(1.0);

        // Subtle baseline.
        unsafe {
            self.rt.DrawLine(
                pt2!(rect.left, rect.bottom - 0.5),
                pt2!(rect.right, rect.bottom - 0.5),
                &baseline_brush,
                1.0,
                None,
            );
        }

        if history.is_empty() {
            return Ok(());
        }

        if history.len() == 1 {
            let y = rect.bottom - 1.0 - (history[0].min(100) as f32 / 100.0) * usable_h;
            unsafe {
                self.rt.DrawLine(
                    pt2!(rect.left, y),
                    pt2!(rect.right, y),
                    &line_brush,
                    1.5,
                    None,
                );
            }
            return Ok(());
        }

        let step = w / (history.len() - 1) as f32;
        let points: Vec<_> = history
            .iter()
            .enumerate()
            .map(|(i, &val)| {
                let x = rect.left + i as f32 * step;
                let y = rect.bottom - 1.0 - (val.min(100) as f32 / 100.0) * usable_h;
                pt2!(x, y)
            })
            .collect();

        // Translucent area under the sparkline.
        let fill_geo = unsafe { self.d2d_factory.CreatePathGeometry()? };
        let sink = unsafe { fill_geo.Open()? };
        unsafe {
            sink.BeginFigure(
                pt2!(points[0].X, rect.bottom - 1.0),
                D2D1_FIGURE_BEGIN_FILLED,
            );
            for pt in &points {
                sink.AddLine(*pt);
            }
            sink.AddLine(pt2!(points[points.len() - 1].X, rect.bottom - 1.0));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.rt.FillGeometry(&fill_geo, &fill_brush, None);
        }

        // Crisp 1.5 DIP sparkline stroke.
        let line_geo = unsafe { self.d2d_factory.CreatePathGeometry()? };
        let sink = unsafe { line_geo.Open()? };
        unsafe {
            sink.BeginFigure(points[0], D2D1_FIGURE_BEGIN_HOLLOW);
            for pt in &points[1..] {
                sink.AddLine(*pt);
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            self.rt.DrawGeometry(&line_geo, &line_brush, 1.5, None);
        }

        Ok(())
    }

    fn draw_focus_ring(
        &self,
        layout: &Layout,
        interaction: InteractionState,
        palette: &Palette,
    ) -> Result<()> {
        let Some(action) = interaction.focus else {
            return Ok(());
        };
        let Some(rect) = layout::action_rect(layout, action) else {
            return Ok(());
        };

        let r = rect_to_dip(rect, self.dpi);
        let brush = self.brush(palette.focus_ring)?;
        match action {
            PanelAction::Tile(_) => {
                let ring = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: r.left - 1.5,
                        top: r.top - 1.5,
                        right: r.right + 1.5,
                        bottom: r.bottom + 1.5,
                    },
                    radiusX: 9.5,
                    radiusY: 9.5,
                };
                unsafe {
                    self.rt.DrawRoundedRectangle(&ring, &brush, 2.0, None);
                }
            }
            PanelAction::MediaPrev | PanelAction::MediaPlayPause | PanelAction::MediaNext => {
                let cx = (r.left + r.right) * 0.5;
                let cy = (r.top + r.bottom) * 0.5;
                let radius = (r.right - r.left).min(r.bottom - r.top) * 0.5 + 1.5;
                let ellipse = D2D1_ELLIPSE {
                    point: pt2!(cx, cy),
                    radiusX: radius,
                    radiusY: radius,
                };
                unsafe {
                    self.rt.DrawEllipse(&ellipse, &brush, 2.0, None);
                }
            }
            PanelAction::Close => {}
        }
        Ok(())
    }

    fn draw_outer_border(&self, width: f32, height: f32, palette: &Palette) -> Result<()> {
        let brush = self.brush(palette.panel_border)?;
        let rounded = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 0.5,
                top: 0.5,
                right: (width - 0.5).max(1.0),
                bottom: (height - 0.5).max(1.0),
            },
            radiusX: 8.0,
            radiusY: 8.0,
        };
        unsafe {
            self.rt.DrawRoundedRectangle(&rounded, &brush, 1.0, None);
        }
        Ok(())
    }

    fn brush(&self, color: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
        unsafe { self.rt.CreateSolidColorBrush(&color, None) }
    }

    fn draw_text(
        &self,
        s: &str,
        format: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        brush: &ID2D1SolidColorBrush,
    ) {
        if s.is_empty() {
            return;
        }
        let wide: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.rt.DrawText(
                &wide,
                format,
                &rect,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

fn tile_glyph(tile: &TileView) -> &'static str {
    match tile.id {
        TileId::Mic => {
            if tile.active {
                GLYPH_MIC_ON
            } else {
                GLYPH_MIC_MUTED
            }
        }
        TileId::Output => GLYPH_OUTPUT,
        TileId::Pomodoro => GLYPH_POMODORO,
        TileId::Awake => GLYPH_AWAKE,
        TileId::Capture => GLYPH_CAPTURE,
    }
}

fn create_format(
    factory: &IDWriteFactory,
    family: PCWSTR,
    size_dip: f32,
    weight: DWRITE_FONT_WEIGHT,
    text_align: DWRITE_TEXT_ALIGNMENT,
    para_align: DWRITE_PARAGRAPH_ALIGNMENT,
    ellipsis: bool,
) -> Result<IDWriteTextFormat> {
    unsafe {
        let format = factory.CreateTextFormat(
            family,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size_dip,
            w!("pt-BR"),
        )?;
        format.SetTextAlignment(text_align)?;
        format.SetParagraphAlignment(para_align)?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        if ellipsis {
            let sign = factory.CreateEllipsisTrimmingSign(&format)?;
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            format.SetTrimming(&trimming, &sign)?;
        }
        Ok(format)
    }
}

struct Palette {
    panel_bg: D2D1_COLOR_F,
    panel_border: D2D1_COLOR_F,
    text_primary: D2D1_COLOR_F,
    text_muted: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    low: D2D1_COLOR_F,
    tile_active_bg: D2D1_COLOR_F,
    tile_active_hover_bg: D2D1_COLOR_F,
    tile_active_fg: D2D1_COLOR_F,
    tile_inactive_bg: D2D1_COLOR_F,
    tile_inactive_hover_bg: D2D1_COLOR_F,
    bar_track: D2D1_COLOR_F,
    media_card_bg: D2D1_COLOR_F,
    media_btn_hover_bg: D2D1_COLOR_F,
    system_bg: D2D1_COLOR_F,
    focus_ring: D2D1_COLOR_F,
}

impl Palette {
    fn for_theme(theme: Theme) -> Self {
        match theme {
            Theme::Dark => Self {
                panel_bg: rgb(0x2C, 0x2C, 0x2E, 1.0),
                panel_border: rgb(0xFF, 0xFF, 0xFF, 0.10),
                text_primary: rgb(0xFF, 0xFF, 0xFF, 0.96),
                text_muted: rgb(0xFF, 0xFF, 0xFF, 0.62),
                accent: rgb(0x60, 0xCD, 0xFF, 1.0),
                low: rgb(0xF7, 0xB9, 0x55, 1.0),
                tile_active_bg: rgb(0x60, 0xCD, 0xFF, 1.0),
                tile_active_hover_bg: rgb(0x78, 0xD6, 0xFF, 1.0),
                tile_active_fg: rgb(0x0B, 0x1A, 0x22, 1.0),
                tile_inactive_bg: rgb(0xFF, 0xFF, 0xFF, 0.08),
                tile_inactive_hover_bg: rgb(0xFF, 0xFF, 0xFF, 0.14),
                bar_track: rgb(0xFF, 0xFF, 0xFF, 0.12),
                media_card_bg: rgb(0xFF, 0xFF, 0xFF, 0.06),
                media_btn_hover_bg: rgb(0xFF, 0xFF, 0xFF, 0.12),
                system_bg: rgb(0x00, 0x00, 0x00, 0.18),
                focus_ring: rgb(0xFF, 0xFF, 0xFF, 0.92),
            },
            Theme::Light => Self {
                panel_bg: rgb(0xF3, 0xF3, 0xF3, 1.0),
                panel_border: rgb(0x00, 0x00, 0x00, 0.08),
                text_primary: rgb(0x1B, 0x1B, 0x1B, 1.0),
                text_muted: rgb(0x00, 0x00, 0x00, 0.58),
                accent: rgb(0x00, 0x67, 0xC0, 1.0),
                low: rgb(0xB0, 0x6D, 0x00, 1.0),
                tile_active_bg: rgb(0x60, 0xCD, 0xFF, 1.0),
                tile_active_hover_bg: rgb(0x78, 0xD6, 0xFF, 1.0),
                tile_active_fg: rgb(0x0B, 0x1A, 0x22, 1.0),
                tile_inactive_bg: rgb(0x00, 0x00, 0x00, 0.05),
                tile_inactive_hover_bg: rgb(0x00, 0x00, 0x00, 0.09),
                bar_track: rgb(0x00, 0x00, 0x00, 0.12),
                media_card_bg: rgb(0x00, 0x00, 0x00, 0.06),
                media_btn_hover_bg: rgb(0x00, 0x00, 0x00, 0.09),
                system_bg: rgb(0x00, 0x00, 0x00, 0.04),
                focus_ring: rgb(0x1B, 0x1B, 0x1B, 0.90),
            },
        }
    }
}

fn rgb(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

fn scale_alpha(color: D2D1_COLOR_F, factor: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        a: (color.a * factor).clamp(0.0, 1.0),
        ..color
    }
}

fn px_to_dip(px: i32, dpi: u32) -> f32 {
    px as f32 * 96.0 / dpi.max(96) as f32
}

fn rect_to_dip(r: Rect, dpi: u32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: px_to_dip(r.left, dpi),
        top: px_to_dip(r.top, dpi),
        right: px_to_dip(r.right, dpi),
        bottom: px_to_dip(r.bottom, dpi),
    }
}
