//! DevMCP instrumentation helpers and public API.

use std::{
    any::Any,
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use egui::{Context, FullOutput};
use web_time::Instant;

use crate::{
    actions::InputAction,
    diagnostics::{DevMcpConfigError, DiagnosticRegistry, DiagnosticResult},
    fixtures::{FixtureHandler, RuntimeFixtureHandler, UiFixtureHandler},
    idle::IdleRegistry,
    instrument::{ACTIVE, container, swallow_panic},
    registry::{Inner, lock},
    types::{FixtureCall, FixtureResult, FixtureSpec, WidgetRegistryEntry},
};

const KEEP_ALIVE_INTERVAL: Duration = Duration::from_millis(250);

/// Nonblocking application shutdown request supplied by the embedding app.
pub type AppShutdownHandler = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug, Default)]
enum DevMcpState {
    #[default]
    Inactive,
    /// The app records its widgets for its own reads, through
    /// [`DevMcp::widgets`], and no runtime is attached.
    Registry(Arc<Inner>),
    Active(Arc<Inner>),
}

/// The callbacks through which an attached runtime observes each frame of the
/// app. The instrumentation calls them on the UI thread.
pub trait RuntimeHooks: Send + Sync {
    /// Return the runtime, so that its owner can downcast it.
    fn as_any(&self) -> &(dyn Any + Send + Sync);

    /// Observe the end of a frame of a viewport.
    fn on_frame_end(&self, _inner: &Inner, _ctx: &Context) {}

    /// Observe the egui output of a completed frame of a viewport.
    fn on_egui_output(&self, _inner: &Inner, _viewport_id: egui::ViewportId, _output: &FullOutput) {
    }
}

/// The options that apply while a runtime automates the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutomationOptions {
    /// Whether the runtime requests a repaint after each frame, so that waits
    /// see fresh frames. Defaults to true.
    pub keep_alive: bool,
    /// Whether egui animations run. Defaults to false, so that frames are
    /// deterministic.
    pub animations: bool,
    /// Whether an overlay shows the synthetic pointer, its presses, and the
    /// name of each action, for recordings. Defaults to false.
    pub cursor: bool,
    /// Milliseconds that the cursor glides to the target of each pointer
    /// action before the action, while `cursor` is on. Defaults to zero.
    pub pace_ms: u64,
}

impl Default for AutomationOptions {
    fn default() -> Self {
        Self {
            keep_alive: true,
            animations: false,
            cursor: false,
            pace_ms: 0,
        }
    }
}

/// Egui plugin that injects DevMCP-queued input into every pass of every
/// viewport.
///
/// Registered automatically on the first instrumented frame of each egui
/// `Context` (see [`DevMcp::begin_frame`]), so apps do not need to wire
/// anything up themselves. Because `egui::Plugin::input_hook` runs inside the
/// public `Context::begin_pass` for root, deferred, and immediate viewports
/// alike, this makes injected input reach immediate viewports, which the old
/// app-side `raw_input_hook` override could never do (by the time an immediate
/// viewport's render callback ran, `begin_pass` had already consumed that
/// pass's `RawInput`).
///
/// Holding a `DevMcp` here (which transitively remembers `Context`s through
/// `Inner::remember_context`) creates a reference cycle with the `Context`
/// that owns this plugin. `on_exit` breaks the cycle when the integration
/// shuts down, so the `Context` can drop.
struct AutomationPlugin {
    /// The DevMCP handle whose queued actions should be drained into raw
    /// input for every pass.
    devmcp: DevMcp,
    /// The frames whose last pass has not ended, innermost last. An immediate
    /// child viewport runs its frame inside a pass of its parent, so frames
    /// nest.
    frames: Vec<OpenFrame>,
}

/// A frame of one viewport whose last pass has not ended.
struct OpenFrame {
    viewport_id: egui::ViewportId,
    /// The start of the first pass. `None` for the frame that installed the
    /// plugin, which began before the plugin could time it.
    started: Option<Instant>,
    /// Whether a pass of the frame runs. False between the passes of a frame
    /// that requested a discard.
    in_pass: bool,
}

/// A frame whose last pass ended, with the start of its first pass.
struct EndedFrame {
    started: Instant,
    passes: usize,
}

impl AutomationPlugin {
    /// A plugin that a frame of `viewport_id` installs during one of its
    /// passes. The output of that pass still needs its viewport.
    fn installed_during(devmcp: DevMcp, viewport_id: egui::ViewportId) -> Self {
        Self {
            devmcp,
            frames: vec![OpenFrame {
                viewport_id,
                started: None,
                in_pass: true,
            }],
        }
    }

    /// Begin a pass of `viewport_id`: the next pass of the innermost frame
    /// when that frame waits for one, otherwise the first pass of a new frame.
    fn begin_pass(&mut self, viewport_id: egui::ViewportId) {
        // A frame between passes that another viewport interrupts never runs
        // its next pass: its app ignored the discard request.
        while self
            .frames
            .last()
            .is_some_and(|frame| !frame.in_pass && frame.viewport_id != viewport_id)
        {
            self.frames.pop();
        }
        match self.frames.last_mut() {
            Some(frame) if !frame.in_pass => frame.in_pass = true,
            _ => self.frames.push(OpenFrame {
                viewport_id,
                started: Some(Instant::now()),
                in_pass: true,
            }),
        }
    }

    /// End the innermost pass, and return its viewport and, after the last
    /// pass of a timed frame, the frame.
    fn end_pass(
        &mut self,
        ctx: &Context,
        output: &FullOutput,
    ) -> (egui::ViewportId, Option<EndedFrame>) {
        let Some(frame) = self.frames.last_mut() else {
            return (ctx.viewport_id(), None);
        };
        frame.in_pass = false;
        let viewport_id = frame.viewport_id;
        let passes = output.platform_output.num_completed_passes;
        let max_passes = ctx.options(|options| options.max_passes.get());
        if output.platform_output.requested_discard() && passes < max_passes {
            return (viewport_id, None);
        }
        let ended = self
            .frames
            .pop()
            .and_then(|frame| frame.started)
            .map(|started| EndedFrame { started, passes });
        (viewport_id, ended)
    }
}

impl egui::Plugin for AutomationPlugin {
    fn debug_name(&self) -> &'static str {
        "eguidev_automation"
    }

    fn input_hook(&mut self, ctx: &Context, raw_input: &mut egui::RawInput) {
        self.begin_pass(raw_input.viewport_id);
        let Some(inner) = self.devmcp.inner() else {
            return;
        };
        swallow_panic("input_injection_plugin", || {
            inner.remember_context(raw_input.viewport_id, ctx);
            let (base_modifiers, pointer_pos) = ctx.input_for(raw_input.viewport_id, |input| {
                (input.modifiers, input.pointer.latest_pos())
            });
            self.devmcp.drain_actions_into_raw_input(
                inner,
                raw_input.viewport_id,
                base_modifiers,
                pointer_pos,
                raw_input,
            );
        });
    }

    fn on_exit(&mut self, ctx: &Context) {
        let Some(inner) = self.devmcp.inner() else {
            return;
        };
        swallow_panic("automation_exit_plugin", || inner.release_context(ctx));
    }

    fn output_hook(&mut self, ctx: &Context, output: &mut FullOutput) {
        let ended_at = Instant::now();
        let (viewport_id, ended) = self.end_pass(ctx, output);
        let Some(inner) = self.devmcp.inner() else {
            return;
        };
        swallow_panic("automation_output_plugin", || {
            if let Some(ended) = ended {
                let frame = inner
                    .viewports
                    .capture_snapshot(viewport_id)
                    .map_or(0, |capture| capture.frame_count);
                inner.frame_timings.record(
                    viewport_id,
                    frame,
                    ended.started,
                    ended_at,
                    ended.passes,
                );
            }
            if let Some(hooks) = inner.runtime_hooks() {
                hooks.on_egui_output(inner, viewport_id, output);
            }
        });
    }
}

#[derive(Default)]
struct DevMcpShared {
    fixtures: Mutex<Vec<FixtureSpec>>,
    fixture_handler: Mutex<Option<FixtureHandler>>,
    shutdown_handler: Mutex<Option<AppShutdownHandler>>,
    verbose_logging: AtomicBool,
    automation_options: Mutex<AutomationOptions>,
}

/// DevMCP handle stored in app state.
///
/// `Clone` is a cheap shared handle: configuration, the shutdown handler,
/// fixtures, diagnostics, and idle providers are observed by every clone.
#[derive(Clone, Default)]
pub struct DevMcp {
    state: DevMcpState,
    shared: Arc<DevMcpShared>,
    diagnostics: DiagnosticRegistry,
    idle: IdleRegistry,
}

impl fmt::Debug for DevMcp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevMcp")
            .field("state", &self.state)
            .field(
                "fixtures",
                &lock(&self.shared.fixtures, "devmcp fixtures lock").len(),
            )
            .field(
                "shutdown_handler",
                &lock(
                    &self.shared.shutdown_handler,
                    "devmcp shutdown handler lock",
                )
                .is_some(),
            )
            .field("diagnostics", &self.diagnostics)
            .field("idle", &self.idle)
            .field(
                "verbose_logging",
                &self.shared.verbose_logging.load(Ordering::Relaxed),
            )
            .field(
                "automation_options",
                &*lock(
                    &self.shared.automation_options,
                    "devmcp automation options lock",
                ),
            )
            .finish()
    }
}

impl DevMcp {
    /// Create a new inert DevMCP handle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enable or disable verbose internal logging for DevMCP operations.
    #[must_use]
    pub fn verbose_logging(self, verbose_logging: bool) -> Self {
        self.shared
            .verbose_logging
            .store(verbose_logging, Ordering::Relaxed);
        if let Some(inner) = self.inner() {
            inner.set_verbose_logging(verbose_logging);
        }
        self
    }

    /// Configure runtime-owned automation behavior.
    #[must_use]
    pub fn automation_options(self, options: AutomationOptions) -> Self {
        self.update_automation_options(|current| *current = options)
    }

    /// Enable or disable runtime repaint keep-alive while automation is
    /// attached.
    #[must_use]
    pub fn keep_alive(self, keep_alive: bool) -> Self {
        self.update_automation_options(|options| options.keep_alive = keep_alive)
    }

    /// Enable or disable egui animations while automation is attached.
    #[must_use]
    pub fn animations(self, animations: bool) -> Self {
        self.update_automation_options(|options| options.animations = animations)
    }

    /// Change the automation options, and pass them to the attached runtime.
    fn update_automation_options(self, change: impl FnOnce(&mut AutomationOptions)) -> Self {
        let options = {
            let mut options = lock(
                &self.shared.automation_options,
                "devmcp automation options lock",
            );
            change(&mut options);
            *options
        };
        if let Some(inner) = self.inner() {
            inner.set_automation_options(options);
        }
        self
    }

    /// Register a nonblocking application shutdown request.
    ///
    /// Edev calls this handler on the app MCP runtime thread during managed
    /// shutdown. The handler must publish its request to the application's
    /// lifecycle owner and return immediately. If no handler is registered,
    /// Eguidev closes the root viewport.
    #[must_use]
    pub fn on_shutdown<F>(self, handler: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        let handler: AppShutdownHandler = Arc::new(handler);
        if let Some(inner) = self.inner() {
            inner.set_shutdown_handler(Some(Arc::clone(&handler)));
        }
        *lock(
            &self.shared.shutdown_handler,
            "devmcp shutdown handler lock",
        ) = Some(handler);
        self
    }

    /// Register fixture metadata for discovery and validation.
    ///
    /// Returns an `invalid_fixture` configuration error, and registers
    /// nothing, when a spec is not valid.
    pub fn fixtures(
        self,
        fixtures: impl IntoIterator<Item = FixtureSpec>,
    ) -> Result<Self, DevMcpConfigError> {
        let fixtures: Vec<_> = fixtures.into_iter().collect();
        for fixture in &fixtures {
            fixture.validate(true).map_err(|error| {
                DevMcpConfigError::new(
                    "invalid_fixture",
                    format!("invalid fixture {}: {error}", fixture.name),
                )
            })?;
        }
        *lock(&self.shared.fixtures, "devmcp fixtures lock") = fixtures.clone();
        if let Some(inner) = self.inner() {
            inner.fixtures.set_fixtures(fixtures);
        }
        Ok(self)
    }

    /// Register the fixture handler, to run on the automation thread.
    ///
    /// An app registers exactly one fixture handler. Calling this after either
    /// handler is already registered returns a `duplicate_fixture_handler`
    /// configuration error. The handler reaches app state by closing over it.
    pub fn on_fixture_runtime<F>(self, handler: F) -> Result<Self, DevMcpConfigError>
    where
        F: Fn(&FixtureCall) -> FixtureResult + Send + Sync + 'static,
    {
        let handler: RuntimeFixtureHandler = Arc::new(handler);
        self.set_fixture_handler(FixtureHandler::Runtime(handler))
    }

    /// Register the fixture handler, to run on the egui UI thread.
    ///
    /// Use this when setup must touch the `egui::Context`. An app registers
    /// exactly one fixture handler. Calling this after either handler is
    /// already registered returns a `duplicate_fixture_handler` configuration
    /// error. The handler reaches app state by closing over it.
    pub fn on_fixture_ui<F>(self, handler: F) -> Result<Self, DevMcpConfigError>
    where
        F: FnMut(&Context, &FixtureCall) -> FixtureResult + Send + 'static,
    {
        let handler: UiFixtureHandler = Arc::new(Mutex::new(Box::new(handler)));
        self.set_fixture_handler(FixtureHandler::Ui(handler))
    }

    /// Register a named diagnostic provider that runs on the automation runtime
    /// thread.
    pub fn diagnostic<F>(
        self,
        name: impl Into<String>,
        provider: F,
    ) -> Result<Self, DevMcpConfigError>
    where
        F: Fn() -> DiagnosticResult + Send + Sync + 'static,
    {
        self.diagnostics.insert_runtime(name.into(), provider)?;
        if let Some(inner) = self.inner() {
            inner.diagnostics.set_providers_from(&self.diagnostics);
        }
        Ok(self)
    }

    /// Register a named diagnostic provider that runs on the UI thread.
    pub fn diagnostic_ui<F>(
        self,
        name: impl Into<String>,
        provider: F,
    ) -> Result<Self, DevMcpConfigError>
    where
        F: FnMut(&Context) -> DiagnosticResult + Send + 'static,
    {
        self.diagnostics.insert_ui(name.into(), provider)?;
        if let Some(inner) = self.inner() {
            inner.diagnostics.set_providers_from(&self.diagnostics);
        }
        Ok(self)
    }

    /// Register an app-level idle check that runs on the automation runtime
    /// thread.
    pub fn on_idle<F>(self, is_idle: F) -> Result<Self, DevMcpConfigError>
    where
        F: Fn() -> bool + Send + Sync + 'static,
    {
        self.idle.insert_runtime(is_idle)?;
        if let Some(inner) = self.inner() {
            inner.idle.set_from(&self.idle);
        }
        Ok(self)
    }

    /// Register an app-level idle check that runs on the UI thread at root
    /// frame end.
    pub fn on_idle_ui<F>(self, is_idle: F) -> Result<Self, DevMcpConfigError>
    where
        F: FnMut(&Context) -> bool + Send + 'static,
    {
        self.idle.insert_ui(is_idle)?;
        if let Some(inner) = self.inner() {
            inner.idle.set_from(&self.idle);
        }
        Ok(self)
    }

    /// Returns true if DevMCP automation is attached.
    pub fn is_enabled(&self) -> bool {
        matches!(self.state, DevMcpState::Active(_))
    }

    /// Switches the widget registry on or off while no runtime is attached.
    ///
    /// While the registry is on, each frame records its widgets, and
    /// [`DevMcp::widgets`] reads the widgets of the last finished frame. The
    /// registry alone installs no input plugin, requests no repaint, and turns
    /// on no identity warning, so an app can switch it on in a release build,
    /// such as for a feature that picks a widget under the pointer. A frame
    /// that the registry records costs more than an inert one, so switch it
    /// off when the app no longer reads it. An attached runtime always records
    /// the widgets, and this call does not change it.
    pub fn set_widget_registry(&mut self, on: bool) {
        match (&self.state, on) {
            (DevMcpState::Inactive, true) => {
                self.state = DevMcpState::Registry(Arc::new(Inner::new()));
            }
            (DevMcpState::Registry(_), false) => self.state = DevMcpState::Inactive,
            _ => {}
        }
    }

    /// Returns the widgets that the last finished frame of `viewport_id`
    /// recorded, in recording order. Returns none while the registry is off
    /// and no runtime is attached.
    pub fn widgets(&self, viewport_id: egui::ViewportId) -> Vec<WidgetRegistryEntry> {
        self.recorder()
            .map(|inner| inner.widgets.widget_list(viewport_id))
            .unwrap_or_default()
    }

    /// Returns the state that records the widgets: the registry, or the
    /// attached runtime.
    fn recorder(&self) -> Option<&Arc<Inner>> {
        match &self.state {
            DevMcpState::Inactive => None,
            DevMcpState::Registry(inner) | DevMcpState::Active(inner) => Some(inner),
        }
    }

    #[doc(hidden)]
    pub fn inner_arc(&self) -> Option<Arc<Inner>> {
        self.inner().map(Arc::clone)
    }

    #[doc(hidden)]
    pub fn runtime_hooks(&self) -> Option<Arc<dyn RuntimeHooks>> {
        self.inner().and_then(|inner| inner.runtime_hooks())
    }

    fn verbose_logging_enabled(&self) -> bool {
        self.inner().map_or_else(
            || self.shared.verbose_logging.load(Ordering::Relaxed),
            |inner| inner.verbose_logging(),
        )
    }

    /// Register the one fixture handler of the app, on the attached runtime
    /// too when there is one.
    fn set_fixture_handler(self, handler: FixtureHandler) -> Result<Self, DevMcpConfigError> {
        if lock(&self.shared.fixture_handler, "devmcp fixture handler lock").is_some() {
            return Err(DevMcpConfigError::duplicate_fixture_handler());
        }
        if let Some(inner) = self.inner() {
            inner.fixtures.set_handler(handler.clone())?;
        }
        *lock(&self.shared.fixture_handler, "devmcp fixture handler lock") = Some(handler);
        Ok(self)
    }

    #[cfg(test)]
    fn context_for(&self, viewport_id: egui::ViewportId) -> Option<Context> {
        self.inner()
            .and_then(|inner| inner.context_for(viewport_id))
    }

    #[doc(hidden)]
    #[must_use]
    pub fn activate_runtime(mut self, inner: Arc<Inner>, hooks: Arc<dyn RuntimeHooks>) -> Self {
        inner.set_runtime_hooks(hooks);
        inner.set_verbose_logging(self.shared.verbose_logging.load(Ordering::Relaxed));
        inner.set_automation_options(*lock(
            &self.shared.automation_options,
            "devmcp automation options lock",
        ));
        let fixtures = lock(&self.shared.fixtures, "devmcp fixtures lock").clone();
        if !fixtures.is_empty() {
            inner.fixtures.set_fixtures(fixtures);
        }
        if let Some(handler) =
            lock(&self.shared.fixture_handler, "devmcp fixture handler lock").clone()
        {
            inner
                .fixtures
                .set_handler(handler)
                .expect("fixture handler was validated before runtime activation");
        }
        inner.set_shutdown_handler(
            lock(
                &self.shared.shutdown_handler,
                "devmcp shutdown handler lock",
            )
            .clone(),
        );
        inner.diagnostics.set_providers_from(&self.diagnostics);
        inner.idle.set_from(&self.idle);
        self.state = DevMcpState::Active(inner);
        self
    }

    /// Returns the state of the attached runtime.
    pub(crate) fn inner(&self) -> Option<&Arc<Inner>> {
        match &self.state {
            DevMcpState::Inactive | DevMcpState::Registry(_) => None,
            DevMcpState::Active(inner) => Some(inner),
        }
    }

    /// Begin a frame, enabling widget tracking for this thread.
    ///
    /// Prefer [`FrameGuard`] over calling this directly.
    pub(crate) fn begin_frame(&self, ctx: &Context) -> bool {
        if let DevMcpState::Registry(inner) = &self.state {
            return begin_registry_frame(inner, ctx.viewport_id());
        }
        let Some(inner) = self.inner() else {
            return false;
        };
        if ctx.with_plugin::<AutomationPlugin, _>(|_| ()).is_none() {
            ctx.add_plugin(AutomationPlugin::installed_during(
                self.clone(),
                ctx.viewport_id(),
            ));
            // egui paints its identity warnings only when this option is on,
            // and it defaults to the debug build. The diagnostics of eguidev
            // read those paintings, so without this an app under automation
            // reports no identity warning at all in a release build, which
            // reads as an app with none.
            ctx.options_mut(|options| options.warn_on_id_clash = true);
        }
        let viewport_id = ctx.viewport_id();
        let outermost = inner.enter_viewport_frame(viewport_id);
        let pushed = AtomicBool::new(false);
        swallow_panic("begin_frame", || {
            // A nested guard must not stamp the frame again: a fixture epoch
            // that began after the outer begin would let this frame prove
            // readiness for state that it partly rendered before.
            if outermost {
                inner.begin_frame(viewport_id);
            }
            inner.capture_context(viewport_id, ctx);
            if outermost && viewport_id == egui::ViewportId::ROOT {
                inner.fixtures.drain_ui(ctx);
                inner.diagnostics.drain_ui(ctx);
            }
            if outermost {
                inner.widgets.clear_registry(viewport_id);
                ACTIVE.with(|active| {
                    if let Ok(mut active) = active.try_borrow_mut() {
                        active.push(Arc::clone(inner));
                        pushed.store(true, Ordering::Relaxed);
                    } else {
                        eprintln!("eguidev: begin_frame skipped; active already borrowed");
                    }
                });
            }
        });
        pushed.load(Ordering::Relaxed)
    }

    /// End a frame, finalizing widget registry and handling automation state.
    ///
    /// Prefer [`FrameGuard`] over calling this directly.
    pub(crate) fn end_frame(&self, ctx: &Context, pushed: bool) {
        if let DevMcpState::Registry(inner) = &self.state {
            end_registry_frame(inner, ctx, pushed);
            return;
        }
        let Some(inner) = self.inner() else {
            return;
        };
        let viewport_id = ctx.viewport_id();
        let outermost = inner.exit_viewport_frame(viewport_id);
        if outermost {
            swallow_panic("end_frame", || {
                self.finish_frame(inner, ctx);
            });
        }
        if pushed {
            ACTIVE.with(|active| {
                if let Ok(mut active) = active.try_borrow_mut() {
                    if active.last().is_some_and(|top| Arc::ptr_eq(top, inner)) {
                        active.pop();
                    }
                } else {
                    eprintln!("eguidev: end_frame skipped; active already borrowed");
                }
            });
        }
    }

    fn finish_frame(&self, inner: &Arc<Inner>, ctx: &Context) {
        let viewport_id = ctx.viewport_id();
        if ctx.will_discard() {
            return;
        }
        inner.widgets.apply_accessibility(viewport_id, ctx);
        inner.widgets.finalize_registry(viewport_id);
        inner.answer_layer_probes(ctx);
        let next_frame = inner.frame_count() + 1;
        let fixture_epoch = inner
            .finish_frame_fixture_epoch(viewport_id)
            .unwrap_or_else(|| inner.fixture_epoch());
        inner
            .viewports
            .capture_input_snapshot(ctx, fixture_epoch, next_frame);
        let pointer_pos = inner
            .viewports
            .input_snapshot(viewport_id)
            .and_then(|snapshot| snapshot.pointer_pos);
        inner
            .actions
            .record_pointer_report(viewport_id, next_frame, pointer_pos);
        if viewport_id == egui::ViewportId::ROOT {
            inner.idle.update_ui(ctx, next_frame);
        }
        inner.advance_frame();
        if let Some(hooks) = inner.runtime_hooks() {
            hooks.on_frame_end(inner, ctx);
            if inner.automation_options().keep_alive {
                ctx.request_repaint_after(KEEP_ALIVE_INTERVAL);
            }
        }
    }

    /// Clear script-visible widgets for a viewport that the app has hidden.
    pub fn clear_viewport(&self, viewport_id: egui::ViewportId) {
        let Some(inner) = self.inner() else {
            return;
        };
        inner.widgets.clear_registry(viewport_id);
        inner.widgets.finalize_registry(viewport_id);
    }

    fn drain_actions_into_raw_input(
        &self,
        inner: &Arc<Inner>,
        viewport_id: egui::ViewportId,
        base_modifiers: egui::Modifiers,
        previous_pointer_pos: Option<egui::Pos2>,
        raw_input: &mut egui::RawInput,
    ) {
        let actions = inner
            .actions
            .drain_actions(viewport_id, inner.frame_count());
        if !actions.is_empty() && inner.automation_options().cursor {
            inner.cursor.observe(viewport_id, &actions);
        }
        if !actions.is_empty() {
            inner
                .last_action_frame
                .store(inner.frame_count(), Ordering::Relaxed);
            if self.verbose_logging_enabled() {
                eprintln!(
                    "eguidev: input_hook viewport={:?} actions={}",
                    viewport_id,
                    actions.len()
                );
            }
        }
        let mut current_modifiers = base_modifiers;
        let mut modifiers_changed = false;
        let mut force_focus = false;
        for action in &actions {
            if let InputAction::Key {
                pressed, modifiers, ..
            } = action
            {
                modifiers_changed = true;
                current_modifiers = if *pressed {
                    base_modifiers.plus((*modifiers).into())
                } else {
                    base_modifiers
                };
            }
            if matches!(
                action,
                InputAction::Key { .. } | InputAction::Text { .. } | InputAction::Paste { .. }
            ) {
                force_focus = true;
            }
        }
        if force_focus {
            raw_input.focused = true;
        }
        for action in actions {
            action.apply(raw_input);
        }
        // Egui retains the pointer between passes. Restore it only when input
        // would change it; a redundant move keeps requesting another repaint.
        let pointer_pos = raw_input
            .events
            .iter()
            .fold(previous_pointer_pos, |pos, event| match event {
                egui::Event::PointerMoved(pos) | egui::Event::PointerButton { pos, .. } => {
                    Some(*pos)
                }
                egui::Event::PointerGone => None,
                _ => pos,
            });
        if let Some(pos) = inner.actions.pointer_pos(viewport_id)
            && pointer_pos != Some(pos.into())
        {
            raw_input.events.push(egui::Event::PointerMoved(pos.into()));
        }
        if modifiers_changed {
            raw_input
                .events
                .push(egui::Event::ModifiersChanged(current_modifiers));
        }
    }
}

/// Begins a frame of the registry alone: the outermost frame of a viewport
/// clears its widgets and makes the registry the recorder of the thread.
/// Returns whether it pushed the recording stack.
fn begin_registry_frame(inner: &Arc<Inner>, viewport_id: egui::ViewportId) -> bool {
    if !inner.enter_viewport_frame(viewport_id) {
        return false;
    }
    inner.widgets.clear_registry(viewport_id);
    ACTIVE.with(|active| match active.try_borrow_mut() {
        Ok(mut active) => {
            active.push(Arc::clone(inner));
            true
        }
        Err(_) => {
            eprintln!("eguidev: begin_frame skipped; active already borrowed");
            false
        }
    })
}

/// Ends a frame of the registry alone: the outermost frame of a viewport makes
/// its widgets the widgets that [`DevMcp::widgets`] reads. A discarded frame
/// keeps the widgets of the frame before it.
fn end_registry_frame(inner: &Arc<Inner>, ctx: &Context, pushed: bool) {
    let viewport_id = ctx.viewport_id();
    if inner.exit_viewport_frame(viewport_id) && !ctx.will_discard() {
        inner.widgets.finalize_registry(viewport_id);
    }
    if pushed {
        ACTIVE.with(|active| {
            if let Ok(mut active) = active.try_borrow_mut()
                && active.last().is_some_and(|top| Arc::ptr_eq(top, inner))
            {
                active.pop();
            }
        });
    }
}

/// RAII guard that calls `begin_frame` and `end_frame` automatically.
#[must_use = "FrameGuard must be held for the duration of the frame"]
pub struct FrameGuard<'a> {
    /// DevMcp handle for the active frame.
    devmcp: &'a DevMcp,
    /// Egui context for the current frame.
    ctx: &'a egui::Context,
    /// Whether this guard pushed the recording stack.
    pushed: bool,
}

impl<'a> FrameGuard<'a> {
    /// Create a new frame guard for the provided DevMcp.
    pub fn new(devmcp: &'a DevMcp, ctx: &'a Context) -> Self {
        let pushed = devmcp.begin_frame(ctx);
        Self {
            devmcp,
            ctx,
            pushed,
        }
    }
}

impl Drop for FrameGuard<'_> {
    fn drop(&mut self) {
        self.devmcp.end_frame(self.ctx, self.pushed);
    }
}

/// Wrap one viewport frame and register `container_id` as its root container.
///
/// Call this once for each rendered viewport pass, and render all instrumented
/// widgets for that pass inside `add_contents`. Consume pending fixture state
/// inside the closure too, so its frame epoch covers the state being rendered.
/// If the viewport has a semantic
/// name, call `name_viewport` from inside `add_contents` so the active frame is
/// already installed.
pub fn frame_scope<R>(
    devmcp: &DevMcp,
    ui: &mut egui::Ui,
    container_id: impl Into<String>,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let ctx = ui.ctx().clone();
    let _guard = FrameGuard::new(devmcp, &ctx);
    container(ui, container_id, add_contents)
}

#[cfg(test)]
#[allow(deprecated)]
#[allow(clippy::tests_outside_test_module)]
mod inactive_tests {
    use std::{
        any::Any,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering as AtomicOrdering},
        },
    };

    use egui::{Context, Plugin};

    use super::*;
    use crate::{actions::InputAction, instrument, registry::Inner, types::Pos2, ui_ext::DevUiExt};

    #[derive(Default)]
    struct CountingRuntimeHooks {
        frame_end_calls: AtomicUsize,
        output_calls: AtomicUsize,
        output_viewports: Mutex<Vec<egui::ViewportId>>,
    }

    impl RuntimeHooks for CountingRuntimeHooks {
        fn as_any(&self) -> &(dyn Any + Send + Sync) {
            self
        }

        fn on_frame_end(&self, _inner: &Inner, _ctx: &Context) {
            self.frame_end_calls.fetch_add(1, AtomicOrdering::Relaxed);
        }

        fn on_egui_output(
            &self,
            _inner: &Inner,
            viewport_id: egui::ViewportId,
            _output: &FullOutput,
        ) {
            self.output_calls.fetch_add(1, AtomicOrdering::Relaxed);
            self.output_viewports
                .lock()
                .expect("output viewports lock")
                .push(viewport_id);
        }
    }

    /// Run one root frame through a frame guard. With `discard`, the first
    /// pass requests a discard, so the frame runs two passes.
    fn run_guarded_frame(ctx: &Context, devmcp: &DevMcp, discard: bool) {
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let pass_context = ui.ctx().clone();
            let _guard = FrameGuard::new(devmcp, &pass_context);
            if discard && pass_context.current_pass_index() == 0 {
                pass_context.request_discard("test");
            }
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn each_captured_frame_records_its_time_and_passes() {
        let inner = Arc::new(Inner::new());
        let devmcp = DevMcp::new().activate_runtime(
            Arc::clone(&inner),
            Arc::new(CountingRuntimeHooks::default()),
        );
        let ctx = Context::default();
        // The first frame installs the plugin during its pass, too late to
        // time.
        run_guarded_frame(&ctx, &devmcp, false);
        assert!(
            inner
                .frame_timings
                .since(egui::ViewportId::ROOT, 0)
                .is_empty()
        );

        run_guarded_frame(&ctx, &devmcp, false);
        run_guarded_frame(&ctx, &devmcp, true);

        let frames = inner.frame_timings.since(egui::ViewportId::ROOT, 0);
        let captured = inner
            .viewports
            .capture_snapshot(egui::ViewportId::ROOT)
            .expect("capture")
            .frame_count;
        assert_eq!(
            frames
                .iter()
                .map(|frame| (frame.frame, frame.passes))
                .collect::<Vec<_>>(),
            [(captured - 1, 1), (captured, 2)]
        );
        assert_eq!(
            frames[0].interval_ms, None,
            "the first timed frame has no previous start"
        );
        assert!(frames[1].interval_ms.is_some());
        assert!(frames.iter().all(|frame| frame.pass_ms >= 0.0));
    }

    #[test]
    fn a_nested_frame_reports_the_output_of_its_own_viewport() {
        let inner = Arc::new(Inner::new());
        let hooks = Arc::new(CountingRuntimeHooks::default());
        let runtime_hooks: Arc<dyn RuntimeHooks> = hooks.clone();
        let devmcp = DevMcp::new().activate_runtime(Arc::clone(&inner), runtime_hooks);
        let parent = egui::ViewportId::from_hash_of("parent");
        let child = egui::ViewportId::from_hash_of("child");
        let mut plugin = AutomationPlugin {
            devmcp,
            frames: Vec::new(),
        };
        let ctx = Context::default();
        let mut output = FullOutput::default();
        output.platform_output.num_completed_passes = 1;
        for viewport_id in [parent, child] {
            let mut raw_input = egui::RawInput {
                viewport_id,
                ..Default::default()
            };
            plugin.input_hook(&ctx, &mut raw_input);
        }
        plugin.output_hook(&ctx, &mut output.clone());
        plugin.output_hook(&ctx, &mut output);

        assert_eq!(
            *hooks
                .output_viewports
                .lock()
                .expect("output viewports lock"),
            [child, parent]
        );
        assert!(plugin.frames.is_empty());
    }

    #[test]
    fn inactive_input_hook_plugin_is_a_noop() {
        let devmcp = DevMcp::new();
        let ctx = Context::default();
        let mut plugin = AutomationPlugin {
            devmcp,
            frames: Vec::new(),
        };
        let mut raw_input = egui::RawInput {
            viewport_id: egui::ViewportId::ROOT,
            focused: false,
            ..Default::default()
        };

        plugin.input_hook(&ctx, &mut raw_input);

        assert!(!raw_input.focused);
        assert!(raw_input.events.is_empty());
    }

    #[test]
    fn input_hook_plugin_injects_queued_actions_for_viewport() {
        let inner = Arc::new(Inner::new());
        let hooks: Arc<dyn RuntimeHooks> = Arc::new(CountingRuntimeHooks::default());
        let viewport_id = egui::ViewportId::from_hash_of("secondary");
        inner.queue_action(
            viewport_id,
            InputAction::Text {
                text: "event".to_string(),
            },
        );
        let devmcp = DevMcp::new().activate_runtime(inner, hooks);
        let mut plugin = AutomationPlugin {
            devmcp,
            frames: Vec::new(),
        };
        let ctx = Context::default();
        let mut raw_input = egui::RawInput {
            viewport_id,
            ..Default::default()
        };

        plugin.input_hook(&ctx, &mut raw_input);

        assert_eq!(
            raw_input.events,
            vec![egui::Event::Text("event".to_string())],
            "plugin should inject queued actions for the pass's viewport"
        );
    }

    #[test]
    fn popup_dismissal_delivers_escape_only_to_its_viewport() {
        let inner = Arc::new(Inner::new());
        let secondary = egui::ViewportId::from_hash_of("secondary");
        let ctx = Context::default();
        inner.capture_context(egui::ViewportId::ROOT, &ctx);
        inner.capture_context(secondary, &ctx);
        let devmcp = DevMcp::new().activate_runtime(
            Arc::clone(&inner),
            Arc::new(CountingRuntimeHooks::default()),
        );
        let mut plugin = AutomationPlugin {
            devmcp,
            frames: Vec::new(),
        };

        inner.dismiss_transient_ui(Some(secondary));

        let mut root_input = egui::RawInput::default();
        plugin.input_hook(&ctx, &mut root_input);
        assert!(root_input.events.is_empty());

        let mut secondary_input = egui::RawInput {
            viewport_id: secondary,
            ..Default::default()
        };
        plugin.input_hook(&ctx, &mut secondary_input);
        let mut expected = [true, false]
            .into_iter()
            .map(|pressed| egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .collect::<Vec<_>>();
        expected.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        assert_eq!(secondary_input.events, expected);
        assert!(!inner.actions.has_pending_actions(secondary));
    }

    #[test]
    fn popup_dismissal_preserves_other_viewport_popup_and_focus() {
        let inner = Arc::new(Inner::new());
        let devmcp = DevMcp::new().activate_runtime(
            Arc::clone(&inner),
            Arc::new(CountingRuntimeHooks::default()),
        );
        let ctx = Context::default();
        let root = egui::ViewportId::ROOT;
        let secondary = egui::ViewportId::from_hash_of("secondary");
        let input = |viewport_id| {
            let mut raw = egui::RawInput {
                viewport_id,
                ..Default::default()
            };
            raw.viewports.insert(secondary, Default::default());
            raw
        };
        // Install the plugin before opening either viewport's transient UI.
        ctx.run_ui(input(root), |ui| {
            let _guard = FrameGuard::new(&devmcp, ui.ctx());
        })
        .drop_without_applying_deltas();
        let render = |viewport_id, open| {
            let mut state = (false, false);
            ctx.run_ui(input(viewport_id), |ui| {
                let pass_context = ui.ctx().clone();
                let _guard = FrameGuard::new(&devmcp, &pass_context);
                let edit_id = egui::Id::unique((viewport_id, "edit"));
                let popup_id = egui::Id::unique((viewport_id, "popup"));
                let mut text = String::new();
                let edit = ui.add(egui::TextEdit::singleline(&mut text).id(edit_id));
                let anchor = ui.button("Open");
                if open {
                    egui::Popup::open_id(ui.ctx(), popup_id);
                    edit.request_focus();
                }
                egui::Popup::new(popup_id, ui.ctx().clone(), &anchor, anchor.layer_id)
                    .open_memory(None)
                    .show(|ui| {
                        ui.label("Popup");
                    });
                state = (
                    egui::Popup::is_id_open(ui.ctx(), popup_id),
                    ui.ctx().memory(|memory| memory.has_focus(edit_id)),
                );
            })
            .drop_without_applying_deltas();
            state
        };
        assert_eq!(render(root, true), (true, true));
        assert_eq!(render(secondary, true), (true, true));

        inner.dismiss_transient_ui(Some(root));

        assert_eq!(render(root, false), (false, false));
        assert_eq!(render(secondary, false), (true, true));
    }

    #[test]
    fn input_hook_plugin_retains_the_synthetic_pointer_position() {
        let inner = Arc::new(Inner::new());
        let viewport_id = egui::ViewportId::ROOT;
        let pos = Pos2 { x: 12.0, y: 34.0 };
        inner.queue_action(viewport_id, InputAction::PointerMove { pos });
        let devmcp =
            DevMcp::new().activate_runtime(inner, Arc::new(CountingRuntimeHooks::default()));
        let mut plugin = AutomationPlugin {
            devmcp,
            frames: Vec::new(),
        };
        let ctx = Context::default();
        let mut first = egui::RawInput {
            viewport_id,
            ..Default::default()
        };
        plugin.input_hook(&ctx, &mut first);
        assert_eq!(
            first.events,
            vec![egui::Event::PointerMoved(egui::pos2(12.0, 34.0))]
        );

        let mut next = egui::RawInput {
            viewport_id,
            events: vec![egui::Event::PointerGone],
            ..Default::default()
        };
        plugin.input_hook(&ctx, &mut next);
        assert_eq!(
            next.events,
            vec![
                egui::Event::PointerGone,
                egui::Event::PointerMoved(egui::pos2(12.0, 34.0)),
            ]
        );
    }

    #[test]
    fn synthetic_pointer_settles_without_repaint_and_recovers_from_native_input() {
        let inner = Arc::new(Inner::new());
        let root = egui::ViewportId::ROOT;
        let secondary = egui::ViewportId::from_hash_of("secondary");
        let positions = [
            (root, egui::pos2(12.0, 34.0)),
            (secondary, egui::pos2(56.0, 78.0)),
        ];
        for (viewport, pos) in positions {
            inner.queue_action(viewport, InputAction::PointerMove { pos: pos.into() });
        }
        let devmcp = DevMcp::new()
            .keep_alive(false)
            .activate_runtime(inner, Arc::new(CountingRuntimeHooks::default()));
        let ctx = Context::default();
        ctx.add_plugin(AutomationPlugin {
            devmcp,
            frames: Vec::new(),
        });
        ctx.set_embed_viewports(false);
        let render = |viewport_id, events| {
            let mut input = egui::RawInput {
                viewport_id,
                events,
                ..Default::default()
            };
            input.viewports.insert(secondary, Default::default());
            let mut observed = (Vec::new(), None);
            let output = ctx.run_ui(input, |ui| {
                if viewport_id == root {
                    ui.ctx().show_viewport_deferred(
                        secondary,
                        egui::ViewportBuilder::default(),
                        |_, _| {},
                    );
                }
                observed = ui.input(|input| (input.events.clone(), input.pointer.latest_pos()));
            });
            let delay = output.viewport_output[&viewport_id].repaint_delay;
            output.drop_without_applying_deltas();
            (observed.0, observed.1, delay)
        };
        for (viewport, pos) in positions {
            let (events, pointer, _) = render(viewport, Vec::new());
            assert_eq!(events, vec![egui::Event::PointerMoved(pos)]);
            assert_eq!(pointer, Some(pos));
        }
        for pass in 0..4 {
            for (viewport, pos) in positions {
                let (events, pointer, delay) = render(viewport, Vec::new());
                assert!(events.is_empty(), "idle pass injected input: {events:?}");
                assert_eq!(pointer, Some(pos));
                if pass == 3 {
                    assert!(
                        delay > Duration::ZERO,
                        "idle pointer requested another frame"
                    );
                }
            }
        }
        let restored = positions[1].1;
        for native in [
            egui::Event::PointerGone,
            egui::Event::PointerMoved(egui::pos2(100.0, 100.0)),
            egui::Event::PointerButton {
                pos: egui::pos2(200.0, 200.0),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ] {
            let (events, pointer, _) = render(secondary, vec![native.clone()]);
            assert_eq!(events, vec![native, egui::Event::PointerMoved(restored)]);
            assert_eq!(pointer, Some(restored));
            assert!(render(secondary, Vec::new()).0.is_empty());
            assert!(render(root, Vec::new()).0.is_empty());
        }
    }

    #[test]
    fn frame_guard_publishes_only_the_settled_multipass_registry() {
        let inner = Arc::new(Inner::new());
        let hooks = Arc::new(CountingRuntimeHooks::default());
        let runtime_hooks: Arc<dyn RuntimeHooks> = hooks.clone();
        let devmcp = DevMcp::new().activate_runtime(Arc::clone(&inner), runtime_hooks);
        let ctx = Context::default();
        let pass = AtomicUsize::new(0);

        ctx.run_ui(egui::RawInput::default(), |ui| {
            let pass_context = ui.ctx().clone();
            let _guard = FrameGuard::new(&devmcp, &pass_context);
            if pass.fetch_add(1, AtomicOrdering::Relaxed) == 0 {
                let _response = ui.dev_button("discarded", "Discarded");
                ui.ctx().request_discard("test sizing pass");
            } else {
                let _response = ui.dev_button("settled", "Settled");
            }
        })
        .drop_without_applying_deltas();

        let widgets = inner.widgets.widget_list(egui::ViewportId::ROOT);
        assert_eq!(
            widgets
                .iter()
                .map(|widget| widget.id.as_str())
                .collect::<Vec<_>>(),
            ["settled"]
        );
        assert_eq!(inner.frame_count(), 1);
        assert_eq!(hooks.frame_end_calls.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn frame_guard_installs_automation_plugin_on_each_context() {
        let inner = Arc::new(Inner::new());
        let hooks = Arc::new(CountingRuntimeHooks::default());
        let runtime_hooks: Arc<dyn RuntimeHooks> = hooks.clone();
        let devmcp = DevMcp::new().activate_runtime(inner, runtime_hooks);
        let root = Context::default();
        let secondary = Context::default();

        for (ctx, viewport_id) in [
            (&root, egui::ViewportId::ROOT),
            (&secondary, egui::ViewportId::from_hash_of("secondary")),
        ] {
            let mut raw_input = egui::RawInput {
                viewport_id,
                ..Default::default()
            };
            raw_input.viewports.insert(viewport_id, Default::default());
            ctx.run_ui(raw_input, |ui| {
                let _guard = FrameGuard::new(&devmcp, ui.ctx());
            })
            .drop_without_applying_deltas();
        }

        assert_eq!(
            hooks.output_calls.load(AtomicOrdering::Relaxed),
            2,
            "each egui context should forward its completed output"
        );
        assert_eq!(
            *hooks
                .output_viewports
                .lock()
                .expect("output viewports lock"),
            [
                egui::ViewportId::ROOT,
                egui::ViewportId::from_hash_of("secondary"),
            ]
        );
    }

    #[test]
    fn frame_guard_requests_repaint_when_keep_alive_is_enabled() {
        let inner = Arc::new(Inner::new());
        let hooks: Arc<dyn RuntimeHooks> = Arc::new(CountingRuntimeHooks::default());
        let devmcp = DevMcp::new().activate_runtime(inner, hooks);
        let ctx = Context::default();
        let repaint_delays = Arc::new(Mutex::new(Vec::new()));
        let repaint_delays_for_callback = Arc::clone(&repaint_delays);
        ctx.set_request_repaint_callback(move |info| {
            repaint_delays_for_callback
                .lock()
                .expect("repaint delay lock")
                .push(info.delay);
        });

        {
            let _guard = FrameGuard::new(&devmcp, &ctx);
        }

        let repaint_delays = repaint_delays.lock().expect("repaint delay lock");
        assert_eq!(repaint_delays.len(), 1);
        assert!(repaint_delays[0] > Duration::from_millis(200));
        assert!(repaint_delays[0] <= KEEP_ALIVE_INTERVAL);
    }

    #[test]
    fn frame_guard_does_not_request_repaint_when_keep_alive_is_disabled() {
        let inner = Arc::new(Inner::new());
        let hooks = Arc::new(CountingRuntimeHooks::default());
        let runtime_hooks: Arc<dyn RuntimeHooks> = hooks.clone();
        let devmcp = DevMcp::new()
            .keep_alive(false)
            .activate_runtime(inner, runtime_hooks);
        let ctx = Context::default();
        let repaint_count = Arc::new(AtomicUsize::new(0));
        let repaint_count_for_callback = Arc::clone(&repaint_count);
        ctx.set_request_repaint_callback(move |_| {
            repaint_count_for_callback.fetch_add(1, AtomicOrdering::Relaxed);
        });

        {
            let _guard = FrameGuard::new(&devmcp, &ctx);
        }

        assert_eq!(hooks.frame_end_calls.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(repaint_count.load(AtomicOrdering::Relaxed), 0);
    }

    #[test]
    fn widget_registry_records_without_a_runtime() {
        let mut devmcp = DevMcp::new();
        let ctx = Context::default();
        let frame = |devmcp: &DevMcp| {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                frame_scope(devmcp, ui, "root", |ui| {
                    let _response = ui.dev_button("registry.button", "Pick me");
                });
            })
            .drop_without_applying_deltas();
        };
        frame(&devmcp);
        assert!(devmcp.widgets(egui::ViewportId::ROOT).is_empty());

        devmcp.set_widget_registry(true);
        assert!(!devmcp.is_enabled(), "the registry attaches no runtime");
        frame(&devmcp);
        let widgets = devmcp.widgets(egui::ViewportId::ROOT);
        let button = widgets
            .iter()
            .find(|entry| entry.id == "registry.button")
            .expect("the button is recorded");
        assert_eq!(button.label.as_deref(), Some("Pick me"));
        assert!(button.visible);
        assert!(
            ctx.with_plugin::<AutomationPlugin, _>(|_| ()).is_none(),
            "the registry installs no input plugin"
        );
        assert!(instrument::active_inner().is_none());

        devmcp.set_widget_registry(false);
        assert!(devmcp.widgets(egui::ViewportId::ROOT).is_empty());
    }

    #[test]
    fn widget_registry_switch_keeps_an_attached_runtime() {
        let inner = Arc::new(Inner::new());
        let hooks: Arc<dyn RuntimeHooks> = Arc::new(CountingRuntimeHooks::default());
        let mut devmcp = DevMcp::new().activate_runtime(inner, hooks);
        devmcp.set_widget_registry(false);
        assert!(devmcp.is_enabled());
        devmcp.set_widget_registry(true);
        assert!(devmcp.is_enabled());
    }

    #[test]
    fn inactive_frame_guard_does_not_capture_context() {
        let devmcp = DevMcp::new();
        let ctx = Context::default();
        instrument::reset_test_counters();

        ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx().clone();
            let _guard = FrameGuard::new(&devmcp, &ctx);
            let _response = ui.dev_button("inactive.button", "Inactive");
            instrument::track_widget(ui, "inactive.custom", |ui| ui.label("Custom"));
        })
        .drop_without_applying_deltas();

        assert!(devmcp.context_for(egui::ViewportId::ROOT).is_none());
        assert_eq!(instrument::test_layout_capture_count(), 0);
    }

    #[test]
    fn integration_exit_releases_the_context_and_its_queued_commands() {
        let inner = Arc::new(Inner::new());
        let hooks: Arc<dyn RuntimeHooks> = Arc::new(CountingRuntimeHooks::default());
        let devmcp = DevMcp::new().activate_runtime(Arc::clone(&inner), hooks);
        let ctx = Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx().clone();
            let _guard = FrameGuard::new(&devmcp, &ctx);
            let _response = ui.dev_button("exit.button", "Exit");
        })
        .drop_without_applying_deltas();
        assert!(inner.has_context());

        let callback_dropped = Arc::new(AtomicBool::new(false));
        let guard = DropFlag(Arc::clone(&callback_dropped));
        inner.queue_command(
            egui::ViewportId::ROOT,
            egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |_| {
                drop(guard);
            })),
        );
        ctx.on_exit();

        assert!(!inner.has_context());
        assert!(callback_dropped.load(Ordering::Relaxed));
        assert!(
            inner
                .actions
                .drain_commands(egui::ViewportId::ROOT)
                .is_empty()
        );
    }

    /// Sets its flag when dropped.
    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    #[test]
    fn nested_frame_guard_keeps_parent_recording() {
        let inner = Arc::new(Inner::new());
        let hooks: Arc<dyn RuntimeHooks> = Arc::new(CountingRuntimeHooks::default());
        let devmcp = DevMcp::new().activate_runtime(inner, hooks);
        let ctx = Context::default();

        ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx().clone();
            let _outer = FrameGuard::new(&devmcp, &ctx);
            let _response = ui.dev_button("outer.first", "First");
            {
                let _inner = FrameGuard::new(&devmcp, &ctx);
                let _response = ui.dev_button("inner", "Inner");
            }
            assert!(
                instrument::active_inner().is_some(),
                "parent frame should stay active after the nested guard drops"
            );
            let _response = ui.dev_button("outer.second", "Second");
        })
        .drop_without_applying_deltas();

        let widgets = devmcp
            .inner()
            .expect("attached inner")
            .widgets
            .widget_list(egui::ViewportId::ROOT);
        let ids = widgets
            .iter()
            .map(|widget| widget.id.as_str())
            .collect::<Vec<_>>();
        assert!(ids.contains(&"outer.first"), "{ids:?}");
        assert!(ids.contains(&"inner"), "{ids:?}");
        assert!(ids.contains(&"outer.second"), "{ids:?}");
        assert!(
            ctx.plugin_opt::<AutomationPlugin>().is_some(),
            "second frame on the same context should reuse the installed plugin"
        );
    }

    #[test]
    fn nested_frame_guard_keeps_the_fixture_epoch_of_the_outer_frame() {
        let inner = Arc::new(Inner::new());
        let hooks: Arc<dyn RuntimeHooks> = Arc::new(CountingRuntimeHooks::default());
        let devmcp = DevMcp::new().activate_runtime(Arc::clone(&inner), hooks);
        let ctx = Context::default();
        let epoch_at_begin = inner.fixture_epoch();

        ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx().clone();
            let _outer = FrameGuard::new(&devmcp, &ctx);
            // A fixture handler returns while this frame is already running.
            inner.begin_fixture_epoch();
            let _inner = FrameGuard::new(&devmcp, &ctx);
        })
        .drop_without_applying_deltas();

        let capture = inner
            .viewports
            .capture_snapshot(egui::ViewportId::ROOT)
            .expect("frame capture");
        assert_eq!(
            capture.fixture_epoch, epoch_at_begin,
            "a frame that began before the handler returned cannot prove readiness"
        );
    }

    #[test]
    fn finish_frame_panic_does_not_leave_recording_armed() {
        struct PanicOnEnd;

        impl RuntimeHooks for PanicOnEnd {
            fn as_any(&self) -> &(dyn Any + Send + Sync) {
                self
            }

            fn on_frame_end(&self, _inner: &Inner, _ctx: &Context) {
                panic!("finish_frame test panic");
            }
        }

        let inner = Arc::new(Inner::new());
        let hooks: Arc<dyn RuntimeHooks> = Arc::new(PanicOnEnd);
        let devmcp = DevMcp::new().activate_runtime(inner, hooks);
        let ctx = Context::default();

        ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx().clone();
            let _guard = FrameGuard::new(&devmcp, &ctx);
            let _response = ui.dev_button("inside", "Inside");
        })
        .drop_without_applying_deltas();

        assert!(instrument::active_inner().is_none());

        ctx.run_ui(egui::RawInput::default(), |ui| {
            let _response = ui.dev_button("ungarded", "Ungarded");
        })
        .drop_without_applying_deltas();

        let widgets = devmcp
            .inner()
            .expect("attached inner")
            .widgets
            .widget_list(egui::ViewportId::ROOT);
        assert!(
            widgets.iter().all(|widget| widget.id != "ungarded"),
            "unguarded widgets must not record after a swallowed finish_frame panic"
        );
    }

    #[test]
    fn fixtures_refuse_an_invalid_spec_without_registering_it() {
        let invalid = FixtureSpec::new("", "A fixture without a name");
        let error = DevMcp::new()
            .fixtures([invalid])
            .expect_err("an invalid fixture is refused");
        assert_eq!(error.code, "invalid_fixture");
    }

    #[test]
    fn clone_shares_configuration() {
        let a = DevMcp::new();
        let b = a.clone();
        let spec = FixtureSpec::new("shared.fixture", "Shared").ready("shared.status");
        let b = b
            .verbose_logging(true)
            .keep_alive(false)
            .on_shutdown(|| {})
            .fixtures([spec])
            .expect("valid fixtures");
        let a = a.animations(true);

        assert!(a.verbose_logging_enabled());
        assert!(b.verbose_logging_enabled());
        assert_eq!(
            lock(&a.shared.fixtures, "devmcp fixtures lock")
                .iter()
                .map(|fixture| fixture.name.as_str())
                .collect::<Vec<_>>(),
            ["shared.fixture"]
        );
        let a_options = *lock(
            &a.shared.automation_options,
            "devmcp automation options lock",
        );
        let b_options = *lock(
            &b.shared.automation_options,
            "devmcp automation options lock",
        );
        assert!(!a_options.keep_alive);
        assert!(a_options.animations);
        assert_eq!(a_options, b_options);
        assert!(lock(&a.shared.fixture_handler, "devmcp fixture handler lock").is_none());
        assert!(lock(&a.shared.shutdown_handler, "devmcp shutdown handler lock").is_some());
    }
}
