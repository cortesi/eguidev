//! A root surface for pointer automation: a row whose center a floating card
//! covers, a drag pad that publishes the path of its last drag, and a drop
//! target that opens after a drag dwells on it.

use eframe::egui;
use eguidev::{DevUiExt, WidgetMeta, WidgetRole, WidgetRoleMeta};
use serde_json::json;

/// Seconds that a drag must dwell on the drop target before the target opens.
const DWELL_TO_OPEN: f64 = 0.3;

/// The state of the pointer surface.
#[derive(Debug, Default)]
pub struct PointerSurface {
    /// Clicks that reached the row.
    row_clicks: u32,
    /// What the drag pad saw during its last drag.
    drag: PadDrag,
}

/// What the drag pad saw during its last drag.
#[derive(Debug, Default)]
struct PadDrag {
    /// Whether the button was down on the pad in the previous frame.
    down: bool,
    /// The input time of the press.
    pressed_at: f64,
    /// Seconds from the press to the first move.
    held: Option<f64>,
    /// Frames whose drag delta was not zero.
    moves: u32,
    /// The length of the dragged path in points.
    path: f32,
    /// The input time at which the drag entered the drop target.
    entered_target_at: Option<f64>,
    /// Whether the drag dwelt on the drop target long enough to open it.
    opened: bool,
}

impl PointerSurface {
    /// Render the surface. A click on the row reports through `status`.
    pub fn render(&mut self, ui: &mut egui::Ui, status: &mut String) {
        ui.set_min_size(ui.available_size());
        ui.heading("Pointer surface");
        ui.dev_label("pointer.status", status.as_str());
        ui.add_space(24.0);
        self.render_covered_row(ui, status);
        ui.add_space(24.0);
        self.render_drag_pad(ui);
        ui.add_space(24.0);
        // A minimized window runs no frames, so a script cannot restore it.
        // Use this only in a manual check of the minimized-window error.
        if ui.dev_button("pointer.minimize", "Minimize").clicked() {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }

    /// A wide row and a floating card over its center and right side. Only the
    /// left part of the row takes a click.
    fn render_covered_row(&mut self, ui: &mut egui::Ui, status: &mut String) {
        let row = ui.add_sized([360.0, 40.0], egui::Button::new("Row"));
        if row.clicked() {
            self.row_clicks += 1;
            *status = format!("Row clicked {} time(s).", self.row_clicks);
        }
        eguidev::track_response(
            "pointer.row",
            &row,
            WidgetMeta {
                role: WidgetRoleMeta::Plain(WidgetRole::Button),
                label: Some("Row".to_string()),
                visible: true,
                ..Default::default()
            },
        );
        let card_size = egui::vec2(row.rect.width() * 0.75, row.rect.height() + 16.0);
        let card_pos = row.rect.left_top() + egui::vec2(row.rect.width() * 0.3, -8.0);
        let card = egui::Area::new(egui::Id::unique("pointer.card"))
            .order(egui::Order::Foreground)
            .fixed_pos(card_pos)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_size(card_size);
                    ui.label("A card over the row");
                });
            });
        eguidev::track_response(
            "pointer.card",
            &card.response,
            WidgetMeta {
                role: WidgetRoleMeta::Plain(WidgetRole::Unknown),
                label: Some("Card".to_string()),
                visible: true,
                ..Default::default()
            },
        );
    }

    /// A drag pad and a drop target beside it.
    fn render_drag_pad(&mut self, ui: &mut egui::Ui) {
        let (pad, target) = ui
            .horizontal(|ui| {
                let (_, pad) =
                    ui.allocate_exact_size(egui::vec2(300.0, 120.0), egui::Sense::drag());
                let (_, target) =
                    ui.allocate_exact_size(egui::vec2(120.0, 120.0), egui::Sense::hover());
                (pad, target)
            })
            .inner;
        let (time, pointer) = ui.input(|input| (input.time, input.pointer.latest_pos()));
        self.drag.observe(&pad, &target, time, pointer);

        let painter = ui.painter();
        painter.rect_filled(pad.rect, 6.0, egui::Color32::from_rgb(40, 90, 140));
        let target_color = if self.drag.opened {
            egui::Color32::from_rgb(60, 150, 80)
        } else {
            egui::Color32::from_rgb(90, 90, 90)
        };
        painter.rect_filled(target.rect, 6.0, target_color);

        eguidev::track_response(
            "pointer.pad",
            &pad,
            WidgetMeta {
                role: WidgetRoleMeta::Plain(WidgetRole::Unknown),
                label: Some("Drag pad".to_string()),
                visible: true,
                ..Default::default()
            }
            .with_data(json!({
                "moves": self.drag.moves,
                "path": self.drag.path,
                "held_ms": self.drag.held.map(|held| held * 1000.0),
            })),
        );
        eguidev::track_response(
            "pointer.target",
            &target,
            WidgetMeta {
                role: WidgetRoleMeta::Plain(WidgetRole::Unknown),
                label: Some("Drop target".to_string()),
                visible: true,
                ..Default::default()
            }
            .with_data(json!({ "opened": self.drag.opened })),
        );
    }
}

impl PadDrag {
    /// Update the record of the drag from one frame of the pad and the target.
    fn observe(
        &mut self,
        pad: &egui::Response,
        target: &egui::Response,
        time: f64,
        pointer: Option<egui::Pos2>,
    ) {
        let down = pad.is_pointer_button_down_on();
        if down && !self.down {
            *self = Self {
                pressed_at: time,
                ..Self::default()
            };
        }
        self.down = down;
        if pad.dragged() {
            let delta = pad.drag_delta();
            if delta != egui::Vec2::ZERO {
                self.moves += 1;
                self.path += delta.length();
                self.held.get_or_insert(time - self.pressed_at);
            }
        }
        let over_target = pointer.is_some_and(|pos| target.rect.contains(pos));
        if over_target && (down || pad.drag_stopped()) {
            let entered = *self.entered_target_at.get_or_insert(time);
            if time - entered >= DWELL_TO_OPEN {
                self.opened = true;
            }
        } else if !over_target {
            self.entered_target_at = None;
        }
    }
}
