//! The overlay that shows the synthetic pointer of automation, so that a
//! recording shows where each action happens.
//!
//! Times come from the input time of egui, so a glide advances with the
//! frames of its viewport and a test can step it on a virtual clock.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use egui::{Color32, Context, Shape, Stroke};

use crate::{actions::InputAction, registry::lock, types::Pos2, viewports};

/// Seconds that the ripple of a press grows and fades.
const RIPPLE_SECS: f64 = 0.4;

/// Seconds that the label of an action stays before it fades out.
const LABEL_SECS: f64 = 1.5;

/// The outline of the cursor arrow, in points from its tip.
const ARROW: [(f32, f32); 7] = [
    (0.0, 0.0),
    (0.0, 17.0),
    (4.5, 13.0),
    (7.5, 19.5),
    (10.0, 18.5),
    (7.0, 12.0),
    (12.5, 12.0),
];

/// The cursor state of every viewport.
#[derive(Default)]
pub struct CursorOverlay {
    viewports: Mutex<HashMap<egui::ViewportId, ViewportCursor>>,
}

/// The cursor of one viewport.
#[derive(Default)]
struct ViewportCursor {
    /// The point where the cursor shows.
    position: Option<Pos2>,
    /// Presses that egui took, each with the input time of its first frame.
    presses: Vec<Stamped<Pos2>>,
    /// The name of the last high-level action.
    label: Option<Stamped<String>>,
    glide: Option<Glide>,
    /// The holds of `hide`, which keep the cursor out of the frames.
    hidden: usize,
}

/// A value with the input time of the first frame that painted it.
struct Stamped<T> {
    value: T,
    since: Option<f64>,
}

impl<T> Stamped<T> {
    fn new(value: T) -> Self {
        Self { value, since: None }
    }

    /// Seconds from the first frame that painted the value to `time`.
    fn age(&mut self, time: f64) -> f64 {
        time - *self.since.get_or_insert(time)
    }
}

/// A move of the cursor that advances with the frames of its viewport.
struct Glide {
    from: Pos2,
    to: Pos2,
    duration: f64,
    started: Option<f64>,
    done: Arc<AtomicBool>,
}

/// The end of one glide of the cursor.
#[derive(Clone, Debug)]
pub struct GlideHandle {
    done: Arc<AtomicBool>,
}

impl GlideHandle {
    /// Whether a frame painted the cursor at the end of the glide, or a newer
    /// glide replaced it.
    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }
}

impl CursorOverlay {
    /// Follow the pointer input that a frame of `viewport_id` took.
    pub fn observe(&self, viewport_id: egui::ViewportId, actions: &[InputAction]) {
        let mut viewports = lock(&self.viewports, "cursor lock");
        let cursor = viewports.entry(viewport_id).or_default();
        for action in actions {
            match action {
                InputAction::PointerMove { pos } => cursor.position = Some(*pos),
                InputAction::PointerButton { pos, pressed, .. } => {
                    cursor.position = Some(*pos);
                    if *pressed {
                        cursor.presses.push(Stamped::new(*pos));
                    }
                }
                _ => {}
            }
        }
    }

    /// Name the action that the cursor performs next.
    pub fn set_label(&self, viewport_id: egui::ViewportId, label: String) {
        lock(&self.viewports, "cursor lock")
            .entry(viewport_id)
            .or_default()
            .label = Some(Stamped::new(label));
    }

    /// Glide the cursor of `viewport_id` from where it shows to `to` over
    /// `duration`. A cursor that shows nowhere yet starts at `from`.
    pub fn glide_to(
        &self,
        viewport_id: egui::ViewportId,
        from: Option<Pos2>,
        to: Pos2,
        duration: Duration,
    ) -> GlideHandle {
        let done = Arc::new(AtomicBool::new(false));
        let mut viewports = lock(&self.viewports, "cursor lock");
        let cursor = viewports.entry(viewport_id).or_default();
        if let Some(previous) = cursor.glide.take() {
            previous.done.store(true, Ordering::Release);
        }
        cursor.glide = Some(Glide {
            from: cursor.position.or(from).unwrap_or(to),
            to,
            duration: duration.as_secs_f64(),
            started: None,
            done: Arc::clone(&done),
        });
        GlideHandle { done }
    }

    /// Keep the cursor of `viewport_id` out of its frames until `show`.
    pub fn hide(&self, viewport_id: egui::ViewportId) {
        lock(&self.viewports, "cursor lock")
            .entry(viewport_id)
            .or_default()
            .hidden += 1;
    }

    /// Release one hold of `hide`.
    pub fn show(&self, viewport_id: egui::ViewportId) {
        if let Some(cursor) = lock(&self.viewports, "cursor lock").get_mut(&viewport_id) {
            cursor.hidden = cursor.hidden.saturating_sub(1);
        }
    }

    /// Drop the cursors of viewports that left the live set.
    pub fn retain_live(&self, live: &HashSet<egui::ViewportId>) {
        lock(&self.viewports, "cursor lock")
            .retain(|viewport_id, _| viewports::is_live(live, *viewport_id));
    }

    /// Advance the glide of the viewport of `ctx` and, unless `hidden`, paint
    /// its cursor on a layer above every egui layer. A layer painter adds no
    /// egui area, so the cursor takes no input and covers no widget.
    pub fn paint(&self, ctx: &Context, hidden: bool) {
        let viewport_id = ctx.viewport_id();
        let time = ctx.input(|input| input.time);
        let mut viewports = lock(&self.viewports, "cursor lock");
        let Some(cursor) = viewports.get_mut(&viewport_id) else {
            return;
        };
        let animating = cursor.advance(time);
        if animating {
            ctx.request_repaint();
        }
        if hidden || cursor.hidden > 0 {
            return;
        }
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Debug,
            egui::Id::unique("eguidev.cursor"),
        ));
        for press in &mut cursor.presses {
            let progress = (press.age(time) / RIPPLE_SECS) as f32;
            let alpha = ((1.0 - progress) * 200.0) as u8;
            painter.circle_stroke(
                press.value.into(),
                6.0 + progress * 18.0,
                Stroke::new(2.5, Color32::from_rgba_unmultiplied(255, 196, 0, alpha)),
            );
        }
        let Some(position) = cursor.position else {
            return;
        };
        let tip = egui::Pos2::from(position);
        let outline = ARROW
            .iter()
            .map(|&(x, y)| tip + egui::vec2(x, y))
            .collect::<Vec<_>>();
        painter.add(Shape::convex_polygon(
            outline,
            Color32::WHITE,
            Stroke::new(1.5, Color32::BLACK),
        ));
        if let Some(label) = &mut cursor.label {
            let fade = ((LABEL_SECS - label.age(time)) / 0.3).clamp(0.0, 1.0) as f32;
            if fade > 0.0 {
                let galley = painter.layout_no_wrap(
                    label.value.clone(),
                    egui::FontId::proportional(13.0),
                    Color32::WHITE.gamma_multiply(fade),
                );
                let rect = egui::Rect::from_min_size(tip + egui::vec2(16.0, 18.0), galley.size())
                    .expand(4.0);
                painter.rect_filled(rect, 4.0, Color32::from_black_alpha((180.0 * fade) as u8));
                painter.galley(rect.min + egui::vec2(4.0, 4.0), galley, Color32::WHITE);
            }
        }
    }
}

impl ViewportCursor {
    /// Advance the glide and drop the ripples and the label that have ended at
    /// `time`. Return whether anything still moves.
    fn advance(&mut self, time: f64) -> bool {
        if let Some(glide) = &mut self.glide {
            let started = *glide.started.get_or_insert(time);
            let progress = if glide.duration > 0.0 {
                ((time - started) / glide.duration).clamp(0.0, 1.0) as f32
            } else {
                1.0
            };
            self.position = Some(Pos2 {
                x: glide.from.x + (glide.to.x - glide.from.x) * progress,
                y: glide.from.y + (glide.to.y - glide.from.y) * progress,
            });
            if progress >= 1.0 {
                glide.done.store(true, Ordering::Release);
                self.glide = None;
            }
        }
        self.presses
            .retain(|press| press.since.is_none_or(|since| time - since < RIPPLE_SECS));
        if self
            .label
            .as_ref()
            .and_then(|label| label.since)
            .is_some_and(|since| time - since >= LABEL_SECS)
        {
            self.label = None;
        }
        self.glide.is_some() || !self.presses.is_empty() || self.label.is_some()
    }
}

#[cfg(test)]
mod tests {
    use egui::epaint::ClippedShape;

    use super::*;
    use crate::types::Modifiers;

    const POINT: Pos2 = Pos2 { x: 10.0, y: 20.0 };

    /// Run one frame of `ctx` at input `time` that paints `overlay`, and
    /// return the shapes of the frame.
    fn paint_frame(
        ctx: &Context,
        overlay: &CursorOverlay,
        time: f64,
        hidden: bool,
    ) -> Vec<ClippedShape> {
        let input = egui::RawInput {
            time: Some(time),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| overlay.paint(ui.ctx(), hidden));
        let shapes = output.shapes.clone();
        output.drop_without_applying_deltas();
        shapes
    }

    #[test]
    fn a_glide_ends_when_the_frame_time_reaches_its_duration() {
        let overlay = CursorOverlay::default();
        let ctx = Context::default();
        let viewport_id = egui::ViewportId::ROOT;
        overlay.observe(viewport_id, &[InputAction::PointerMove { pos: POINT }]);
        let to = Pos2 { x: 110.0, y: 20.0 };
        let glide = overlay.glide_to(viewport_id, None, to, Duration::from_millis(100));

        paint_frame(&ctx, &overlay, 1.0, false);
        paint_frame(&ctx, &overlay, 1.05, false);
        assert!(!glide.is_done(), "the glide runs for 100 ms of frame time");
        let halfway = lock(&overlay.viewports, "cursor lock")[&viewport_id]
            .position
            .expect("position");
        assert!((halfway.x - 60.0).abs() < 0.5, "{halfway:?}");

        paint_frame(&ctx, &overlay, 1.1, false);
        assert!(glide.is_done());
        assert_eq!(
            lock(&overlay.viewports, "cursor lock")[&viewport_id].position,
            Some(to)
        );
    }

    #[test]
    fn a_new_glide_ends_the_glide_it_replaces() {
        let overlay = CursorOverlay::default();
        let viewport_id = egui::ViewportId::ROOT;
        let first = overlay.glide_to(viewport_id, Some(POINT), POINT, Duration::from_secs(1));
        overlay.glide_to(viewport_id, Some(POINT), POINT, Duration::from_secs(1));
        assert!(first.is_done());
    }

    #[test]
    fn a_hidden_cursor_paints_nothing() {
        let overlay = CursorOverlay::default();
        let ctx = Context::default();
        let viewport_id = egui::ViewportId::ROOT;
        overlay.observe(viewport_id, &[InputAction::PointerMove { pos: POINT }]);

        assert!(!paint_frame(&ctx, &overlay, 1.0, false).is_empty());
        assert!(paint_frame(&ctx, &overlay, 1.1, true).is_empty());
        overlay.hide(viewport_id);
        assert!(paint_frame(&ctx, &overlay, 1.2, false).is_empty());
        overlay.show(viewport_id);
        assert!(!paint_frame(&ctx, &overlay, 1.3, false).is_empty());
    }

    #[test]
    fn a_press_ripple_and_a_label_end_with_frame_time() {
        let overlay = CursorOverlay::default();
        let ctx = Context::default();
        let viewport_id = egui::ViewportId::ROOT;
        overlay.observe(
            viewport_id,
            &[InputAction::PointerButton {
                pos: POINT,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::default(),
            }],
        );
        overlay.set_label(viewport_id, "click row".to_string());
        let shapes = |time| paint_frame(&ctx, &overlay, time, false).len();

        let with_ripple_and_label = shapes(1.0);
        let with_label = shapes(1.01 + RIPPLE_SECS);
        assert!(with_label < with_ripple_and_label);
        assert!(shapes(1.01 + LABEL_SECS) < with_label);
        let cursor = &lock(&overlay.viewports, "cursor lock")[&viewport_id];
        assert!(cursor.presses.is_empty() && cursor.label.is_none());
    }
}
