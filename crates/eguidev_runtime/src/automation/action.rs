//! Typed action request validation and translation.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use super::*;

pub(super) fn raw_input_action(event: RawInputEvent) -> Result<InputAction, ToolError> {
    Ok(match event {
        RawInputEvent::PointerMove { position } => {
            ensure_finite_coordinates(position.x, position.y, "Pointer position")?;
            InputAction::PointerMove { pos: position }
        }
        RawInputEvent::PointerButton {
            position,
            button,
            action,
            modifiers,
        } => {
            ensure_finite_coordinates(position.x, position.y, "Pointer position")?;
            InputAction::PointerButton {
                pos: position,
                button: egui_pointer_button(button),
                pressed: action == RawInputAction::Press,
                modifiers: modifiers.unwrap_or_default(),
            }
        }
        RawInputEvent::Key {
            key,
            action,
            modifiers,
        } => InputAction::Key {
            key: resolve_key_name(&key).ok_or_else(|| {
                ToolError::new(ErrorCode::InvalidArgument, format!("Unknown key: {key}"))
            })?,
            pressed: action == RawInputAction::Press,
            modifiers: modifiers.unwrap_or_default(),
        },
        RawInputEvent::Text { text } => InputAction::Text { text },
        RawInputEvent::Scroll { delta, modifiers } => {
            ensure_finite_coordinates(delta.x, delta.y, "Scroll delta")?;
            InputAction::Scroll {
                delta,
                modifiers: modifiers.unwrap_or_default(),
            }
        }
    })
}

/// Reject nonfinite coordinates before admitting a raw event to the queue.
fn ensure_finite_coordinates(x: f32, y: f32, field: &str) -> Result<(), ToolError> {
    if !x.is_finite() || !y.is_finite() {
        return Err(ToolError::new(
            ErrorCode::InvalidArgument,
            format!("{field} must be finite"),
        ));
    }
    Ok(())
}

pub(super) fn resize_commands(
    options: ResizeOptions,
) -> Result<Vec<egui::ViewportCommand>, ToolError> {
    for (field, size) in [
        ("inner_size", options.inner_size),
        ("min_size", options.min_size),
        ("max_size", options.max_size),
        ("increments", options.increments),
    ] {
        if let Some(size) = size {
            ensure_positive_vec2(size, field)?;
        }
    }
    let mut commands = Vec::new();
    if let Some(size) = options.inner_size {
        commands.push(egui::ViewportCommand::InnerSize(size.into()));
    }
    if let Some(size) = options.min_size {
        commands.push(egui::ViewportCommand::MinInnerSize(size.into()));
    }
    if let Some(size) = options.max_size {
        commands.push(egui::ViewportCommand::MaxInnerSize(size.into()));
    }
    if let Some(size) = options.increments {
        commands.push(egui::ViewportCommand::ResizeIncrements(Some(size.into())));
    }
    if let Some(resizable) = options.resizable {
        commands.push(egui::ViewportCommand::Resizable(resizable));
    }
    Ok(commands)
}

/// Return the start of a drag: the normalized `from` position within the
/// source widget, or its center.
fn drag_start(widget: &WidgetRegistryEntry, from: Option<Vec2>) -> Result<Pos2, ToolError> {
    resolve_relative_pos(
        widget.interact_rect,
        from.unwrap_or(Vec2 { x: 0.5, y: 0.5 }),
    )
}

impl DevMcpServer {
    pub(super) fn resolve_widget_for_pointer(
        &self,
        viewport_id: Option<&str>,
        target: &WidgetRef,
    ) -> ToolResult<(WidgetRegistryEntry, egui::ViewportId)> {
        let (widget, viewport_id) = resolve_widget_and_viewport(&self.inner, viewport_id, target)?;
        if pointer_ready(&widget) {
            return Ok((widget, viewport_id));
        }
        if let Some(error) = invisible_interaction_error(&self.inner, &widget, viewport_id) {
            return Err(error.into());
        }
        if let Some(error) = covered_interaction_error(&self.inner, &widget, viewport_id) {
            return Err(error.into());
        }
        Ok((widget, viewport_id))
    }

    pub(super) async fn input(
        &self,
        viewport_id: Option<String>,
        event: RawInputEvent,
    ) -> ToolResult<()> {
        let viewport_id = resolve_viewport_id(&self.inner, viewport_id)?;
        let action = raw_input_action(event)?;
        self.inner.queue_action(viewport_id, action);
        Ok(())
    }

    /// Press and release a key (optionally repeating), with modifiers.
    ///
    /// `key_name` is the original user-provided key name string, used to derive
    /// the text event (preserving case for single characters like `"a"` vs
    /// `"A"`).
    pub(super) async fn action_key(
        &self,
        viewport_id: Option<String>,
        key: egui::Key,
        modifiers: Modifiers,
        key_name: &str,
        repeat: Option<u32>,
    ) -> ToolResult<()> {
        let viewport_id = resolve_viewport_id(&self.inner, viewport_id)?;
        let repeat = repeat.unwrap_or(1);
        if repeat == 0 {
            return Err(
                ToolError::new(ErrorCode::InvalidArgument, "Repeat must be at least 1").into(),
            );
        }
        if repeat > MAX_KEY_REPEAT {
            return Err(ToolError::new(
                ErrorCode::InvalidArgument,
                format!("repeat_count must be at most {MAX_KEY_REPEAT}"),
            )
            .into());
        }
        let text = if modifiers.ctrl || modifiers.command || modifiers.alt {
            None
        } else {
            printable_key_text(key_name)
        };
        for _ in 0..repeat {
            self.inner.queue_action(
                viewport_id,
                InputAction::Key {
                    key,
                    pressed: true,
                    modifiers,
                },
            );
            if let Some(text) = text.as_deref() {
                self.inner.queue_action(
                    viewport_id,
                    InputAction::Text {
                        text: text.to_string(),
                    },
                );
            }
            self.inner.queue_action(
                viewport_id,
                InputAction::Key {
                    key,
                    pressed: false,
                    modifiers,
                },
            );
        }
        Ok(())
    }

    /// Click a widget that lacks the keyboard focus, and wait until it takes
    /// the focus.
    pub(super) async fn focus_widget_for_keyboard(
        &self,
        viewport_id: Option<String>,
        target: &WidgetRef,
        timeout_ms: u64,
        poll_interval_ms: Option<u64>,
    ) -> Result<(WidgetRegistryEntry, egui::ViewportId), ToolError> {
        let (widget, viewport_id) = self
            .resolve_widget_for_pointer(viewport_id.as_deref(), target)
            .map_err(|error| ToolError::new(ErrorCode::NotActionable, error.message))?;
        if !widget.enabled {
            return Err(ToolError::new(
                ErrorCode::NotActionable,
                "Target widget is not focusable",
            ));
        }
        if widget.focused {
            return Ok((widget, viewport_id));
        }
        let click_pos = widget.interact_rect.center();
        self.present_pointer(viewport_id, click_pos, || format!("focus {}", widget.id))
            .await?;
        queue_primary_click(&self.inner, viewport_id, click_pos);
        let viewport_id_str = viewport_id_to_string(viewport_id);
        self.wait_for_widget_state(
            Some(viewport_id_str.clone()),
            target.clone(),
            Some(timeout_ms),
            poll_interval_ms,
            "to take keyboard focus",
            |widget| widget.is_some_and(|widget| widget.focused),
        )
        .await
        .map_err(|error| {
            let details = error
                .structured
                .as_ref()
                .and_then(|structured| structured.get("error"))
                .and_then(|error| error.get("details"))
                .cloned();
            let focus_error = ToolError::new(ErrorCode::NotActionable, error.message);
            match details {
                Some(details) => focus_error.with_details(details),
                None => focus_error,
            }
        })?;
        match resolve_widget(&self.inner, Some(viewport_id_str.as_str()), target) {
            Ok(focused_widget) if focused_widget.focused => Ok((focused_widget, viewport_id)),
            Ok(_) => Err(ToolError::new(
                ErrorCode::NotActionable,
                "Widget did not retain focus",
            )),
            Err(error) if error.code() == ErrorCode::NotFound => Err(ToolError::new(
                ErrorCode::NotActionable,
                "Target widget detached while focusing",
            )),
            Err(error) => Err(error),
        }
    }

    /// Paste text into the focused widget.
    pub(super) async fn action_paste(
        &self,
        viewport_id: Option<String>,
        text: String,
    ) -> ToolResult<()> {
        let viewport_id = resolve_viewport_id(&self.inner, viewport_id)?;
        self.inner
            .queue_action(viewport_id, InputAction::Paste { text });
        Ok(())
    }

    /// Request OS-level focus for a viewport.
    ///
    /// Raises the window and steals keyboard focus from whatever the user is
    /// currently working in.
    ///
    /// **WARNING: Do not use this for general app interaction or automation.**
    /// Input injection, clicks, keyboard events, and all other automation
    /// actions work correctly without OS focus. This function exists solely
    /// for testing window focus events themselves (e.g. verifying that your
    /// app responds correctly when it gains or loses focus). Using it
    /// unnecessarily disrupts the user's workflow.
    pub(super) async fn focus_window(&self, viewport_id: String) -> ToolResult<()> {
        let viewport_id = self
            .inner
            .viewports
            .resolve_viewport_id(Some(viewport_id))
            .map_err(ToolError::from)?;
        self.inner
            .queue_command(viewport_id, egui::ViewportCommand::Focus);
        Ok(())
    }

    /// Dismiss transient egui UI state for a viewport.
    pub(super) async fn viewport_dismiss_popups(
        &self,
        viewport_id: Option<String>,
    ) -> ToolResult<()> {
        let viewport_id = resolve_viewport_id(&self.inner, viewport_id)?;
        self.inner.dismiss_transient_ui(Some(viewport_id));
        Ok(())
    }

    /// Validate and queue one atomic viewport resize request.
    pub(super) async fn viewport_resize(
        &self,
        viewport_id: Option<String>,
        options: ResizeOptions,
    ) -> ToolResult<()> {
        let viewport_id = resolve_viewport_id(&self.inner, viewport_id)?;
        for command in resize_commands(options)? {
            self.inner.queue_command(viewport_id, command);
        }
        Ok(())
    }

    pub(super) async fn widget_set_value(
        &self,
        viewport_id: Option<String>,
        target: WidgetRef,
        value: WidgetValue,
    ) -> ToolResult<()> {
        let widget = resolve_widget(&self.inner, viewport_id.as_deref(), &target)?;
        validate_widget_value(&widget, &value)?;
        let WidgetRegistryEntry {
            id: widget_id,
            viewport_id: widget_viewport_id,
            ..
        } = widget;
        let viewport_id = self
            .inner
            .viewports
            .resolve_viewport_id(Some(widget_viewport_id))
            .map_err(ToolError::from)?;
        self.inner
            .queue_widget_value_update(viewport_id, widget_id, value);
        Ok(())
    }

    /// Queue a click on a widget without verifying resulting UI state.
    ///
    /// A click at a normalized `position` replaces the coverage check of the
    /// center with a check of that point on the UI thread, so a script can
    /// click the visible part of a widget that another layer partly covers.
    pub(super) async fn action_click(
        &self,
        viewport_id: Option<String>,
        target: WidgetRef,
        button: Option<PointerButton>,
        modifiers: Option<Modifiers>,
        click_count: Option<u8>,
        position: Option<(Vec2, WaitBudget)>,
    ) -> ToolResult<()> {
        let modifiers = modifiers.unwrap_or_default();
        let button = button.unwrap_or(PointerButton::Primary);
        let click_count = click_count.unwrap_or(1);
        if !(1..=3).contains(&click_count) {
            return Err(ToolError::new(
                ErrorCode::InvalidArgument,
                "click_count must be between 1 and 3",
            )
            .into());
        }
        let (widget, viewport_id, pos) = match position {
            None => {
                let (widget, viewport_id) =
                    self.resolve_widget_for_pointer(viewport_id.as_deref(), &target)?;
                let pos = widget.interact_rect.center();
                (widget, viewport_id, pos)
            }
            Some((position, wait)) => {
                self.resolve_click_point(viewport_id.as_deref(), &target, position, wait)
                    .await?
            }
        };
        self.present_pointer(viewport_id, pos, || format!("click {}", widget.id))
            .await?;
        log_pointer_cover(&self.inner, viewport_id, pos, &widget.id);
        queue_click(
            &self.inner,
            viewport_id,
            pos,
            egui_pointer_button(button),
            modifiers,
            click_count,
        );
        Ok(())
    }

    /// Resolve the point of a click at a normalized `position` within the
    /// target, and check on the next frame of its viewport that no other egui
    /// layer claims that point.
    async fn resolve_click_point(
        &self,
        viewport_name: Option<&str>,
        target: &WidgetRef,
        position: Vec2,
        wait: WaitBudget,
    ) -> ToolResult<(WidgetRegistryEntry, egui::ViewportId, Pos2)> {
        let (widget, viewport_id) =
            resolve_widget_and_viewport(&self.inner, viewport_name, target)?;
        if let Some(error) = invisible_interaction_error(&self.inner, &widget, viewport_id) {
            return Err(error.into());
        }
        let pos = resolve_relative_pos(widget.interact_rect, position)?;
        let refuse = |reason, cause, hint| {
            refused_interaction_error(&self.inner, &widget, viewport_id, reason, cause, hint)
        };
        if widget
            .layout
            .as_ref()
            .is_some_and(|layout| !point_in_rect(pos, layout.clip_rect))
        {
            return Err(refuse(
                "invisible_interaction",
                "the click position is clipped",
                INTERACTION_READY_HINT,
            )
            .into());
        }
        let probe = self.inner.probe_layer_at(viewport_id, pos);
        let (timeout_ms, poll_interval_ms) =
            super::wait::parameters(wait.timeout_ms, wait.poll_interval_ms);
        // The probe needs one frame. A click whose readiness wait used most of
        // the action timeout still gets the wait of one frame for it.
        let timeout_ms = timeout_ms.max(FRAME_WAIT_TIMEOUT.as_millis() as u64);
        let (answered, layer, elapsed_ms, observation) = wait_until_condition(
            &self.inner,
            timeout_ms,
            poll_interval_ms,
            Some(viewport_id),
            None,
            || async {
                let answer = probe.answer();
                Ok::<_, ToolError>((answer.is_some(), answer.flatten()))
            },
        )
        .await?;
        if !answered {
            return Err(ToolError::new(
                ErrorCode::Timeout,
                wait_timeout_message(
                    format!(
                        "Timed out after {timeout_ms}ms waiting for a frame to check the click \
                         position of {:?}",
                        widget.id
                    ),
                    &observation,
                ),
            )
            .with_details(wait_timeout_details(
                "click_position",
                elapsed_ms,
                Some(&widget),
                viewport_snapshot_for(&self.inner, viewport_id).as_ref(),
                None,
                None,
                &observation,
            ))
            .into());
        }
        if layer.is_some_and(|layer| layer != widget.layer_id) {
            return Err(refuse(
                "covered",
                "another layer covers the click position",
                COVERED_HINT,
            )
            .into());
        }
        Ok((widget, viewport_id, pos))
    }

    /// Hover over a widget without clicking.
    ///
    /// The pointer move is queued. With `confirm`, the move is then polled
    /// until the app reports the pointer inside the target and no other
    /// widget covers that point. One missed move is re-issued from the fresh
    /// rect. A hover that never arrives fails with the covering widget named,
    /// instead of leaving a later cursor assertion to spin until the script
    /// deadline. A script that disables settle skips the confirmation.
    pub(super) async fn action_hover(
        &self,
        viewport_id: Option<String>,
        target: WidgetRef,
        position: Option<Vec2>,
        duration_ms: Option<u64>,
        confirm: Option<WaitBudget>,
    ) -> ToolResult<()> {
        let viewport_name = viewport_id;
        let (widget, viewport_id) =
            self.resolve_widget_for_pointer(viewport_name.as_deref(), &target)?;
        let pos = hover_position(&widget, position)?;
        self.present_pointer(viewport_id, pos, || format!("hover {}", widget.id))
            .await?;
        self.inner
            .queue_action(viewport_id, InputAction::PointerMove { pos });
        if let Some(confirm) = confirm {
            self.confirm_hover(
                viewport_name.as_deref(),
                viewport_id,
                &target,
                &widget,
                position,
                confirm,
            )
            .await?;
        }
        let duration_ms = duration_ms.unwrap_or(0);
        if duration_ms > 0 {
            sleep(Duration::from_millis(duration_ms)).await;
        }
        Ok(())
    }

    /// Poll until the queued hover reaches its target. The move is issued
    /// again once, and again each time the target rect moves, so a widget
    /// that settles after the first move still receives the pointer.
    async fn confirm_hover(
        &self,
        viewport_name: Option<&str>,
        viewport_id: egui::ViewportId,
        target: &WidgetRef,
        widget: &WidgetRegistryEntry,
        position: Option<Vec2>,
        confirm: WaitBudget,
    ) -> ToolResult<()> {
        let (timeout_ms, poll_interval_ms) =
            super::wait::parameters(confirm.timeout_ms, confirm.poll_interval_ms);
        let target_id = widget.id.clone();
        let reissued = AtomicBool::new(false);
        let last_pos = Mutex::new(hover_position(widget, position)?);
        let issued_pos = Mutex::new(hover_position(widget, position)?);
        let (arrived, coverer, _, _) = wait_until_condition(
            &self.inner,
            timeout_ms,
            poll_interval_ms,
            Some(viewport_id),
            None,
            || async {
                self.inner.request_repaint_all();
                let fresh = resolve_widget(&self.inner, viewport_name, target)?;
                let pos = hover_position(&fresh, position)?;
                *lock(&last_pos, "hover position lock") = pos;
                let coverer =
                    super::query::covering_widget_id(&self.inner, viewport_id, pos, &target_id);
                let pointer_inside = self
                    .inner
                    .viewports
                    .input_snapshot(viewport_id)
                    .and_then(|snapshot| snapshot.pointer_pos)
                    .is_some_and(|pointer| point_in_rect(pointer, fresh.interact_rect));
                let arrived = coverer.is_none() && pointer_inside;
                if !arrived {
                    let mut issued = lock(&issued_pos, "hover issued position lock");
                    let moved = (issued.x - pos.x).abs() > f32::EPSILON
                        || (issued.y - pos.y).abs() > f32::EPSILON;
                    if moved || !reissued.swap(true, Ordering::Relaxed) {
                        *issued = pos;
                        self.inner
                            .queue_action(viewport_id, InputAction::PointerMove { pos });
                    }
                }
                Ok::<_, ToolError>((arrived, coverer))
            },
        )
        .await?;
        if !arrived {
            let pos = *lock(&last_pos, "hover position lock");
            log_pointer_cover(&self.inner, viewport_id, pos, &target_id);
            let detail =
                coverer.map_or_else(String::new, |coverer| format!(" and {coverer:?} covers it"));
            return Err(ToolError::new(
                ErrorCode::NotActionable,
                format!("pointer did not reach {target_id:?} within {timeout_ms} ms{detail}"),
            )
            .into());
        }
        Ok(())
    }

    /// Type into a widget (optionally clearing first).
    pub(super) async fn action_type(
        &self,
        viewport_id: Option<String>,
        target: WidgetRef,
        text: String,
        enter: Option<bool>,
        clear: Option<bool>,
    ) -> ToolResult<()> {
        let (widget, viewport_id) =
            self.resolve_widget_for_pointer(viewport_id.as_deref(), &target)?;
        let pos = widget.interact_rect.center();
        let queue_for_next_frame = !widget.focused;
        if queue_for_next_frame {
            queue_primary_click(&self.inner, viewport_id, pos);
        }
        let queue_action = |action| {
            if queue_for_next_frame {
                self.inner.queue_action_with_timing(
                    viewport_id,
                    ActionTiming::after_frames(1),
                    action,
                );
            } else {
                self.inner.queue_action(viewport_id, action);
            }
        };
        let queue_key_press = |key, modifiers| {
            queue_action(InputAction::Key {
                key,
                pressed: true,
                modifiers,
            });
            queue_action(InputAction::Key {
                key,
                pressed: false,
                modifiers,
            });
        };
        let clear = clear.unwrap_or(false);
        if clear {
            let modifiers = Modifiers {
                ctrl: true,
                command: true,
                ..Default::default()
            };
            queue_key_press(egui::Key::A, modifiers);
            queue_key_press(egui::Key::Backspace, Modifiers::default());
        }
        queue_action(InputAction::Text { text });
        let enter = enter.unwrap_or(false);
        if enter {
            queue_key_press(egui::Key::Enter, Modifiers::default());
        }
        Ok(())
    }

    /// Focus a widget by clicking on it.
    pub(super) async fn action_focus(
        &self,
        viewport_id: Option<String>,
        target: WidgetRef,
    ) -> ToolResult<()> {
        let (widget, viewport_id) =
            self.resolve_widget_for_pointer(viewport_id.as_deref(), &target)?;
        let pos = widget.interact_rect.center();
        self.present_pointer(viewport_id, pos, || format!("focus {}", widget.id))
            .await?;
        queue_primary_click(&self.inner, viewport_id, pos);
        Ok(())
    }

    /// Drag from a widget to an absolute position (points).
    pub(super) async fn action_drag(
        &self,
        viewport_id: Option<String>,
        target: WidgetRef,
        from: Option<Vec2>,
        to: Pos2,
        shape: DragShape,
    ) -> ToolResult<()> {
        let (widget, viewport_id) =
            self.resolve_widget_for_pointer(viewport_id.as_deref(), &target)?;
        let start = drag_start(&widget, from)?;
        let path = shape.path(start, to, viewport_point)?;
        self.run_drag(viewport_id, path, format!("drag {}", widget.id))
            .await
    }

    /// Drag within a widget using relative coordinates (0..1). The `via`
    /// points of the shape are relative too.
    pub(super) async fn action_drag_relative(
        &self,
        viewport_id: Option<String>,
        target: WidgetRef,
        from: Option<Vec2>,
        to: Vec2,
        shape: DragShape,
    ) -> ToolResult<()> {
        let (widget, viewport_id) =
            self.resolve_widget_for_pointer(viewport_id.as_deref(), &target)?;
        let start = drag_start(&widget, from)?;
        let end = resolve_relative_pos(widget.interact_rect, to)?;
        let path = shape.path(start, end, |point| {
            resolve_relative_pos(widget.interact_rect, point)
        })?;
        self.run_drag(viewport_id, path, format!("drag {}", widget.id))
            .await
    }

    /// Drag from one widget to another's center.
    pub(super) async fn action_drag_to_widget(
        &self,
        viewport_id: Option<String>,
        from: WidgetRef,
        start: Option<Vec2>,
        to: WidgetRef,
        shape: DragShape,
    ) -> ToolResult<()> {
        let viewport_id = viewport_id.as_deref();
        let (from_widget, from_viewport) = self.resolve_widget_for_pointer(viewport_id, &from)?;
        let (to_widget, to_viewport) = self.resolve_widget_for_pointer(viewport_id, &to)?;
        if from_viewport != to_viewport {
            return Err(ToolError::new(
                ErrorCode::InvalidArgument,
                "Drag endpoints must be in the same viewport",
            )
            .into());
        }
        let start = drag_start(&from_widget, start)?;
        let end = to_widget.interact_rect.center();
        let path = shape.path(start, end, viewport_point)?;
        let label = format!("drag {} to {}", from_widget.id, to_widget.id);
        self.run_drag(from_viewport, path, label).await
    }

    /// Scroll a scroll area.
    pub(super) async fn action_scroll(
        &self,
        viewport_id: Option<String>,
        target: WidgetRef,
        delta: Vec2,
        modifiers: Option<Modifiers>,
    ) -> ToolResult<()> {
        let (widget, viewport_id) =
            self.resolve_widget_for_pointer(viewport_id.as_deref(), &target)?;
        if widget.role == WidgetRole::ScrollArea && modifiers.is_some() {
            return Err(ToolError::new(
                ErrorCode::InvalidArgument,
                "modifiers are not applied when scrolling a scroll area",
            )
            .into());
        }
        let pos = widget.interact_rect.center();
        self.present_pointer(viewport_id, pos, || format!("scroll {}", widget.id))
            .await?;
        log_pointer_cover(&self.inner, viewport_id, pos, &widget.id);
        self.inner
            .queue_action(viewport_id, InputAction::PointerMove { pos });
        if widget.role == WidgetRole::ScrollArea {
            let scroll = widget.role_state.as_ref().and_then(RoleState::scroll_state);
            let current = scroll
                .map(|scroll| scroll.offset.into())
                .unwrap_or(egui::Vec2::ZERO);
            let max_offset = scroll
                .map(|scroll| scroll.max_offset.into())
                .unwrap_or(egui::Vec2::ZERO);
            let delta_vec: egui::Vec2 = delta.into();
            let mut target = current - delta_vec;
            target.x = target.x.clamp(0.0, max_offset.x);
            target.y = target.y.clamp(0.0, max_offset.y);
            self.inner
                .set_scroll_override(viewport_id, widget.native_id, target);
        } else {
            self.inner.queue_action(
                viewport_id,
                InputAction::Scroll {
                    delta,
                    modifiers: modifiers.unwrap_or_default(),
                },
            );
        }
        Ok(())
    }

    /// Scroll a scroll area to an absolute offset or alignment.
    pub(super) async fn action_scroll_to(
        &self,
        viewport_id: Option<String>,
        target: WidgetRef,
        offset: Option<Vec2>,
        align: Option<ScrollAlign>,
    ) -> ToolResult<Vec2> {
        let (widget, viewport_id) =
            resolve_widget_and_viewport(&self.inner, viewport_id.as_deref(), &target)?;
        if widget.role != WidgetRole::ScrollArea {
            return Err(ToolError::new(
                ErrorCode::InvalidArgument,
                "Target widget is not a scroll area",
            )
            .into());
        }
        let scroll = widget
            .role_state
            .as_ref()
            .and_then(RoleState::scroll_state)
            .ok_or_else(|| {
                ToolError::new(
                    ErrorCode::InvalidArgument,
                    "Scroll metadata unavailable; render the scroll area before scrolling",
                )
            })?;
        if offset.is_some() && align.is_some() {
            return Err(ToolError::new(
                ErrorCode::InvalidArgument,
                "Provide either offset or align, not both",
            )
            .into());
        }
        let mut target_offset = if let Some(offset) = offset {
            offset
        } else if let Some(align) = align {
            let y = match align {
                ScrollAlign::Top => 0.0,
                ScrollAlign::Center => scroll.max_offset.y * 0.5,
                ScrollAlign::Bottom => scroll.max_offset.y,
            };
            Vec2 {
                x: scroll.offset.x,
                y,
            }
        } else {
            return Err(ToolError::new(
                ErrorCode::InvalidArgument,
                "Provide either offset or align",
            )
            .into());
        };
        target_offset.x = target_offset.x.clamp(0.0, scroll.max_offset.x);
        target_offset.y = target_offset.y.clamp(0.0, scroll.max_offset.y);
        let pos = widget.interact_rect.center();
        self.inner
            .queue_action(viewport_id, InputAction::PointerMove { pos });
        self.inner
            .set_scroll_override(viewport_id, widget.native_id, target_offset.into());
        Ok(target_offset)
    }

    /// Scroll every enclosing scroll area so that the target is revealed.
    ///
    /// Returns each scroll area that received an override with the offset it
    /// was asked to reach, so the caller can wait for exactly those areas to
    /// settle and leave a target with no scroll ancestor untouched.
    pub(super) async fn action_scroll_into_view(
        &self,
        viewport_id: Option<String>,
        target: WidgetRef,
    ) -> ToolResult<Vec<AppliedScroll>> {
        let (widget, viewport_id) =
            resolve_widget_and_viewport(&self.inner, viewport_id.as_deref(), &target)?;
        let widgets = self.inner.widgets.widget_list(viewport_id);
        let by_id: HashMap<&str, &WidgetRegistryEntry> = widgets
            .iter()
            .map(|entry| (entry.id.as_str(), entry))
            .collect();
        let mut target_widget = widget;
        let mut parent_id = target_widget.parent_id.clone();
        let mut applied = Vec::new();

        while let Some(parent_key) = parent_id {
            let Some(parent) = by_id.get(parent_key.as_str()) else {
                break;
            };
            if parent.role == WidgetRole::ScrollArea
                && let Some(offset) = scroll_area_target_offset(parent, &target_widget)
            {
                self.inner
                    .set_scroll_override(viewport_id, parent.native_id, offset.into());
                applied.push(AppliedScroll {
                    widget_id: parent.id.clone(),
                    offset,
                });
            }
            target_widget = (*parent).clone();
            parent_id = parent.parent_id.clone();
        }

        Ok(applied)
    }
}

/// One scroll area that `scroll_into_view` moved, with the requested offset.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct AppliedScroll {
    /// Canonical id of the scroll area.
    pub(super) widget_id: String,
    /// Offset the override asked the area to reach.
    pub(super) offset: Vec2,
}

/// The wait of a pointer action: the confirmation that a hover reached its
/// target, or the check of the point of a click.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct WaitBudget {
    /// Wait budget, or the default wait timeout.
    pub(super) timeout_ms: Option<u64>,
    /// Poll interval, or the default poll interval.
    pub(super) poll_interval_ms: Option<u64>,
}

/// Resolve the pointer position for a hover: a normalized offset when given,
/// else the center of the interaction rect.
fn hover_position(widget: &WidgetRegistryEntry, position: Option<Vec2>) -> Result<Pos2, ToolError> {
    match position {
        Some(position) => resolve_relative_pos(widget.interact_rect, position),
        None => Ok(widget.interact_rect.center()),
    }
}

fn log_pointer_cover(inner: &Inner, viewport_id: egui::ViewportId, pos: Pos2, target_id: &str) {
    if let Some(coverer) = super::query::covering_widget_id(inner, viewport_id, pos, target_id) {
        eprintln!(
            "eguidev: pointer target {target_id:?} is covered by {coverer:?}; clicks use coordinates (probe with Viewport:widgets_at)"
        );
    }
}

pub(super) fn reveal_axis(
    current: f32,
    viewport_min: f32,
    viewport_size: f32,
    item_min: f32,
    item_max: f32,
    max_offset: f32,
) -> f32 {
    let content_min = current + (item_min - viewport_min);
    let content_max = current + (item_max - viewport_min);
    let mut target = current;
    if content_min < current {
        target = content_min;
    } else if content_max > current + viewport_size {
        target = content_max - viewport_size;
    }
    target.clamp(0.0, max_offset.max(0.0))
}

pub(super) fn scroll_area_target_offset(
    scroll_area: &WidgetRegistryEntry,
    target: &WidgetRegistryEntry,
) -> Option<Vec2> {
    let scroll = scroll_state(scroll_area)?;
    let current: egui::Vec2 = scroll.offset.into();
    Some(Vec2 {
        x: reveal_axis(
            current.x,
            scroll_area.rect.min.x,
            scroll.viewport_size.x,
            target.rect.min.x,
            target.rect.max.x,
            scroll.max_offset.x,
        ),
        y: reveal_axis(
            current.y,
            scroll_area.rect.min.y,
            scroll.viewport_size.y,
            target.rect.min.y,
            target.rect.max.y,
            scroll.max_offset.y,
        ),
    })
}

pub(super) fn egui_pointer_button(button: PointerButton) -> egui::PointerButton {
    match button {
        PointerButton::Primary => egui::PointerButton::Primary,
        PointerButton::Secondary => egui::PointerButton::Secondary,
        PointerButton::Middle => egui::PointerButton::Middle,
    }
}

/// Fraction of the widget that survives clipping, or 1.0 with no layout
/// metadata.
pub(super) fn widget_visible_fraction(widget: &WidgetRegistryEntry) -> f32 {
    widget
        .layout
        .as_ref()
        .map_or(1.0, |layout| layout.visible_fraction)
}

/// Whether a widget exists in a state that could accept an interaction, apart
/// from coverage by another layer.
///
/// This predicate alone governs the poll that `scroll_into_view` runs.
/// Scrolling cannot uncover a widget sitting under a fixed overlay, so a poll
/// that also required [`WidgetRegistryEntry::covered`] to be false would spin
/// until timeout for a script that scrolls such a widget into view only to
/// read it. Pointer admission and the Luau `actionable` condition require
/// [`pointer_ready`] instead, which adds the coverage check.
pub fn interaction_ready(widget: &WidgetRegistryEntry) -> bool {
    widget.visible && widget.enabled && widget_visible_fraction(widget) > 0.0
}

/// Whether a widget can accept a pointer action right now.
///
/// This adds the coverage check to [`interaction_ready`]: a widget under
/// another egui layer would route a pointer event to that layer instead, so
/// pointer admission and the Luau `actionable` condition both require this.
pub fn pointer_ready(widget: &WidgetRegistryEntry) -> bool {
    interaction_ready(widget) && !widget.covered
}

/// Remedy named by the invisible-interaction error and by its `hint` detail.
pub const INTERACTION_READY_HINT: &str =
    "call wait({ actionable = true }) after scroll_into_view(), or check clipping";

/// Remedy named by the covered-widget error and by its `hint` detail.
pub const COVERED_HINT: &str =
    "close or fold the overlay that covers this widget before interacting with it";

pub(super) fn invisible_interaction_error(
    inner: &Inner,
    widget: &WidgetRegistryEntry,
    viewport_id: egui::ViewportId,
) -> Option<ToolError> {
    if interaction_ready(widget) {
        return None;
    }
    let cause = if !widget.visible {
        "widget is not visible"
    } else if !widget.enabled {
        "widget is not enabled"
    } else {
        "widget visible_fraction is 0"
    };
    Some(refused_interaction_error(
        inner,
        widget,
        viewport_id,
        "invisible_interaction",
        cause,
        INTERACTION_READY_HINT,
    ))
}

/// Error returned when a pointer action targets a widget that
/// [`interaction_ready`] admits but another egui layer covers.
pub(super) fn covered_interaction_error(
    inner: &Inner,
    widget: &WidgetRegistryEntry,
    viewport_id: egui::ViewportId,
) -> Option<ToolError> {
    if !widget.covered {
        return None;
    }
    Some(refused_interaction_error(
        inner,
        widget,
        viewport_id,
        "covered",
        "another layer covers it",
        COVERED_HINT,
    ))
}

/// The error of an interaction that `widget` refuses for `cause`, with the
/// state of the widget and of its viewport.
fn refused_interaction_error(
    inner: &Inner,
    widget: &WidgetRegistryEntry,
    viewport_id: egui::ViewportId,
    reason: &str,
    cause: &str,
    hint: &str,
) -> ToolError {
    let viewport = viewport_snapshot_for(inner, viewport_id);
    ToolError::new(
        ErrorCode::NotActionable,
        format!(
            "Cannot interact with widget {:?}: {cause}; {hint}",
            widget.id
        ),
    )
    .with_details(json!({
        "reason": reason,
        "hint": hint,
        "widget": WidgetState::from(widget),
        "viewport": viewport.as_ref().map(viewport_snapshot_json).unwrap_or_else(|| {
            json!({
                "id": viewport_id_to_string(viewport_id),
            })
        }),
        "layout": widget.layout.clone(),
    }))
}
