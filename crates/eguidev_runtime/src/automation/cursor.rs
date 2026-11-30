//! The cursor of pointer actions: the name of each action at the cursor and,
//! with pacing on, a glide to its target before its input.

use super::*;

impl DevMcpServer {
    /// Show `label` at the cursor of `viewport_id` and, while pacing is on,
    /// glide the cursor to `pos` before the action queues its input. Does
    /// nothing while the cursor is off.
    pub(super) async fn present_pointer(
        &self,
        viewport_id: egui::ViewportId,
        pos: Pos2,
        label: impl FnOnce() -> String,
    ) -> Result<(), ToolError> {
        let options = self.inner.automation_options();
        if !options.cursor {
            return Ok(());
        }
        self.inner.cursor.set_label(viewport_id, label());
        self.inner.request_repaint_of(viewport_id);
        if options.pace_ms == 0 {
            return Ok(());
        }
        let glide = self.inner.cursor.glide_to(
            viewport_id,
            self.inner.actions.pointer_pos(viewport_id),
            pos,
            Duration::from_millis(options.pace_ms),
        );
        // The glide advances with the frames of its viewport, so its wait has
        // the time of the glide plus the usual wait for frames.
        let timeout_ms = options.pace_ms.saturating_add(DEFAULT_WAIT_TIMEOUT_MS);
        let (done, _, elapsed_ms, observation) = wait_until_condition(
            &self.inner,
            timeout_ms,
            DEFAULT_POLL_INTERVAL_MS,
            Some(viewport_id),
            None,
            || async { Ok::<_, ToolError>((glide.is_done(), None::<()>)) },
        )
        .await?;
        if done {
            return Ok(());
        }
        Err(ToolError::new(
            ErrorCode::Timeout,
            wait_timeout_message(
                format!(
                    "Timed out after {timeout_ms}ms waiting for the cursor to glide to the target \
                     of an action"
                ),
                &observation,
            ),
        )
        .with_details(wait_timeout_details(
            "cursor_glide",
            elapsed_ms,
            None,
            viewport_snapshot_for(&self.inner, viewport_id).as_ref(),
            None,
            None,
            &observation,
        )))
    }
}

/// A hold on the cursor of one viewport that keeps it out of the frames. The
/// drop releases the hold, also when the script deadline drops the capture.
struct HiddenCursor<'a> {
    inner: &'a Inner,
    viewport_id: egui::ViewportId,
}

impl Drop for HiddenCursor<'_> {
    fn drop(&mut self) {
        self.inner.cursor.show(self.viewport_id);
    }
}

impl DevMcpServer {
    /// Run `capture` while the window of `viewport_id` shows no cursor. A
    /// native capture reads the frame that the window server shows, so this
    /// waits for two fresh frames after it hides the cursor: one that paints
    /// without it, and one by which that frame is on screen. A native capture
    /// also serves a viewport that renders no frames, so a short wait that
    /// sees no frame does not stop the capture.
    pub(super) async fn without_cursor<T>(
        &self,
        viewport_id: egui::ViewportId,
        capture: impl FnOnce() -> ToolResult<T>,
    ) -> ToolResult<T> {
        if !self.inner.automation_options().cursor {
            return capture();
        }
        self.inner.cursor.hide(viewport_id);
        let _hidden = HiddenCursor {
            inner: &self.inner,
            viewport_id,
        };
        let frame_wait_ms = FRAME_WAIT_TIMEOUT.as_millis() as u64;
        for _ in 0..2 {
            let fresh = self
                .wait_for_fresh_capture(
                    Some(viewport_id_to_string(viewport_id)),
                    Some(frame_wait_ms),
                    None,
                )
                .await;
            if fresh.is_err() {
                break;
            }
        }
        capture()
    }
}
