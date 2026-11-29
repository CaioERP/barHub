//! Pure panel geometry, hit testing, work-area clamping, and focus order.

use crate::panel::model::{PanelAction, PanelModel, TileId};
use crate::taskbar::geometry::{scale, Rect};

/// Panel width in pixels at 96 DPI.
pub const PANEL_WIDTH_96: i32 = 380;
/// Outer horizontal and top section padding in pixels at 96 DPI.
pub const PAD_96: i32 = 16;
/// Gap between quick-settings tiles in pixels at 96 DPI.
pub const TILE_GAP_96: i32 = 8;
/// Height of a single quick-settings tile in pixels at 96 DPI.
pub const TILE_HEIGHT_96: i32 = 72;
/// Vertical gap between the panel bottom and the top of the taskbar at 96 DPI.
pub const TASKBAR_GAP_96: i32 = 10;

const BATTERIES_HEADER_H_96: i32 = 18;
const BATTERIES_GAP_96: i32 = 10;
const BATTERY_ROW_H_96: i32 = 36;
const BATTERIES_EMPTY_H_96: i32 = 22;

const MEDIA_CARD_PAD_96: i32 = 10;
const MEDIA_CARD_H_96: i32 = 66;
const MEDIA_BTN_SM_96: i32 = 32;
const MEDIA_BTN_LG_96: i32 = 36;
const MEDIA_BTN_GAP_96: i32 = 4;

const SYSTEM_PAD_V_96: i32 = 12;
const SYSTEM_LABEL_H_96: i32 = 16;
const SYSTEM_LABEL_GAP_96: i32 = 4;
const SYSTEM_VALUE_H_96: i32 = 20;
/// Room under the values for the thin usage bars (3 px gap + 4 px bar + 3 px).
const SYSTEM_BAR_H_96: i32 = 10;

/// Computed pixel rectangles for every region and interactive control in the panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Total panel client size `(width, height)` in pixels.
    pub size: (i32, i32),
    /// Bounding rectangle for each tile in display order.
    pub tiles: Vec<(TileId, Rect)>,
    /// Bounding rectangle for each detailed battery row in display order.
    pub battery_rows: Vec<Rect>,
    /// Bounding rectangle for the media card.
    pub media_card: Rect,
    /// Bounding rectangles for `[prev, play/pause, next]` inside `media_card`.
    pub media_buttons: [(PanelAction, Rect); 3],
    /// Bounding rectangle for the full-width system footer.
    pub system: Rect,

    pub(crate) tile_enabled: Vec<bool>,
    pub(crate) media_enabled: bool,
    pub(crate) batteries_header: Rect,
    pub(crate) batteries_empty: Option<Rect>,
}

/// Compute the pixel layout of the panel for `model` at `dpi`.
pub fn layout(model: &PanelModel, dpi: u32) -> Layout {
    let dpi = dpi.max(96);
    let width = scale(PANEL_WIDTH_96, dpi);
    let pad = scale(PAD_96, dpi);
    let tile_gap = scale(TILE_GAP_96, dpi);
    let tile_h = scale(TILE_HEIGHT_96, dpi);

    // 3-column tile grid; distribute remainder pixels left-to-right (e.g. 111, 111, 110 at 96 DPI).
    let inner_w = width - 2 * pad;
    let cols_total = (inner_w - 2 * tile_gap).max(0);
    let base_col_w = cols_total / 3;
    let rem = cols_total % 3;
    let col_widths = [
        base_col_w + i32::from(rem > 0),
        base_col_w + i32::from(rem > 1),
        base_col_w,
    ];
    let col_lefts = [
        pad,
        pad + col_widths[0] + tile_gap,
        pad + col_widths[0] + tile_gap + col_widths[1] + tile_gap,
    ];

    let mut tiles = Vec::with_capacity(model.tiles.len());
    let mut tile_enabled = Vec::with_capacity(model.tiles.len());
    let mut y = pad;

    for (idx, tile) in model.tiles.iter().enumerate() {
        let col = idx % 3;
        let row = idx / 3;
        let top = pad + row as i32 * (tile_h + tile_gap);
        let rect = Rect {
            left: col_lefts[col],
            top,
            right: col_lefts[col] + col_widths[col],
            bottom: top + tile_h,
        };
        tiles.push((tile.id, rect));
        tile_enabled.push(tile.enabled);
    }

    if !model.tiles.is_empty() {
        let num_rows = (model.tiles.len() + 2) / 3;
        y = pad + num_rows as i32 * tile_h + (num_rows.saturating_sub(1) as i32) * tile_gap;
    }

    // Batteries section.
    y += pad;
    let header_h = scale(BATTERIES_HEADER_H_96, dpi);
    let batteries_header = Rect {
        left: pad,
        top: y,
        right: width - pad,
        bottom: y + header_h,
    };
    y = batteries_header.bottom + scale(BATTERIES_GAP_96, dpi);

    let mut battery_rows = Vec::with_capacity(model.batteries.len());
    let batteries_empty;
    if model.batteries.is_empty() {
        let empty_h = scale(BATTERIES_EMPTY_H_96, dpi);
        batteries_empty = Some(Rect {
            left: pad,
            top: y,
            right: width - pad,
            bottom: y + empty_h,
        });
        y += empty_h;
    } else {
        batteries_empty = None;
        let row_h = scale(BATTERY_ROW_H_96, dpi);
        let row_gap = scale(BATTERIES_GAP_96, dpi);
        for idx in 0..model.batteries.len() {
            if idx > 0 {
                y += row_gap;
            }
            battery_rows.push(Rect {
                left: pad,
                top: y,
                right: width - pad,
                bottom: y + row_h,
            });
            y += row_h;
        }
    }

    // Media card.
    y += pad;
    let card_h = scale(MEDIA_CARD_H_96, dpi);
    let media_card = Rect {
        left: pad,
        top: y,
        right: width - pad,
        bottom: y + card_h,
    };

    let card_pad = scale(MEDIA_CARD_PAD_96, dpi);
    let btn_sm = scale(MEDIA_BTN_SM_96, dpi);
    let btn_lg = scale(MEDIA_BTN_LG_96, dpi);
    let btn_gap = scale(MEDIA_BTN_GAP_96, dpi);
    let center_y = media_card.top + media_card.height() / 2;

    let next_right = media_card.right - card_pad;
    let next_rect = Rect {
        left: next_right - btn_sm,
        top: center_y - btn_sm / 2,
        right: next_right,
        bottom: center_y - btn_sm / 2 + btn_sm,
    };
    let play_right = next_rect.left - btn_gap;
    let play_rect = Rect {
        left: play_right - btn_lg,
        top: center_y - btn_lg / 2,
        right: play_right,
        bottom: center_y - btn_lg / 2 + btn_lg,
    };
    let prev_right = play_rect.left - btn_gap;
    let prev_rect = Rect {
        left: prev_right - btn_sm,
        top: center_y - btn_sm / 2,
        right: prev_right,
        bottom: center_y - btn_sm / 2 + btn_sm,
    };

    let media_buttons = [
        (PanelAction::MediaPrev, prev_rect),
        (PanelAction::MediaPlayPause, play_rect),
        (PanelAction::MediaNext, next_rect),
    ];

    y = media_card.bottom;

    // System footer.
    y += pad;
    let sys_h = 2 * scale(SYSTEM_PAD_V_96, dpi)
        + scale(SYSTEM_LABEL_H_96, dpi)
        + scale(SYSTEM_LABEL_GAP_96, dpi)
        + scale(SYSTEM_VALUE_H_96, dpi)
        + scale(SYSTEM_BAR_H_96, dpi);
    let system = Rect {
        left: 0,
        top: y,
        right: width,
        bottom: y + sys_h,
    };
    let height = system.bottom;

    Layout {
        size: (width, height),
        tiles,
        battery_rows,
        media_card,
        media_buttons,
        system,
        tile_enabled,
        media_enabled: model.media.is_some(),
        batteries_header,
        batteries_empty,
    }
}

/// Return the interactive `PanelAction` under client pixel `(x, y)`, ignoring disabled items.
pub fn hit_test(l: &Layout, x: i32, y: i32) -> Option<PanelAction> {
    for (idx, (id, rect)) in l.tiles.iter().enumerate() {
        if l.tile_enabled.get(idx).copied().unwrap_or(false) && contains(*rect, x, y) {
            return Some(PanelAction::Tile(*id));
        }
    }

    if l.media_enabled {
        for (action, rect) in &l.media_buttons {
            if contains(*rect, x, y) {
                return Some(*action);
            }
        }
    }

    None
}

/// Position the panel right-aligned to `anchor_right` and `scale(10, dpi)` above `taskbar_top`,
/// then clamp the resulting rectangle to stay fully inside `work`.
pub fn panel_rect(
    anchor_right: i32,
    taskbar_top: i32,
    size: (i32, i32),
    work: Rect,
    dpi: u32,
) -> Rect {
    let w = size.0.max(1);
    let h = size.1.max(1);
    let gap = scale(TASKBAR_GAP_96, dpi.max(96));

    let mut right = anchor_right;
    let mut left = right - w;
    let mut bottom = taskbar_top - gap;
    let mut top = bottom - h;

    if right > work.right {
        right = work.right;
        left = right - w;
    }
    if left < work.left {
        left = work.left;
        right = (left + w).min(work.right);
    }

    if bottom > work.bottom {
        bottom = work.bottom;
        top = bottom - h;
    }
    if top < work.top {
        top = work.top;
        bottom = (top + h).min(work.bottom);
    }

    Rect {
        left,
        top,
        right,
        bottom,
    }
}

/// Return the keyboard Tab focus order: enabled tiles in display order, followed by
/// prev, play/pause, and next when a media session is active.
pub fn focus_order(l: &Layout, model: &PanelModel) -> Vec<PanelAction> {
    let mut order = Vec::with_capacity(l.tiles.len() + l.media_buttons.len());
    for (id, _) in &l.tiles {
        if let Some(tile) = model.tiles.iter().find(|t| t.id == *id) {
            if tile.enabled {
                order.push(PanelAction::Tile(*id));
            }
        }
    }
    if model.media.is_some() {
        for (action, _) in &l.media_buttons {
            order.push(*action);
        }
    }
    order
}

/// Look up the client bounding rectangle for a focusable/hoverable `PanelAction`.
pub(crate) fn action_rect(l: &Layout, action: PanelAction) -> Option<Rect> {
    match action {
        PanelAction::Tile(id) => l.tiles.iter().find(|(tid, _)| *tid == id).map(|(_, r)| *r),
        PanelAction::MediaPrev | PanelAction::MediaPlayPause | PanelAction::MediaNext => l
            .media_buttons
            .iter()
            .find(|(a, _)| *a == action)
            .map(|(_, r)| *r),
        PanelAction::Close => None,
    }
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DeviceKind;
    use crate::panel::model::{tiles, BatteryRow, MediaView, SystemView};
    use crate::strip_text::Tone;
    use std::time::Duration;

    fn sample_media() -> MediaView {
        MediaView {
            title: "Lofi beats".to_string(),
            subtitle: "Playlist de foco".to_string(),
            position: Some((Duration::from_secs(80), Duration::from_secs(185))),
            playing: true,
            thumbnail: None,
        }
    }

    fn sample_battery(name: &str) -> BatteryRow {
        BatteryRow {
            kind: DeviceKind::Headset,
            name: name.to_string(),
            model: "MCHOSE V9 PRO".to_string(),
            percent: Some(64),
            state_text: "descarregando".to_string(),
            tone: Tone::Normal,
        }
    }

    fn sample_model(mic: Option<bool>, batteries: Vec<BatteryRow>, media: Option<MediaView>) -> PanelModel {
        PanelModel {
            tiles: tiles(mic, Some("MCHOSE V9 PRO"), None, false),
            batteries,
            media,
            system: SystemView {
                cpu: Some(14),
                mem_used_gb: 7.8,
                mem_total_gb: 15.9,
                gpu: Some(3),
                cpu_hist: vec![10, 12, 14],
                gpu_hist: vec![2, 3, 3],
            },
        }
    }

    fn center(r: Rect) -> (i32, i32) {
        ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
    }

    #[test]
    fn layout_width_380_at_96_and_570_at_144() {
        let model = sample_model(Some(false), vec![sample_battery("Fone")], Some(sample_media()));
        assert_eq!(layout(&model, 96).size.0, 380);
        assert_eq!(layout(&model, 144).size.0, 570);
    }

    #[test]
    fn tiles_grid_3_columns() {
        let model = sample_model(Some(false), vec![], None);
        let l = layout(&model, 96);
        assert_eq!(l.tiles.len(), 5);

        assert_eq!(
            l.tiles[0],
            (
                TileId::Mic,
                Rect {
                    left: 16,
                    top: 16,
                    right: 127,
                    bottom: 88,
                }
            )
        );
        assert_eq!(
            l.tiles[1],
            (
                TileId::Output,
                Rect {
                    left: 135,
                    top: 16,
                    right: 246,
                    bottom: 88,
                }
            )
        );
        assert_eq!(
            l.tiles[2],
            (
                TileId::Pomodoro,
                Rect {
                    left: 254,
                    top: 16,
                    right: 364,
                    bottom: 88,
                }
            )
        );
        assert_eq!(
            l.tiles[3],
            (
                TileId::Awake,
                Rect {
                    left: 16,
                    top: 96,
                    right: 127,
                    bottom: 168,
                }
            )
        );
        assert_eq!(
            l.tiles[4],
            (
                TileId::Capture,
                Rect {
                    left: 135,
                    top: 96,
                    right: 246,
                    bottom: 168,
                }
            )
        );
    }

    #[test]
    fn hit_test_tile_and_media_buttons() {
        let model = sample_model(Some(false), vec![sample_battery("Fone")], Some(sample_media()));
        let l = layout(&model, 96);

        for (id, rect) in &l.tiles {
            let (x, y) = center(*rect);
            assert_eq!(hit_test(&l, x, y), Some(PanelAction::Tile(*id)));
        }

        for (action, rect) in &l.media_buttons {
            let (x, y) = center(*rect);
            assert_eq!(hit_test(&l, x, y), Some(*action));
        }

        // Gap between tiles and outside controls do not hit.
        assert_eq!(hit_test(&l, 130, 50), None);
        assert_eq!(hit_test(&l, 4, 4), None);
        let (sx, sy) = center(l.system);
        assert_eq!(hit_test(&l, sx, sy), None);
    }

    #[test]
    fn disabled_tile_does_not_hit() {
        let model = sample_model(None, vec![], None);
        let l = layout(&model, 96);

        // Mic tile is disabled when mic is None.
        let (mx, my) = center(l.tiles[0].1);
        assert_eq!(hit_test(&l, mx, my), None);

        // Enabled sibling tile still hits.
        let (ox, oy) = center(l.tiles[1].1);
        assert_eq!(hit_test(&l, ox, oy), Some(PanelAction::Tile(TileId::Output)));

        // Media buttons do not hit when media is None.
        for (_, rect) in &l.media_buttons {
            let (x, y) = center(*rect);
            assert_eq!(hit_test(&l, x, y), None);
        }

        // Focus order omits disabled Mic tile and disabled media buttons.
        assert_eq!(
            focus_order(&l, &model),
            vec![
                PanelAction::Tile(TileId::Output),
                PanelAction::Tile(TileId::Pomodoro),
                PanelAction::Tile(TileId::Awake),
                PanelAction::Tile(TileId::Capture),
            ]
        );
    }

    #[test]
    fn panel_rect_clamped_to_work_area() {
        let work = Rect {
            left: 0,
            top: 0,
            right: 1366,
            bottom: 728,
        };
        let r = panel_rect(1400, 728, (380, 456), work, 96);
        assert!(r.right <= 1366);
        assert!(r.left >= 0);
        assert!(r.top >= 0);
        assert_eq!(r.bottom, 728 - 10);
        assert_eq!(r.width(), 380);
        assert_eq!(r.height(), 456);

        // Also verify clamping on the left and top edges at 144 DPI.
        let r_left = panel_rect(100, 200, (570, 680), work, 144);
        assert!(r_left.left >= work.left);
        assert!(r_left.right <= work.right);
        assert!(r_left.top >= work.top);
        assert!(r_left.bottom <= work.bottom);
    }

    #[test]
    fn height_grows_with_battery_rows() {
        let h0 = layout(&sample_model(Some(false), vec![], None), 96).size.1;
        let h1 = layout(
            &sample_model(Some(false), vec![sample_battery("Fone")], None),
            96,
        )
        .size
        .1;
        let h2 = layout(
            &sample_model(
                Some(false),
                vec![sample_battery("Fone"), sample_battery("Mouse")],
                None,
            ),
            96,
        )
        .size
        .1;
        let h3 = layout(
            &sample_model(
                Some(false),
                vec![
                    sample_battery("Fone"),
                    sample_battery("Mouse"),
                    sample_battery("Teclado"),
                ],
                None,
            ),
            96,
        )
        .size
        .1;

        assert!(h1 > h0, "expected 1 battery ({h1}) > 0 batteries ({h0})");
        assert!(h2 > h1, "expected 2 batteries ({h2}) > 1 battery ({h1})");
        assert!(h3 > h2, "expected 3 batteries ({h3}) > 2 batteries ({h2})");
    }

    #[test]
    fn focus_order_includes_enabled_tiles_then_media_buttons() {
        let model = sample_model(Some(false), vec![], Some(sample_media()));
        let l = layout(&model, 96);
        assert_eq!(
            focus_order(&l, &model),
            vec![
                PanelAction::Tile(TileId::Mic),
                PanelAction::Tile(TileId::Output),
                PanelAction::Tile(TileId::Pomodoro),
                PanelAction::Tile(TileId::Awake),
                PanelAction::Tile(TileId::Capture),
                PanelAction::MediaPrev,
                PanelAction::MediaPlayPause,
                PanelAction::MediaNext,
            ]
        );
    }
}
