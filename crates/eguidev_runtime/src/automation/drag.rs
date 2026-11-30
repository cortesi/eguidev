//! Pointer paths and holds of drags.

use std::{iter, mem};

use super::*;

/// The most points that one drag passes before its target.
const MAX_DRAG_VIA: usize = 16;

/// The most pointer moves of one segment of a drag.
const MAX_DRAG_STEPS: u32 = 60;

/// The most pointer moves of one drag. Each move takes one frame.
const MAX_DRAG_MOVES: usize = 240;

/// The path and timing that the options of a drag request. The server places
/// the `via` points in the coordinate space of the drag target.
#[derive(Debug, Clone, Default)]
pub(super) struct DragShape {
    pub(super) via: Vec<Vec2>,
    pub(super) steps: Option<u32>,
    pub(super) hold_ms: Option<u64>,
    pub(super) hold_end_ms: Option<u64>,
    pub(super) modifiers: Modifiers,
    /// The timeout and poll interval of the wait before each hold.
    pub(super) timeout_ms: Option<u64>,
    pub(super) poll_interval_ms: Option<u64>,
}

/// Place a `via` point that is already in viewport-local logical points.
pub(super) fn viewport_point(point: Vec2) -> Result<Pos2, ToolError> {
    Ok(Pos2 {
        x: point.x,
        y: point.y,
    })
}

impl DragShape {
    /// Validate the shape and build the path from `start` to `end`. `place`
    /// converts each `via` point to viewport-local logical points.
    pub(super) fn path(
        self,
        start: Pos2,
        end: Pos2,
        place: impl Fn(Vec2) -> Result<Pos2, ToolError>,
    ) -> Result<DragPath, ToolError> {
        let invalid = |message: String| ToolError::new(ErrorCode::InvalidArgument, message);
        if self.via.len() > MAX_DRAG_VIA {
            return Err(invalid(format!(
                "via must hold at most {MAX_DRAG_VIA} points, got {}",
                self.via.len()
            )));
        }
        let steps = self.steps.unwrap_or(1);
        if !(1..=MAX_DRAG_STEPS).contains(&steps) {
            return Err(invalid(format!(
                "steps must be from 1 to {MAX_DRAG_STEPS}, got {steps}"
            )));
        }
        let moves = (self.via.len() + 1) * steps as usize;
        if moves > MAX_DRAG_MOVES {
            return Err(invalid(format!(
                "a drag makes at most {MAX_DRAG_MOVES} pointer moves, and this one asks for {moves}"
            )));
        }
        let via = self
            .via
            .into_iter()
            .map(|point| {
                if !point.x.is_finite() || !point.y.is_finite() {
                    return Err(invalid("via points must be finite".to_string()));
                }
                place(point)
            })
            .collect::<Result<_, _>>()?;
        let (timeout_ms, poll_interval_ms) =
            super::wait::parameters(self.timeout_ms, self.poll_interval_ms);
        Ok(DragPath {
            start,
            via,
            end,
            steps: steps as u16,
            hold: Duration::from_millis(self.hold_ms.unwrap_or(0)),
            hold_end: Duration::from_millis(self.hold_end_ms.unwrap_or(0)),
            modifiers: self.modifiers,
            timeout_ms,
            poll_interval_ms,
        })
    }
}

/// One drag in viewport-local logical points.
#[derive(Debug, Clone)]
pub(super) struct DragPath {
    start: Pos2,
    /// The points that the pointer passes, in order, before `end`.
    via: Vec<Pos2>,
    end: Pos2,
    /// The pointer moves of each segment.
    steps: u16,
    /// The time between the press and the first move.
    hold: Duration,
    /// The time at the end point before the release.
    hold_end: Duration,
    modifiers: Modifiers,
    timeout_ms: u64,
    poll_interval_ms: u64,
}

impl DragPath {
    /// A straight drag from `start` to `end` with no hold.
    #[cfg(test)]
    pub(super) fn straight(start: Pos2, end: Pos2) -> Self {
        DragShape::default()
            .path(start, end, viewport_point)
            .expect("a straight drag is valid")
    }

    /// The input of the three phases of the drag: the press, the moves, and
    /// the release. Each action needs a frame of its own, and a hold separates
    /// two phases.
    fn phases(&self) -> [Vec<InputAction>; 3] {
        let button = |pos, pressed| InputAction::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: self.modifiers,
        };
        // Land the pointer a frame before pressing. egui reports the whole jump
        // from wherever the pointer was as this frame's pointer delta, and a
        // widget that accumulates drag_delta() would take that jump as part of
        // the drag if the button went down in the same frame.
        let press = vec![
            InputAction::PointerMove { pos: self.start },
            button(self.start, true),
        ];
        let moves = self
            .moves()
            .map(|pos| InputAction::PointerMove { pos })
            .collect();
        // The last move has a frame of its own, so egui reports the drag delta
        // before the release.
        let release = vec![button(self.end, false)];
        [press, moves, release]
    }

    /// The point of each pointer move after the press, in order.
    fn moves(&self) -> impl Iterator<Item = Pos2> + '_ {
        let points = iter::once(self.start)
            .chain(self.via.iter().copied())
            .chain(iter::once(self.end));
        let steps = self.steps;
        points
            .clone()
            .zip(points.skip(1))
            .flat_map(move |(from, to)| {
                (1..=steps).map(move |step| {
                    if step == steps {
                        return to;
                    }
                    let t = f32::from(step) / f32::from(steps);
                    Pos2 {
                        x: from.x + (to.x - from.x) * t,
                        y: from.y + (to.y - from.y) * t,
                    }
                })
            })
    }
}

/// Queue `actions` one frame apart, the first `first` frames after the next
/// drain.
fn queue_frames_apart(
    inner: &Inner,
    viewport_id: egui::ViewportId,
    first: u16,
    actions: Vec<InputAction>,
) {
    for (frames, action) in (first..).zip(actions) {
        inner.queue_action_with_timing(viewport_id, ActionTiming::after_frames(frames), action);
    }
}

/// The part of a drag that its holds queue before its release. If the drag
/// ends early, from an error or because the script deadline drops it, the
/// drop queues a release after the input already queued, so that the button
/// does not stay down in the app.
struct Unreleased<'a> {
    inner: &'a Inner,
    viewport_id: egui::ViewportId,
    modifiers: Modifiers,
    /// The point of the release, and the frames after its first drain at
    /// which it follows every action that the drag queued.
    release_at: Option<(Pos2, u16)>,
}

impl Unreleased<'_> {
    /// Queue `actions` one frame apart from `first`, and move the release of
    /// an early end after them.
    fn queue(&mut self, first: u16, actions: Vec<InputAction>) {
        let last_pos = actions.iter().rev().find_map(|action| match action {
            InputAction::PointerMove { pos } | InputAction::PointerButton { pos, .. } => Some(*pos),
            _ => None,
        });
        let after = first.saturating_add(actions.len() as u16);
        queue_frames_apart(self.inner, self.viewport_id, first, actions);
        if let Some(pos) = last_pos {
            self.release_at = Some((pos, after));
        }
    }
}

impl Drop for Unreleased<'_> {
    fn drop(&mut self) {
        if let Some((pos, after)) = self.release_at {
            self.inner.queue_action_with_timing(
                self.viewport_id,
                ActionTiming::after_frames(after),
                InputAction::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: self.modifiers,
                },
            );
        }
    }
}

impl DevMcpServer {
    /// Queue the input of `path`, which the cursor names `label`. A drag
    /// without a hold queues all of it at once. Before a hold, the drag waits
    /// until the app takes the input queued so far, then holds while frames
    /// continue.
    pub(super) async fn run_drag(
        &self,
        viewport_id: egui::ViewportId,
        path: DragPath,
        label: String,
    ) -> ToolResult<()> {
        self.present_pointer(viewport_id, path.start, || label)
            .await?;
        let [press, moves, release] = path.phases();
        let mut unreleased = Unreleased {
            inner: &self.inner,
            viewport_id,
            modifiers: path.modifiers,
            release_at: None,
        };
        let mut pending = press;
        let mut first = 0;
        for (hold, next) in [(path.hold, moves), (path.hold_end, release)] {
            if !hold.is_zero() {
                unreleased.queue(first, mem::take(&mut pending));
                self.wait_for_input_drain(viewport_id, path.timeout_ms, path.poll_interval_ms)
                    .await?;
                sleep(hold).await;
                // The input after a hold must reach a later frame than the
                // input before it, even when that frame runs a second pass.
                first = 1;
            }
            pending.extend(next);
        }
        queue_frames_apart(&self.inner, viewport_id, first, pending);
        unreleased.release_at = None;
        Ok(())
    }

    /// Wait until the app has taken all queued input of `viewport_id`.
    async fn wait_for_input_drain(
        &self,
        viewport_id: egui::ViewportId,
        timeout_ms: u64,
        poll_interval_ms: u64,
    ) -> ToolResult<()> {
        let (drained, _, elapsed_ms, observation) = wait_until_condition(
            &self.inner,
            timeout_ms,
            poll_interval_ms,
            Some(viewport_id),
            None,
            || async {
                Ok::<_, ToolError>((
                    !self.inner.actions.has_pending_actions(viewport_id),
                    None::<()>,
                ))
            },
        )
        .await?;
        if drained {
            return Ok(());
        }
        Err(ToolError::new(
            ErrorCode::Timeout,
            wait_timeout_message(
                format!("Timed out after {timeout_ms}ms waiting for the app to take drag input"),
                &observation,
            ),
        )
        .with_details(wait_timeout_details(
            "drag_input",
            elapsed_ms,
            None,
            viewport_snapshot_for(&self.inner, viewport_id).as_ref(),
            None,
            None,
            &observation,
        ))
        .into())
    }
}

#[cfg(test)]
mod tests {
    use std::{future::ready, pin::pin};

    use super::*;
    use crate::{DevMcp, runtime::attach_for_tests};

    fn describe(action: &InputAction) -> String {
        match action {
            InputAction::PointerMove { pos } => format!("move {} {}", pos.x, pos.y),
            InputAction::PointerButton { pressed: true, .. } => "press".to_string(),
            InputAction::PointerButton { pressed: false, .. } => "release".to_string(),
            _ => "other".to_string(),
        }
    }

    /// Queue every phase of `path` at once and drain one frame at a time.
    fn drained_frames(path: &DragPath, frames: u64) -> Vec<Vec<String>> {
        let inner = Inner::new();
        let viewport_id = egui::ViewportId::ROOT;
        assert!(inner.actions.drain_actions(viewport_id, 0).is_empty());
        let actions = path.phases().into_iter().flatten().collect();
        queue_frames_apart(&inner, viewport_id, 0, actions);
        let drained = (1..=frames)
            .map(|frame| {
                inner
                    .actions
                    .drain_actions(viewport_id, frame)
                    .iter()
                    .map(describe)
                    .collect()
            })
            .collect();
        assert!(!inner.actions.has_pending_actions(viewport_id));
        drained
    }

    #[test]
    fn a_straight_drag_lands_the_pointer_a_frame_before_pressing() {
        let path = DragPath::straight(Pos2 { x: 10.0, y: 20.0 }, Pos2 { x: 40.0, y: 20.0 });
        // One stage drains per frame. The press must not share a frame with the
        // move that lands the pointer, or the whole jump from wherever the
        // pointer was reads as part of the drag.
        assert_eq!(
            drained_frames(&path, 4),
            [
                vec!["move 10 20"],
                vec!["press"],
                vec!["move 40 20"],
                vec!["release"],
            ]
        );
    }

    #[test]
    fn a_drag_passes_each_via_point_in_steps() {
        let shape = DragShape {
            via: vec![Vec2 { x: 10.0, y: 40.0 }],
            steps: Some(2),
            ..Default::default()
        };
        let path = shape
            .path(
                Pos2 { x: 10.0, y: 0.0 },
                Pos2 { x: 30.0, y: 40.0 },
                viewport_point,
            )
            .expect("path");
        assert_eq!(
            drained_frames(&path, 7),
            [
                vec!["move 10 0"],
                vec!["press"],
                vec!["move 10 20"],
                vec!["move 10 40"],
                vec!["move 20 40"],
                vec!["move 30 40"],
                vec!["release"],
            ]
        );
    }

    #[test]
    fn a_drag_rejects_a_shape_out_of_range() {
        let start = Pos2 { x: 0.0, y: 0.0 };
        let place = viewport_point;
        let point = Vec2 { x: 1.0, y: 1.0 };
        for shape in [
            DragShape {
                steps: Some(0),
                ..Default::default()
            },
            DragShape {
                steps: Some(MAX_DRAG_STEPS + 1),
                ..Default::default()
            },
            DragShape {
                via: vec![point; MAX_DRAG_VIA + 1],
                ..Default::default()
            },
            DragShape {
                via: vec![point; 4],
                steps: Some(60),
                ..Default::default()
            },
            DragShape {
                via: vec![Vec2 {
                    x: f32::NAN,
                    y: 0.0,
                }],
                ..Default::default()
            },
        ] {
            let error = shape.path(start, start, place).expect_err("invalid shape");
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{error:?}");
        }
    }

    #[tokio::test]
    async fn a_drag_that_ends_early_still_releases_its_button() {
        let devmcp = attach_for_tests(DevMcp::new().keep_alive(false));
        let inner = devmcp.inner_arc().expect("attached inner");
        let runtime = Runtime::for_devmcp(&devmcp).expect("attached runtime");
        let server = DevMcpServer::with_runtime(Arc::clone(&inner), runtime);
        let viewport_id = egui::ViewportId::ROOT;
        // No frame drains the press, so the wait before the hold times out.
        let shape = DragShape {
            hold_ms: Some(1),
            timeout_ms: Some(1),
            poll_interval_ms: Some(1),
            ..Default::default()
        };
        let path = shape
            .path(
                Pos2 { x: 0.0, y: 0.0 },
                Pos2 { x: 5.0, y: 0.0 },
                viewport_point,
            )
            .expect("path");

        let error = server
            .run_drag(viewport_id, path, "drag".to_string())
            .await
            .expect_err("the app takes no input");
        assert_eq!(error.code, ErrorCode::Timeout.as_str());
        // The release follows the press in the next frame that drains input.
        let drained = (1..=3)
            .map(|frame| {
                inner
                    .actions
                    .drain_actions(viewport_id, frame)
                    .iter()
                    .map(describe)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(drained, [vec!["move 0 0"], vec!["press"], vec!["release"]]);
        assert!(!inner.actions.has_pending_actions(viewport_id));
    }

    #[tokio::test]
    async fn a_hold_waits_for_the_press_before_it_queues_the_moves() {
        let devmcp = attach_for_tests(DevMcp::new().keep_alive(false));
        let inner = devmcp.inner_arc().expect("attached inner");
        let runtime = Runtime::for_devmcp(&devmcp).expect("attached runtime");
        let server = DevMcpServer::with_runtime(Arc::clone(&inner), runtime);
        let viewport_id = egui::ViewportId::ROOT;
        let shape = DragShape {
            hold_ms: Some(1),
            timeout_ms: Some(1_000),
            poll_interval_ms: Some(1),
            ..Default::default()
        };
        let path = shape
            .path(
                Pos2 { x: 0.0, y: 0.0 },
                Pos2 { x: 5.0, y: 0.0 },
                viewport_point,
            )
            .expect("path");
        let drain = |frame| {
            inner
                .actions
                .drain_actions(viewport_id, frame)
                .iter()
                .map(describe)
                .collect::<Vec<_>>()
        };

        let mut drag = pin!(server.run_drag(viewport_id, path, "drag".to_string()));
        // The drag queues the press phase and waits for the app to take it.
        tokio::select! {
            biased;
            _ = drag.as_mut() => panic!("the drag ended before the app took its press"),
            () = ready(()) => {}
        }
        assert_eq!(drain(1), ["move 0 0"]);
        assert_eq!(drain(2), ["press"]);
        assert!(
            !inner.actions.has_pending_actions(viewport_id),
            "the moves wait for the hold"
        );
        drag.await.expect("drag");
        // The moves start a frame after the first drain that sees them.
        assert_eq!(
            [drain(3), drain(4), drain(5)],
            [vec![], vec!["move 5 0"], vec!["release"]]
        );
    }
}
