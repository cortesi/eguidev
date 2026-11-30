//! Demo app exercising the DevMCP scripting surface.

use std::{
    env,
    error::Error,
    io, mem,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use eframe::{App, egui};
use egui::{
    Color32, ColorImage, TextureHandle, TextureOptions,
    scroll_area::{ScrollBarVisibility, State as ScrollState},
};
use eguidev::{
    ButtonOptions, CheckboxOptions, DevMcp, DevScrollAreaExt, DevUiExt, FixtureCall, FixtureError,
    FixtureParam, FixtureResponse, FixtureResult, FixtureSpec, FixtureTargetSpec,
    ProgressBarOptions, ScrollAreaState, TextEditOptions, ViewportSel, WidgetRange, WidgetRole,
    WidgetRoleMeta, WidgetValue,
};
use eguidev_runtime::attach as attach_runtime;
use serde_json::json;

use crate::pointer::PointerSurface;

mod pointer;

/// Shared result type for the demo binary entry point.
type MainResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

/// Stable viewport id for the secondary viewport fixture surface.
fn secondary_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("eguidev_demo.secondary")
}

/// Stable viewport id for the smoke-test occluder window.
fn occluder_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("eguidev_demo.occluder")
}

/// Fixture catalog for the demo app.
fn demo_fixtures() -> Vec<FixtureSpec> {
    let secondary = ViewportSel::name("secondary").expect("valid viewport name");
    let occluder = ViewportSel::name("occluder").expect("valid viewport name");
    vec![
        FixtureSpec::new("basic.default", "Reset to the initial demo state.")
            .ready_label("basic.status", "Waiting for input.")
            .ready_scroll_at("basic.scroll", egui::vec2(0.0, 0.0), 0.75),
        FixtureSpec::new(
            "basic.empty",
            "Clear inputs, disable toggle, and reset intensity.",
        )
        .ready_label("basic.status", "Fixture: empty")
        .ready_value("basic.enabled", eguidev::WidgetValue::Bool(false)),
        FixtureSpec::new(
            "basic.scrolled",
            "Jump the scroll area down to a later row.",
        )
        .ready_label("basic.status", "Fixture: scrolled")
        .ready_scroll("basic.scroll")
        .param(
            FixtureParam::float("offset", "Vertical scroll offset in points.")
                .default(300.0)
                .range(0.0, 600.0),
        )
        .tag("basic")
        .tag("scroll"),
        FixtureSpec::new(
            "basic.overlay_reset_probe",
            "Reset probe for overlay-local fixture input.",
        )
        .ready_label("basic.status", "Fixture: overlay reset probe")
        .ready_value(
            "overlay.fixture_probe.input",
            eguidev::WidgetValue::Text(String::new()),
        ),
        FixtureSpec::new(
            "viewports.default",
            "Reset the secondary viewport to its default state.",
        )
        .ready_label("basic.status", "Waiting for input.")
        .ready_scroll_at_in(
            "viewports.scroll",
            egui::vec2(0.0, 0.0),
            0.75,
            secondary.clone(),
        ),
        FixtureSpec::new(
            "viewports.scrolled",
            "Jump the secondary viewport list down to a later row.",
        )
        .ready_label("basic.status", "Fixture: secondary viewport scrolled")
        .ready_scroll_in("viewports.scroll", secondary)
        .param(
            FixtureParam::float("offset", "Vertical scroll offset in points.")
                .default(300.0)
                .range(0.0, 600.0),
        )
        .tag("viewport")
        .tag("scroll"),
        FixtureSpec::new(
            "viewports.occluded",
            "Cover the root viewport with a dedicated always-on-top test viewport.",
        )
        .ready_label("basic.status", "Fixture: root viewport occluded")
        .ready_label_in("viewports.occluder.status", "Occluder active", occluder),
        FixtureSpec::new(
            "viewports.duplicate_names",
            "Deliberately register duplicate viewport names for fault testing.",
        )
        .ready_label("basic.status", "Fixture: duplicate viewport names"),
        FixtureSpec::new(
            "analysis.loaded",
            "Run the staged analysis pass to completion.",
        )
        .ready_label("basic.status", "Fixture: analysis loaded")
        .ready("status.summary")
        // `/complete` alone would already hold at zero of zero, so the static
        // ready names the pass itself and the handler returns the count.
        .ready_data("status.summary", "/pass", "analysis")
        .ready_data(
            "status.summary",
            "/pass_meta",
            json!({ "kind": "analysis" }),
        )
        .param(
            FixtureParam::int("games", "Games the staged pass analyses.")
                .default(6)
                .range(1.0, 60.0),
        )
        .tag("data"),
        FixtureSpec::new(
            "layout.gate",
            "Replace the root surface with a viewport-filling scroll area.",
        )
        .ready("gate.scroll")
        .ready_scroll("gate.scroll")
        .param(FixtureParam::float("offset", "Vertical scroll offset in points.").default(0.0))
        .param(
            FixtureParam::bool(
                "offenders",
                "Publish rects no ancestor can explain, so the gate reports them.",
            )
            .default(false),
        )
        .tag("layout"),
        FixtureSpec::new(
            "pointer.surface",
            "Replace the root surface with a partly covered row and a drag pad, and close the \
             secondary viewport.",
        )
        .ready_label("pointer.status", "Fixture: pointer surface")
        .ready("pointer.pad")
        .tag("pointer"),
    ]
}

/// Build the demo's DevMCP handle and attach the automation-only runtime.
fn build_devmcp(state: &Arc<Mutex<DemoState>>) -> MainResult<DevMcp> {
    let fixture_state = Arc::clone(state);
    let runtime_diagnostic_state = Arc::clone(state);
    let ui_diagnostic_state = Arc::clone(state);
    let devmcp = DevMcp::new()
        .fixtures(demo_fixtures())?
        .on_fixture_ui(move |_ctx, call| {
            let mut s = fixture_state.lock().expect("demo state lock");
            s.apply_fixture(call)
        })?
        .diagnostic("demo.runtime", move || {
            let s = runtime_diagnostic_state
                .lock()
                .expect("demo diagnostic state lock");
            Ok(json!({
                "ready": true,
                "status": s.status,
                "click_count": s.click_count,
                "secondary_visible": s.show_secondary,
                "secondary_selected_row": s.secondary_selected_row,
            }))
        })?
        .diagnostic_ui("demo.ui", move |ctx| {
            let s = ui_diagnostic_state
                .lock()
                .expect("demo UI diagnostic state lock");
            let viewport_id = ctx.viewport_id();
            let focused = ctx.input(|input| input.focused);
            Ok(json!({
                "ready": true,
                "viewport_id": format!("{viewport_id:?}"),
                "pixels_per_point": ctx.pixels_per_point(),
                "focused": focused,
                "secondary_visible": s.show_secondary,
            }))
        })?
        .on_idle_ui(|_ctx| true)?;
    Ok(attach_runtime(devmcp))
}

/// Launch the demo app.
fn main() -> MainResult<()> {
    let config = AppConfig::from_env()?;
    eguidev_runtime::enable_background_launch_guard();
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default().with_inner_size([800.0, 900.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Egui DevMCP Demo",
        options,
        Box::new(move |cc| Ok(Box::new(DemoApp::new(config, &cc.egui_ctx)?))),
    )
    .map_err(|error| io::Error::other(error.to_string()))?;

    Ok(())
}

#[derive(Debug, Clone, Copy)]
/// Parsed configuration for the demo app.
struct AppConfig {
    /// Whether the root viewport should stay covered by the smoke-test
    /// occluder.
    force_occluder: bool,
}

impl AppConfig {
    /// Load configuration from process args.
    fn from_env() -> MainResult<Self> {
        let mut force_occluder = false;
        let args = env::args_os().skip(1);

        for arg in args {
            if arg == "--force-occluder" {
                force_occluder = true;
                continue;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown argument: {}", PathBuf::from(arg).display()),
            )
            .into());
        }

        Ok(Self { force_occluder })
    }
}

#[derive(Debug, Clone, Copy)]
/// Snapshot of the last key event observed.
struct KeyEventSnapshot {
    /// Logical key for the event.
    key: egui::Key,
    /// Whether the key was pressed.
    pressed: bool,
    /// Modifiers active during the event.
    modifiers: egui::Modifiers,
    /// Whether the event was a key repeat.
    repeat: bool,
}

/// Demo radio-mode selection used to exercise stateful widgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DemoMode {
    /// Primary mode option.
    Alpha,
    /// Secondary mode option.
    Beta,
}

/// Which root surface the demo renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RootSurface {
    /// The ordinary widget playground.
    Playground,
    /// A viewport-filling scroll area used to exercise the layout gate.
    LayoutGate,
    /// A partly covered row and a drag pad, for pointer actions.
    Pointer,
}

/// Rows rendered by the layout-gate scroll area.
const GATE_ROW_COUNT: usize = 80;

/// Squares along one edge of the painter-drawn board.
const BOARD_EDGE: usize = 3;

/// Mutable demo state shared between the app and the fixture handler.
struct DemoState {
    /// Name field.
    name: String,
    /// Notes field.
    notes: String,
    /// Toggle state.
    enabled: bool,
    /// Slider value.
    intensity: f32,
    /// Combo-box choice.
    choice_index: usize,
    /// Choice of the second combo box, which carries the label of the first.
    /// Two boxes of one label must keep their own list and their own choice.
    second_choice_index: usize,
    /// Ranged float drag value.
    drag_float: f32,
    /// Ranged integer drag value.
    drag_int: i32,
    /// Selected-aware toolbar button state.
    toolbar_selected: bool,
    /// Toggle widget state.
    feature_toggle: bool,
    /// Third-state checkbox value.
    mixed_value: bool,
    /// Third-state checkbox visual flag.
    mixed_indeterminate: bool,
    /// Password field contents.
    password: String,
    /// Radio-group selection.
    mode: DemoMode,
    /// Selectable-row selection.
    selected_item: usize,
    /// Demo accent color.
    accent_color: Color32,
    /// Count of submit presses.
    click_count: u32,
    /// Status text shown in the UI.
    status: String,
    /// Whether the advanced panel is expanded.
    advanced_open: bool,
    /// Whether the input diagnostics section is expanded.
    input_debug_open: bool,
    /// Number of menu actions triggered.
    menu_action_count: u32,
    /// Number of link interactions observed.
    link_click_count: u32,
    /// Probe input used by fixture reset tests for overlay-like state.
    overlay_probe_input: String,
    /// Scroll state for the primary scroll demo.
    basic_scroll_state: ScrollAreaState,
    /// Whether the secondary viewport is visible.
    show_secondary: bool,
    /// Whether the test occluder viewport is visible.
    show_occluder: bool,
    /// Whether fixture resets should preserve the test occluder viewport.
    force_occluder: bool,
    /// Whether the occluder should deliberately reuse the secondary viewport
    /// name.
    duplicate_viewport_names: bool,
    /// Selected row index from the secondary viewport list.
    secondary_selected_row: usize,
    /// Editable text for the secondary viewport's focus demo.
    secondary_text: String,
    /// Accumulated drag offset for the secondary viewport drag region.
    secondary_drag_offset: egui::Vec2,
    /// Scroll state for the secondary viewport list.
    secondary_scroll_state: ScrollAreaState,
    /// Value advertised by the intentionally unwired secondary custom widget.
    secondary_unwired_value: i64,
    /// Last observed raw scroll delta.
    last_raw_scroll: egui::Vec2,
    /// Last observed smooth scroll delta.
    last_smooth_scroll: egui::Vec2,
    /// Last observed pointer position.
    last_pointer_pos: Option<egui::Pos2>,
    /// Number of scroll events seen in the last frame.
    last_scroll_event_count: usize,
    /// Number of input events seen in the last frame.
    last_event_count: usize,
    /// Last observed key event.
    last_key_event: Option<KeyEventSnapshot>,
    /// Last observed input modifiers.
    last_modifiers: egui::Modifiers,
    /// Accumulated drag offset for the root viewport drag region.
    root_drag_offset: egui::Vec2,
    /// Whether the floating demo window is open.
    widget_window_open: bool,
    /// Which root surface is rendered.
    root_surface: RootSurface,
    /// Scroll state for the viewport-filling layout-gate list.
    gate_scroll_state: ScrollAreaState,
    /// Whether the layout gate publishes its deliberate offenders.
    gate_offenders: bool,
    /// The pointer surface.
    pointer: PointerSurface,
    /// Total games the analysis pass will process.
    analysis_total: usize,
    /// Games analysed so far. Advances one per frame to model a staged load.
    analysed: usize,
    /// The id of the root scroll area, from the frame that showed it last.
    root_scroll_id: Option<egui::Id>,
    /// Clear the stored state of the root scroll area on the next frame.
    reset_root_scroll: bool,
}

/// Application state for the demo app.
struct DemoApp {
    /// DevMCP integration handle.
    devmcp: DevMcp,
    /// Shared mutable state.
    state: Arc<Mutex<DemoState>>,
    /// Preview texture shown in the demo.
    preview_texture: TextureHandle,
}

impl DemoState {
    /// Create the default demo state.
    fn new(force_occluder: bool) -> Self {
        Self {
            name: "Sky".to_string(),
            notes: "Try typing here.".to_string(),
            enabled: true,
            intensity: 42.0,
            choice_index: 1,
            second_choice_index: 0,
            drag_float: 1.5,
            drag_int: 7,
            toolbar_selected: true,
            feature_toggle: false,
            mixed_value: true,
            mixed_indeterminate: true,
            password: "opensesame".to_string(),
            mode: DemoMode::Alpha,
            selected_item: 1,
            accent_color: Color32::from_rgba_unmultiplied(64, 156, 255, 255),
            click_count: 0,
            status: "Waiting for input.".to_string(),
            advanced_open: false,
            input_debug_open: false,
            menu_action_count: 0,
            link_click_count: 0,
            overlay_probe_input: String::new(),
            basic_scroll_state: ScrollAreaState::default(),
            root_scroll_id: None,
            reset_root_scroll: false,
            show_secondary: true,
            show_occluder: force_occluder,
            force_occluder,
            duplicate_viewport_names: false,
            secondary_selected_row: 0,
            secondary_text: String::new(),
            secondary_drag_offset: egui::Vec2::ZERO,
            secondary_scroll_state: ScrollAreaState::default(),
            secondary_unwired_value: 0,
            last_raw_scroll: egui::Vec2::ZERO,
            last_smooth_scroll: egui::Vec2::ZERO,
            last_pointer_pos: None,
            last_scroll_event_count: 0,
            last_event_count: 0,
            last_key_event: None,
            last_modifiers: egui::Modifiers::default(),
            root_drag_offset: egui::Vec2::ZERO,
            widget_window_open: true,
            root_surface: RootSurface::Playground,
            gate_scroll_state: ScrollAreaState::default(),
            gate_offenders: false,
            pointer: PointerSurface::default(),
            analysis_total: 0,
            analysed: 0,
        }
    }

    /// Reset the demo state to its initial values.
    fn reset_state(&mut self) {
        self.name = "Sky".to_string();
        self.notes = "Try typing here.".to_string();
        self.enabled = true;
        self.intensity = 42.0;
        self.choice_index = 1;
        self.second_choice_index = 0;
        self.drag_float = 1.5;
        self.drag_int = 7;
        self.toolbar_selected = true;
        self.feature_toggle = false;
        self.mixed_value = true;
        self.mixed_indeterminate = true;
        self.password = "opensesame".to_string();
        self.mode = DemoMode::Alpha;
        self.selected_item = 1;
        self.accent_color = Color32::from_rgba_unmultiplied(64, 156, 255, 255);
        self.click_count = 0;
        self.status = "Waiting for input.".to_string();
        self.advanced_open = false;
        self.input_debug_open = false;
        self.menu_action_count = 0;
        self.link_click_count = 0;
        self.overlay_probe_input.clear();
        self.basic_scroll_state.reset();
        self.reset_root_scroll = true;
        self.show_secondary = true;
        self.show_occluder = self.force_occluder;
        self.duplicate_viewport_names = false;
        self.secondary_selected_row = 0;
        self.secondary_text.clear();
        self.secondary_drag_offset = egui::Vec2::ZERO;
        self.secondary_scroll_state.reset();
        self.secondary_unwired_value = 0;
        self.last_raw_scroll = egui::Vec2::ZERO;
        self.last_smooth_scroll = egui::Vec2::ZERO;
        self.last_pointer_pos = None;
        self.last_scroll_event_count = 0;
        self.last_event_count = 0;
        self.last_key_event = None;
        self.last_modifiers = egui::Modifiers::default();
        self.root_drag_offset = egui::Vec2::ZERO;
        self.widget_window_open = true;
        self.root_surface = RootSurface::Playground;
        self.gate_scroll_state.reset();
        self.gate_offenders = false;
        self.pointer = PointerSurface::default();
        self.analysis_total = 0;
        self.analysed = 0;
    }

    /// Apply a named fixture to the demo state.
    fn apply_fixture(&mut self, call: &FixtureCall) -> FixtureResult {
        self.reset_state();
        match call.name.as_str() {
            "basic.default" => Ok(FixtureResponse::new()),
            "basic.empty" => {
                self.name.clear();
                self.notes.clear();
                self.enabled = false;
                self.intensity = 0.0;
                self.choice_index = 0;
                self.second_choice_index = 2;
                self.drag_float = -2.5;
                self.drag_int = -1;
                self.toolbar_selected = false;
                self.feature_toggle = true;
                self.mixed_value = false;
                self.mixed_indeterminate = false;
                self.password.clear();
                self.mode = DemoMode::Beta;
                self.selected_item = 2;
                self.accent_color = Color32::from_rgba_unmultiplied(224, 96, 96, 255);
                self.status = "Fixture: empty".to_string();
                Ok(FixtureResponse::new())
            }
            "basic.scrolled" => {
                let offset = call.params.float("offset");
                self.basic_scroll_state
                    .jump_to(egui::vec2(0.0, offset as f32));
                self.status = "Fixture: scrolled".to_string();
                Ok(FixtureResponse::new().value("offset", offset).ready(
                    FixtureTargetSpec::scroll_at(
                        "basic.scroll",
                        egui::vec2(0.0, offset as f32),
                        0.75,
                    ),
                ))
            }
            "basic.overlay_reset_probe" => {
                self.status = "Fixture: overlay reset probe".to_string();
                Ok(FixtureResponse::new())
            }
            "viewports.default" => Ok(FixtureResponse::new()),
            "viewports.scrolled" => {
                let offset = call.params.float("offset");
                self.secondary_scroll_state
                    .jump_to(egui::vec2(0.0, offset as f32));
                self.status = "Fixture: secondary viewport scrolled".to_string();
                Ok(FixtureResponse::new().value("offset", offset).ready(
                    FixtureTargetSpec::scroll_at(
                        "viewports.scroll",
                        egui::vec2(0.0, offset as f32),
                        32.0,
                    )
                    .in_viewport(ViewportSel::name("secondary").expect("valid viewport name")),
                ))
            }
            "viewports.occluded" => {
                self.show_occluder = true;
                self.status = "Fixture: root viewport occluded".to_string();
                Ok(FixtureResponse::new())
            }
            "viewports.duplicate_names" => {
                self.show_secondary = true;
                self.show_occluder = true;
                self.duplicate_viewport_names = true;
                self.status = "Fixture: duplicate viewport names".to_string();
                Ok(FixtureResponse::new())
            }
            "analysis.loaded" => {
                let games = call.params.int("games").max(0) as usize;
                self.analysis_total = games;
                self.analysed = 0;
                self.status = "Fixture: analysis loaded".to_string();
                Ok(FixtureResponse::new().value("games", games as i64).ready(
                    FixtureTargetSpec::data("status.summary", "/analysed", games as i64),
                ))
            }
            "pointer.surface" => {
                self.root_surface = RootSurface::Pointer;
                // Without a child viewport, a minimized root runs no frames.
                self.show_secondary = false;
                self.status = "Fixture: pointer surface".to_string();
                Ok(FixtureResponse::new())
            }
            "layout.gate" => {
                let offset = call.params.float("offset");
                self.root_surface = RootSurface::LayoutGate;
                self.gate_offenders = call.params.bool("offenders");
                self.gate_scroll_state
                    .jump_to(egui::vec2(0.0, offset as f32));
                self.status = "Fixture: layout gate".to_string();
                Ok(FixtureResponse::new().value("offset", offset))
            }
            _ => Err(FixtureError::new(
                "unknown_fixture",
                format!("unknown fixture: {}", call.name),
            )),
        }
    }
}

impl DemoApp {
    /// Build a new demo app from the parsed configuration.
    fn new(config: AppConfig, ctx: &egui::Context) -> MainResult<Self> {
        let state = Arc::new(Mutex::new(DemoState::new(config.force_occluder)));
        let devmcp = build_devmcp(&state)?;
        let preview_texture = ctx.load_texture(
            "eguidev_demo.preview",
            ColorImage::filled([16, 16], Color32::from_rgb(64, 156, 255)),
            TextureOptions::LINEAR,
        );
        Ok(Self {
            devmcp,
            state,
            preview_texture,
        })
    }

    /// Render the root UI for the demo.
    fn render_root(s: &mut DemoState, preview_texture: &TextureHandle, ui: &mut egui::Ui) {
        eguidev::container(ui, "basic.panel", |ui| {
            ui.heading("DevMCP basics");
            ui.label("Tagged widgets are available to MCP tools.");
            ui.separator();

            ui.horizontal(|ui| {
                ui.label("Name");
                ui.dev_text_edit("basic.name", &mut s.name);
            });

            ui.label("Notes");
            ui.dev_text_edit_multiline("basic.notes", &mut s.notes);

            ui.dev_checkbox("basic.enabled", &mut s.enabled, "Enabled");
            ui.dev_slider("basic.intensity", &mut s.intensity, 0.0..=100.0);
            ui.horizontal(|ui| {
                ui.label("Overlay probe");
                ui.dev_text_edit("overlay.fixture_probe.input", &mut s.overlay_probe_input);
            });

            if ui.dev_button("basic.submit", "Submit").clicked() {
                s.click_count += 1;
                s.status = format!(
                    "Saved {name} with intensity {intensity:.1} (click {count}).",
                    name = s.name,
                    intensity = s.intensity,
                    count = s.click_count
                );
            }
            ui.dev_label("basic.status", &s.status);
            Self::render_analysis_status(s, ui);

            ui.separator();
            ui.label("Painter-drawn board:");
            Self::render_board(ui);

            ui.separator();
            ui.label("Root Draggable Region:");
            let (rect, _) = ui.allocate_exact_size(egui::vec2(160.0, 48.0), egui::Sense::hover());
            let drag_rect = rect.translate(s.root_drag_offset);
            let response = ui.interact(
                drag_rect,
                egui::Id::unique("basic.drag.region"),
                egui::Sense::drag(),
            );
            if response.dragged() {
                s.root_drag_offset += response.drag_delta();
            }
            ui.painter()
                .rect_filled(drag_rect, 6.0, egui::Color32::from_rgb(128, 32, 96));
            ui.painter().text(
                drag_rect.center(),
                egui::Align2::CENTER_CENTER,
                "Drag me (root)",
                egui::FontId::proportional(16.0),
                egui::Color32::WHITE,
            );
            eguidev::track_response(
                "basic.drag",
                &response,
                eguidev::WidgetMeta {
                    role: WidgetRoleMeta::Plain(WidgetRole::Unknown),
                    label: Some("root drag region".to_string()),
                    rect: Some(drag_rect),
                    interact_rect: Some(drag_rect),
                    visible: true,
                    ..Default::default()
                },
            );
            ui.dev_label(
                "basic.drag.detail",
                format!(
                    "Root drag offset: {:.1}, {:.1}",
                    s.root_drag_offset.x, s.root_drag_offset.y
                ),
            );

            ui.dev_separator("basic.separator.primary");
            ui.horizontal(|ui| {
                if ui.dev_link("basic.link.docs", "Open docs").clicked() {
                    s.link_click_count += 1;
                    s.status = format!("Docs link clicked {} time(s).", s.link_click_count);
                }
                if ui
                    .dev_hyperlink_to(
                        "basic.link.reference",
                        "Reference",
                        "https://example.invalid/reference",
                    )
                    .clicked()
                {
                    s.link_click_count += 1;
                    s.status = format!("Reference link clicked {} time(s).", s.link_click_count);
                }
            });
            ui.horizontal(|ui| {
                ui.dev_label(
                    "basic.links.count",
                    format!("Link clicks: {}", s.link_click_count),
                );
                ui.dev_image("basic.preview.image", "Preview swatch", preview_texture);
                ui.dev_spinner("basic.spinner.loading");
            });
            let (sample_rect, sample_response) =
                ui.allocate_exact_size(egui::vec2(48.0, 24.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(sample_rect, 0.0, Color32::from_rgb(0x2f, 0x80, 0xed));
            eguidev::track_response(
                "basic.visual.sample_target",
                &sample_response,
                eguidev::WidgetMeta {
                    role: WidgetRoleMeta::Plain(WidgetRole::Image),
                    label: Some("Sample target".to_string()),
                    visible: true,
                    ..Default::default()
                }
                .with_data(json!({
                    "kind": "sample_target",
                    "color": "#2f80ed",
                })),
            );
            let (gutter_rect, _) =
                ui.allocate_exact_size(egui::vec2(16.0, 24.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(gutter_rect, 0.0, Color32::from_rgb(0xe5, 0x48, 0x4d));
            eguidev::publish_rect_meta(
                ui,
                "demo.gutter.error_marker",
                gutter_rect,
                eguidev::WidgetMeta {
                    role: WidgetRoleMeta::Plain(WidgetRole::Unknown),
                    label: Some("Error marker".to_string()),
                    visible: true,
                    ..Default::default()
                },
            );
            ui.horizontal(|ui| {
                let (painted_rect, _) =
                    ui.allocate_exact_size(egui::vec2(72.0, 36.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(painted_rect, 0.0, Color32::from_rgb(0x12, 0x25, 0x34));
                ui.painter().circle_filled(
                    painted_rect.left_center() + egui::vec2(18.0, 0.0),
                    10.0,
                    Color32::from_rgb(0xf2, 0xc9, 0x4c),
                );
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(
                        painted_rect.center() + egui::vec2(2.0, -12.0),
                        painted_rect.right_bottom() - egui::vec2(6.0, 6.0),
                    ),
                    2.0,
                    Color32::from_rgb(0x27, 0xae, 0x60),
                );
                eguidev::publish_rect_meta(
                    ui,
                    "basic.visual.painted_canvas",
                    painted_rect,
                    eguidev::WidgetMeta {
                        role: WidgetRoleMeta::Plain(WidgetRole::Image),
                        label: Some("Painted canvas".to_string()),
                        visible: true,
                        ..Default::default()
                    }
                    .with_data(json!({
                        "kind": "painted_canvas",
                    })),
                );

                let (flat_rect, _) =
                    ui.allocate_exact_size(egui::vec2(72.0, 36.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(flat_rect, 0.0, Color32::from_rgb(0x99, 0xa3, 0xad));
                eguidev::publish_rect_meta(
                    ui,
                    "basic.visual.flat_canvas",
                    flat_rect,
                    eguidev::WidgetMeta {
                        role: WidgetRoleMeta::Plain(WidgetRole::Image),
                        label: Some("Flat canvas".to_string()),
                        visible: true,
                        ..Default::default()
                    }
                    .with_data(json!({
                        "kind": "flat_canvas",
                    })),
                );
            });

            let _menu = ui.dev_menu_button("basic.menu.actions", "Actions", |ui| {
                if ui
                    .dev_button("basic.menu.actions.reset_status", "Reset status")
                    .clicked()
                {
                    s.menu_action_count += 1;
                    s.status = format!("Menu reset clicked {} time(s).", s.menu_action_count);
                    ui.close();
                }
                if ui
                    .dev_button("basic.menu.actions.mark_ready", "Mark ready")
                    .clicked()
                {
                    s.menu_action_count += 1;
                    s.status = format!("Menu ready clicked {} time(s).", s.menu_action_count);
                    ui.close();
                }
            });
            ui.dev_label(
                "basic.menu.count",
                format!("Menu actions: {}", s.menu_action_count),
            );

            let _advanced = ui.dev_collapsing(
                "basic.advanced",
                &mut s.advanced_open,
                "Advanced tools",
                |ui| {
                    ui.dev_label(
                        "basic.advanced.summary",
                        "This section is visible when expanded.",
                    );
                    if ui
                        .dev_button("basic.advanced.action", "Advanced action")
                        .clicked()
                    {
                        s.status = "Advanced action clicked.".to_string();
                    }
                },
            );

            let _input_debug = ui.dev_collapsing(
                "basic.input.debug",
                &mut s.input_debug_open,
                "Input diagnostics",
                |ui| {
                    ui.dev_label(
                        "basic.input.raw_scroll",
                        format!(
                            "Raw scroll: {:.1}, {:.1}",
                            s.last_raw_scroll.x, s.last_raw_scroll.y
                        ),
                    );
                    ui.dev_label(
                        "basic.input.smooth_scroll",
                        format!(
                            "Smooth scroll: {:.1}, {:.1}",
                            s.last_smooth_scroll.x, s.last_smooth_scroll.y
                        ),
                    );
                    ui.dev_label(
                        "basic.input.pointer",
                        format!(
                            "Pointer: {}",
                            s.last_pointer_pos
                                .map(|pos| format!("{:.1}, {:.1}", pos.x, pos.y))
                                .unwrap_or_else(|| "none".to_string())
                        ),
                    );
                    ui.dev_label(
                        "basic.input.scroll_events",
                        format!("Scroll events: {}", s.last_scroll_event_count),
                    );
                    ui.dev_label(
                        "basic.input.events",
                        format!("Input events: {}", s.last_event_count),
                    );
                    let key_event = s
                        .last_key_event
                        .map(|event| {
                            format!(
                                "Key: {:?} ({}) repeat={} mods: {}",
                                event.key,
                                if event.pressed { "pressed" } else { "released" },
                                event.repeat,
                                format_modifiers(event.modifiers)
                            )
                        })
                        .unwrap_or_else(|| "Key: none".to_string());
                    ui.dev_label("basic.input.key_event", key_event);
                    ui.dev_label(
                        "basic.input.modifiers",
                        format!("Modifiers: {}", format_modifiers(s.last_modifiers)),
                    );
                },
            );

            // A fixture starts the root area at its top, with no kinetic
            // scroll left over from an earlier script.
            if mem::take(&mut s.reset_root_scroll)
                && let Some(id) = s.root_scroll_id
            {
                ui.ctx().data_mut(|data| data.remove::<ScrollState>(id));
            }
            let root = egui::ScrollArea::vertical()
                .id_salt("basic.root_scroll")
                .scroll_bar_visibility(ScrollBarVisibility::AlwaysVisible)
                .dev_show(ui, "basic.root_scroll", |ui| {
                    ui.dev_separator("basic.separator.scroll");
                    ui.label("Scroll area");
                    ui.horizontal(|ui| {
                        if ui.dev_button("basic.scroll.jump_top", "Scroll to top").clicked() {
                            s.basic_scroll_state.jump_to(egui::Vec2::ZERO);
                        }
                        if ui.dev_button("basic.scroll.jump_down", "Jump down").clicked() {
                            s.basic_scroll_state.jump_to(egui::vec2(0.0, 300.0));
                        }
                        ui.dev_label(
                            "basic.scroll.offset",
                            format!("Scroll offset: {:.1}", s.basic_scroll_state.offset().y),
                        );
                    });
                    let _output = s.basic_scroll_state.show(
                        egui::ScrollArea::vertical()
                            .max_height(140.0)
                            .scroll_bar_visibility(ScrollBarVisibility::AlwaysVisible),
                        ui,
                        "basic.scroll",
                        |ui| {
                            for row in 0..50 {
                                ui.dev_label(format!("basic.scroll.row.{row}"), format!("Row {row}"));
                            }
                        },
                    );

                    ui.dev_separator("viewports.separator.primary");
                    ui.heading("Viewport playground");
                    ui.label("The secondary viewport stays open by default so viewport tooling is always live.");
                    ui.horizontal(|ui| {
                        if ui.dev_button("viewports.toggle", "Toggle secondary viewport").clicked() {
                            s.show_secondary = !s.show_secondary;
                            s.status = if s.show_secondary {
                                "Secondary viewport opened.".to_string()
                            } else {
                                "Secondary viewport hidden.".to_string()
                            };
                        }
                        ui.dev_label("viewports.open", format!("Secondary open: {}", s.show_secondary));
                    });
                    ui.dev_label("viewports.selected_row", format!("Selected row: {}", s.secondary_selected_row));
                    ui.dev_label(
                        "viewports.scroll.offset",
                        format!("Secondary scroll offset: {:.1}", s.secondary_scroll_state.offset().y),
                    );
                    ui.dev_label(
                        "viewports.drag.offset",
                        format!("Drag offset: {:.1}, {:.1}", s.secondary_drag_offset.x, s.secondary_drag_offset.y),
                    );
                });
            s.root_scroll_id = Some(root.id);
        });
    }

    /// Render the analysis status whose readiness only its data expresses.
    ///
    /// The label never changes while the pass runs, so a label or value ready
    /// cannot tell a half-loaded state from a finished one. Only the published
    /// data can.
    fn render_analysis_status(s: &DemoState, ui: &mut egui::Ui) {
        let response = ui.label("Analysis status");
        eguidev::track_response(
            "status.summary",
            &response,
            eguidev::WidgetMeta {
                role: WidgetRoleMeta::Plain(WidgetRole::Label),
                label: Some("Analysis status".to_string()),
                layout: Some(eguidev::capture_layout(ui, &response)),
                visible: true,
                ..Default::default()
            }
            .with_data(json!({
                "pass": if s.analysis_total == 0 { "idle" } else { "analysis" },
                "pass_meta": if s.analysis_total == 0 {
                    json!(null)
                } else {
                    json!({ "kind": "analysis" })
                },
                "analysed": s.analysed,
                "total": s.analysis_total,
                "complete": s.analysis_total > 0 && s.analysed >= s.analysis_total,
                "rgba": [28, 34, 44],
            })),
        );
    }

    /// Render a painter-drawn board as one canvas with nested squares.
    fn render_board(ui: &mut egui::Ui) {
        let cell = 28.0;
        let edge = BOARD_EDGE as f32 * cell;
        let (board_rect, _) = ui.allocate_exact_size(egui::vec2(edge, edge), egui::Sense::hover());
        ui.painter()
            .rect_filled(board_rect, 0.0, Color32::from_rgb(0x1c, 0x22, 0x2c));
        let _board = eguidev::publish_rect_container(
            ui,
            "board.canvas",
            board_rect,
            eguidev::WidgetMeta {
                role: WidgetRoleMeta::Plain(WidgetRole::Image),
                label: Some("Board canvas".to_string()),
                visible: true,
                ..Default::default()
            },
        );
        for row in 0..BOARD_EDGE {
            for col in 0..BOARD_EDGE {
                let min = board_rect.min + egui::vec2(col as f32 * cell, row as f32 * cell);
                let square = egui::Rect::from_min_size(min, egui::vec2(cell, cell));
                let dark = (row + col) % 2 == 1;
                let fill = if dark {
                    Color32::from_rgb(0x33, 0x44, 0x55)
                } else {
                    Color32::from_rgb(0x88, 0x99, 0xaa)
                };
                ui.painter().rect_filled(square.shrink(1.0), 0.0, fill);
                eguidev::publish_rect_meta(
                    ui,
                    format!("board.square.{row}{col}"),
                    square,
                    eguidev::WidgetMeta {
                        role: WidgetRoleMeta::Plain(WidgetRole::Image),
                        label: Some(format!("Square {row}{col}")),
                        visible: true,
                        ..Default::default()
                    },
                );
            }
        }
    }

    /// Render the viewport-filling scroll area used to exercise the layout
    /// gate.
    ///
    /// The scroll area fills the root viewport, so its rows carry the viewport
    /// clip rect and only the declared content extent can explain a scrolled
    /// row's position.
    fn render_layout_gate(s: &mut DemoState, ui: &mut egui::Ui) {
        let offenders = s.gate_offenders;
        let _output = s.gate_scroll_state.show(
            egui::ScrollArea::vertical()
                .id_salt("gate_scroll")
                .auto_shrink([false, false]),
            ui,
            "gate.scroll",
            |ui| {
                if offenders {
                    // Publish the intersecting pair at the top of the content
                    // so it is on screen at the origin
                    // offset.
                    let (overlap_rect, _) =
                        ui.allocate_exact_size(egui::vec2(120.0, 20.0), egui::Sense::hover());
                    Self::publish_gate_overlap(ui, overlap_rect);
                }
                for row in 0..GATE_ROW_COUNT {
                    ui.dev_label(format!("gate.row.{row}"), format!("Gate row {row}"));
                }
                // A painter-published marker inside the scroll content carries
                // no layout of its own and must inherit the
                // scroll clip region.
                let (marker_rect, _) =
                    ui.allocate_exact_size(egui::vec2(120.0, 20.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(marker_rect, 0.0, Color32::from_rgb(0x2f, 0x80, 0xed));
                eguidev::publish_rect_meta(
                    ui,
                    "gate.marker",
                    marker_rect,
                    eguidev::WidgetMeta {
                        role: WidgetRoleMeta::Plain(WidgetRole::Image),
                        label: Some("Gate marker".to_string()),
                        visible: true,
                        ..Default::default()
                    },
                );
                if offenders {
                    Self::publish_gate_offenders(ui, marker_rect);
                }
            },
        );
    }

    /// Publish two sibling rects that deliberately intersect on screen.
    fn publish_gate_overlap(ui: &egui::Ui, anchor: egui::Rect) {
        let first = egui::Rect::from_min_size(anchor.min, egui::vec2(40.0, 20.0));
        let second = first.translate(egui::vec2(20.0, 0.0));
        for (id, rect, fill) in [
            ("gate.overlap.a", first, Color32::from_rgb(0xe5, 0x48, 0x4d)),
            (
                "gate.overlap.b",
                second,
                Color32::from_rgb(0xf2, 0xc9, 0x4c),
            ),
        ] {
            ui.painter().rect_filled(rect, 0.0, fill);
            eguidev::publish_rect_meta(
                ui,
                id,
                rect,
                eguidev::WidgetMeta {
                    role: WidgetRoleMeta::Plain(WidgetRole::Unknown),
                    label: Some("Overlapping sibling".to_string()),
                    visible: true,
                    ..Default::default()
                },
            );
        }
    }

    /// Publish the two positions no ancestor can explain.
    ///
    /// One sits past the end of the declared content extent; the other sits off
    /// the axis the scroll area does not scroll. Both must still report.
    fn publish_gate_offenders(ui: &egui::Ui, anchor: egui::Rect) {
        let beyond = egui::Rect::from_min_size(
            anchor.min + egui::vec2(0.0, 4_000.0),
            egui::vec2(120.0, 20.0),
        );
        eguidev::publish_rect_meta(
            ui,
            "gate.beyond_extent",
            beyond,
            eguidev::WidgetMeta {
                role: WidgetRoleMeta::Plain(WidgetRole::Unknown),
                label: Some("Beyond the content extent".to_string()),
                visible: true,
                ..Default::default()
            },
        );
        let off_axis = egui::Rect::from_min_size(
            anchor.min + egui::vec2(4_000.0, 0.0),
            egui::vec2(120.0, 20.0),
        );
        eguidev::publish_rect_meta(
            ui,
            "gate.off_axis",
            off_axis,
            eguidev::WidgetMeta {
                role: WidgetRoleMeta::Plain(WidgetRole::Unknown),
                label: Some("Off the non-scrollable axis".to_string()),
                visible: true,
                ..Default::default()
            },
        );
    }

    /// Render the floating window that exercises the remaining widget roles.
    fn render_widget_surface_window(s: &mut DemoState, ui: &mut egui::Ui) {
        // The window widget itself is recorded after the body closes, so open
        // its container scope here to make the contents its descendants.
        let _window = eguidev::begin_container(ui, "basic.window.surface");
        eguidev::container(ui, "basic.window.surface.body", |ui| {
            ui.dev_label("basic.window.surface.label", "Floating window ready.");
            ui.dev_combo_box(
                "basic.choice",
                "Choice",
                &mut s.choice_index,
                &["Alpha", "Beta", "Gamma"],
            );
            // A second box of the same label in the same `Ui`. egui salts a
            // box built from its label with that text, so a box must take
            // the ID of the widget instead to keep a list of its own.
            ui.dev_combo_box(
                "basic.choice.second",
                "Choice",
                &mut s.second_choice_index,
                &["Alpha", "Beta", "Gamma"],
            );
            ui.horizontal(|ui| {
                ui.label("Drag values");
                ui.dev_drag_value_range("basic.drag.float", &mut s.drag_float, -10.0..=10.0);
                ui.dev_drag_value_i32_range("basic.drag.int", &mut s.drag_int, -5..=20);
            });
            ui.horizontal(|ui| {
                if ui
                    .dev_button_with(
                        "basic.toolbar.sync",
                        "Toolbar sync",
                        ButtonOptions {
                            selected: s.toolbar_selected,
                        },
                    )
                    .clicked()
                {
                    s.toolbar_selected = !s.toolbar_selected;
                    s.status = format!("Toolbar sync set to {}.", s.toolbar_selected);
                }
                ui.dev_toggle_value("basic.toggle", &mut s.feature_toggle, "Feature toggle");
                ui.dev_checkbox_with(
                    "basic.mixed",
                    &mut s.mixed_value,
                    "Mixed mode",
                    CheckboxOptions {
                        indeterminate: s.mixed_indeterminate,
                    },
                );
            });
            ui.horizontal(|ui| {
                ui.label("Password");
                ui.dev_text_edit_with(
                    "basic.password",
                    &mut s.password,
                    TextEditOptions {
                        multiline: false,
                        password: true,
                        omit_value: false,
                    },
                );
            });
            ui.horizontal(|ui| {
                ui.dev_radio_value("basic.mode.alpha", &mut s.mode, DemoMode::Alpha, "Alpha");
                ui.dev_radio_value("basic.mode.beta", &mut s.mode, DemoMode::Beta, "Beta");
            });
            ui.horizontal(|ui| {
                ui.dev_selectable_value("basic.select.0", &mut s.selected_item, 0, "Item 0");
                ui.dev_selectable_value("basic.select.1", &mut s.selected_item, 1, "Item 1");
                ui.dev_selectable_value("basic.select.2", &mut s.selected_item, 2, "Item 2");
            });
            ui.dev_progress_bar_with(
                "basic.progress.percent",
                s.intensity / 100.0,
                ProgressBarOptions {
                    text: None,
                    show_percentage: true,
                },
            );
            ui.dev_progress_bar_with(
                "basic.progress.detail",
                ((s.drag_float + 10.0) / 20.0).clamp(0.0, 1.0),
                ProgressBarOptions {
                    text: Some(format!("Drag {:.1}", s.drag_float)),
                    show_percentage: false,
                },
            );
            ui.horizontal(|ui| {
                ui.label("Accent");
                ui.dev_color_edit("basic.accent", &mut s.accent_color);
                ui.dev_label(
                    "basic.accent.value",
                    format!("Accent: {}", format_color(s.accent_color)),
                );
            });
        });
    }

    /// Render contents inside the secondary viewport.
    fn render_secondary(
        s: &mut DemoState,
        devmcp: &DevMcp,
        ui: &mut egui::Ui,
        class: egui::ViewportClass,
    ) {
        eguidev::frame_scope(devmcp, ui, "viewports.secondary.frame", |ui| {
            eguidev::name_viewport(ui.ctx(), "secondary");

            if ui.ctx().input(|i| i.viewport().close_requested()) {
                s.show_secondary = false;
            }

            let title = match class {
                egui::ViewportClass::EmbeddedWindow => "Secondary viewport (embedded)",
                _ => "Secondary viewport",
            };
            ui.heading(title);
            ui.horizontal(|ui| {
                ui.dev_text_edit("viewports.dismiss.input", &mut s.secondary_text);
                ui.dev_menu_button("viewports.dismiss.menu", "Actions", |ui| {
                    ui.dev_label("viewports.dismiss.menu.open", "Secondary menu");
                });
            });

            let _output = s.secondary_scroll_state.show(
                egui::ScrollArea::vertical()
                    .id_salt("secondary_scroll")
                    .max_height(240.0),
                ui,
                "viewports.scroll",
                |ui| {
                    for row in 0..25 {
                        let label = format!("Row {row}");
                        let response = ui.dev_button(format!("viewports.row.{row}"), label);
                        if response.clicked() {
                            s.secondary_selected_row = row;
                            s.status = format!("Secondary row {row} selected.");
                        }
                    }
                },
            );

            ui.separator();
            ui.dev_label(
                "viewports.selected_row.detail",
                format!("Selected row: {}", s.secondary_selected_row),
            );

            ui.separator();
            let (rect, _) = ui.allocate_exact_size(egui::vec2(160.0, 48.0), egui::Sense::hover());
            let drag_rect = rect.translate(s.secondary_drag_offset);
            let response = ui.interact(
                drag_rect,
                egui::Id::unique("secondary_drag_region"),
                egui::Sense::drag(),
            );
            if response.dragged() {
                s.secondary_drag_offset += response.drag_delta();
            }
            ui.painter()
                .rect_filled(drag_rect, 6.0, egui::Color32::from_rgb(32, 128, 96));
            ui.painter().text(
                drag_rect.center(),
                egui::Align2::CENTER_CENTER,
                "Drag me",
                egui::FontId::proportional(16.0),
                egui::Color32::WHITE,
            );
            eguidev::track_response(
                "viewports.drag",
                &response,
                eguidev::WidgetMeta {
                    role: WidgetRoleMeta::Plain(WidgetRole::Unknown),
                    label: Some("drag region".to_string()),
                    rect: Some(drag_rect),
                    interact_rect: Some(drag_rect),
                    visible: true,
                    ..Default::default()
                },
            );
            ui.dev_label(
                "viewports.drag.detail",
                format!(
                    "Drag offset: {:.1}, {:.1}",
                    s.secondary_drag_offset.x, s.secondary_drag_offset.y
                ),
            );

            ui.separator();
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(160.0, 28.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(rect, 4.0, egui::Color32::from_rgb(72, 91, 160));
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("Unwired: {}", s.secondary_unwired_value),
                egui::FontId::proportional(14.0),
                egui::Color32::WHITE,
            );
            eguidev::track_response(
                "viewports.unwired.value",
                &response,
                eguidev::WidgetMeta {
                    role: WidgetRoleMeta::Slider {
                        range: WidgetRange {
                            min: 0.0,
                            max: 10.0,
                        },
                    },
                    label: Some("unwired custom value".to_string()),
                    value: Some(WidgetValue::Int(s.secondary_unwired_value)),
                    visible: true,
                    ..Default::default()
                },
            );
        });
    }

    /// Render the optional secondary viewport from the root frame.
    fn show_secondary_viewport(s: &mut DemoState, devmcp: &DevMcp, ctx: &egui::Context) {
        if !s.show_secondary || ctx.viewport_id() != egui::ViewportId::ROOT {
            return;
        }
        let viewport_id = secondary_viewport_id();
        let builder = egui::ViewportBuilder::default()
            .with_title("DevMCP secondary viewport")
            .with_inner_size([480.0, 420.0]);
        ctx.show_viewport_immediate(viewport_id, builder, |ui, class| {
            Self::render_secondary(s, devmcp, ui, class);
        });
    }

    /// Render the smoke-test occluder viewport over the root window.
    fn show_occluder_viewport(s: &mut DemoState, devmcp: &DevMcp, ctx: &egui::Context) {
        if !s.show_occluder || ctx.viewport_id() != egui::ViewportId::ROOT {
            return;
        }

        let root_rect = root_window_rect(ctx);
        let viewport_id = occluder_viewport_id();
        let builder = egui::ViewportBuilder::default()
            .with_title("DevMCP occluder")
            .with_position(root_rect.min)
            .with_inner_size(root_rect.size())
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_active(false);
        ctx.show_viewport_immediate(viewport_id, builder, |ui, _class| {
            Self::render_occluder(s, devmcp, ui);
        });
    }

    /// Render contents inside the occluder viewport.
    fn render_occluder(s: &mut DemoState, devmcp: &DevMcp, ui: &mut egui::Ui) {
        eguidev::frame_scope(devmcp, ui, "viewports.occluder.frame", |ui| {
            let viewport_name = if s.duplicate_viewport_names {
                "secondary"
            } else {
                "occluder"
            };
            eguidev::name_viewport(ui.ctx(), viewport_name);

            if ui.ctx().input(|i| i.viewport().close_requested()) {
                s.show_occluder = s.force_occluder;
            }

            egui::Frame::central_panel(ui.style())
                .fill(Color32::from_rgb(16, 18, 20))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() * 0.4);
                        ui.heading("Occluder active");
                        ui.dev_label("viewports.occluder.status", "Occluder active");
                        if ui
                            .dev_button("viewports.occluder.dismiss", "Dismiss occluder")
                            .clicked()
                        {
                            s.show_occluder = s.force_occluder;
                        }
                    });
                });
        });
    }

    /// Capture per-frame input state for the demo diagnostics.
    fn record_frame_input(&self, ctx: &egui::Context) {
        let mut s = self.state.lock().expect("demo state lock");
        let (
            raw_scroll,
            smooth_scroll,
            pointer_pos,
            scroll_events,
            event_count,
            key_event,
            modifiers,
        ) = ctx.input(|i| {
            let scroll_events = i
                .events
                .iter()
                .filter(|event| matches!(event, egui::Event::MouseWheel { .. }))
                .count();
            let key_event = i.events.iter().rev().find_map(|event| {
                if let egui::Event::Key {
                    key,
                    pressed,
                    modifiers,
                    repeat,
                    ..
                } = event
                {
                    Some(KeyEventSnapshot {
                        key: *key,
                        pressed: *pressed,
                        modifiers: *modifiers,
                        repeat: *repeat,
                    })
                } else {
                    None
                }
            });
            let raw_scroll = i
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::MouseWheel { delta, .. } => Some(*delta),
                    _ => None,
                })
                .fold(egui::Vec2::ZERO, |sum, delta| sum + delta);
            (
                raw_scroll,
                i.smooth_scroll_delta(),
                i.pointer.interact_pos(),
                scroll_events,
                i.events.len(),
                key_event,
                i.modifiers,
            )
        });
        let saw_scroll_activity = scroll_events > 0
            || raw_scroll != egui::Vec2::ZERO
            || smooth_scroll != egui::Vec2::ZERO;
        if saw_scroll_activity {
            s.last_raw_scroll = raw_scroll;
            s.last_smooth_scroll = smooth_scroll;
            s.last_scroll_event_count = scroll_events.max(1);
        }
        s.last_pointer_pos = pointer_pos;
        s.last_event_count = event_count;
        if let Some(key_event) = key_event {
            s.last_key_event = Some(key_event);
        }
        s.last_modifiers = modifiers;
    }
}

impl App for DemoApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.record_frame_input(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let devmcp = self.devmcp.clone();
        let ctx = ui.ctx().clone();
        eguidev::frame_scope(&devmcp, ui, "root.frame", |ui| {
            let mut s = self.state.lock().expect("demo state lock");
            // Advance the staged analysis pass by one item per frame.
            if s.analysed < s.analysis_total {
                s.analysed += 1;
                ui.ctx().request_repaint();
            }
            if s.root_surface == RootSurface::LayoutGate {
                // No panel margin, so the scroll area fills the viewport and
                // its rows carry the viewport clip rect.
                egui::Frame::NONE.show(ui, |ui| Self::render_layout_gate(&mut s, ui));
                return;
            }
            if s.root_surface == RootSurface::Pointer {
                let DemoState {
                    pointer, status, ..
                } = &mut *s;
                egui::Frame::central_panel(ui.style()).show(ui, |ui| pointer.render(ui, status));
                return;
            }
            egui::Frame::central_panel(ui.style()).show(ui, |ui| {
                Self::render_root(&mut s, &self.preview_texture, ui);
            });
            let mut open = s.widget_window_open;
            if let Some(window) = egui::Window::new("Widget Surface Window")
                .id(egui::Id::unique("basic.window.surface"))
                .open(&mut open)
                .default_pos(egui::pos2(540.0, 24.0))
                .default_size(egui::vec2(220.0, 320.0))
                .show(&ctx, |ui| {
                    Self::render_widget_surface_window(&mut s, ui);
                })
            {
                eguidev::track_response(
                    "basic.window.surface",
                    &window.response,
                    eguidev::WidgetMeta {
                        role: WidgetRoleMeta::Plain(WidgetRole::Window),
                        label: Some("Widget Surface Window".to_string()),
                        visible: true,
                        ..Default::default()
                    },
                );
            }
            s.widget_window_open = open;
        });
        let mut s = self.state.lock().expect("demo state lock");
        Self::show_secondary_viewport(&mut s, &devmcp, &ctx);
        Self::show_occluder_viewport(&mut s, &devmcp, &ctx);
    }
}

/// Render modifiers for display in the debug UI.
fn format_modifiers(modifiers: egui::Modifiers) -> String {
    format!(
        "cmd={} mac_cmd={} ctrl={} shift={} alt={}",
        modifiers.command, modifiers.mac_cmd, modifiers.ctrl, modifiers.shift, modifiers.alt
    )
}

/// Return the best available root window rectangle in monitor points.
fn root_window_rect(ctx: &egui::Context) -> egui::Rect {
    ctx.input(|input| {
        input
            .raw
            .viewports
            .get(&egui::ViewportId::ROOT)
            .and_then(|info| info.outer_rect.or(info.inner_rect))
            .unwrap_or_else(|| {
                egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 900.0))
            })
    })
}

/// Format a color as the scripting-facing `#RRGGBBAA` string.
fn format_color(color: Color32) -> String {
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn fixture_call(name: &str) -> FixtureCall {
        let spec = demo_fixtures()
            .into_iter()
            .find(|fixture| fixture.name == name)
            .expect("demo fixture");
        FixtureCall {
            name: name.to_string(),
            params: spec
                .validate_params(BTreeMap::new())
                .expect("validated params"),
        }
    }

    fn fixture_call_with_params<I, V>(name: &str, params: I) -> FixtureCall
    where
        I: IntoIterator<Item = (&'static str, V)>,
        V: Into<eguidev::WidgetValue>,
    {
        let spec = demo_fixtures()
            .into_iter()
            .find(|fixture| fixture.name == name)
            .expect("demo fixture");
        let params = params
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.into()))
            .collect();
        FixtureCall {
            name: name.to_string(),
            params: spec.validate_params(params).expect("validated params"),
        }
    }

    #[test]
    fn overlay_reset_probe_fixture_is_idempotent_for_overlay_input() {
        let mut state = DemoState::new(false);

        state.overlay_probe_input = "first".to_string();
        state
            .apply_fixture(&fixture_call("basic.overlay_reset_probe"))
            .expect("apply fixture");
        assert!(state.overlay_probe_input.is_empty());

        state.overlay_probe_input = "second".to_string();
        state
            .apply_fixture(&fixture_call("basic.overlay_reset_probe"))
            .expect("apply fixture");
        assert!(state.overlay_probe_input.is_empty());
    }

    #[test]
    fn overlay_reset_probe_fixture_is_listed() {
        let fixtures = demo_fixtures();
        let fixture = fixtures
            .iter()
            .find(|fixture| fixture.name == "basic.overlay_reset_probe")
            .expect("overlay reset fixture");
        assert!(fixture.params.is_empty());
    }

    #[test]
    fn scrolled_fixture_accepts_offset_param_and_returns_dynamic_anchor() {
        let mut state = DemoState::new(false);
        let response = state
            .apply_fixture(&fixture_call_with_params(
                "basic.scrolled",
                [("offset", 180.0)],
            ))
            .expect("apply fixture");

        assert_eq!(state.status, "Fixture: scrolled");
        assert_eq!(
            response.values.get("offset"),
            Some(&eguidev::WidgetValue::Float(180.0))
        );
        assert_eq!(response.ready.len(), 1);
        assert_eq!(response.ready[0].widget_id, "basic.scroll");
    }

    #[test]
    fn viewport_fixture_keeps_secondary_viewport_available() {
        let mut state = DemoState::new(false);
        state.show_secondary = false;
        state.show_occluder = true;
        state.secondary_selected_row = 9;

        state
            .apply_fixture(&fixture_call("viewports.default"))
            .expect("apply fixture");

        assert!(state.show_secondary);
        assert!(!state.show_occluder);
        assert_eq!(state.secondary_selected_row, 0);
    }

    #[test]
    fn occluded_fixture_enables_occluder_viewport() {
        let mut state = DemoState::new(false);

        state
            .apply_fixture(&fixture_call("viewports.occluded"))
            .expect("apply fixture");

        assert!(state.show_occluder);
        assert_eq!(state.status, "Fixture: root viewport occluded");
    }

    #[test]
    fn duplicate_names_fixture_enables_fault_surface() {
        let mut state = DemoState::new(false);

        state
            .apply_fixture(&fixture_call("viewports.duplicate_names"))
            .expect("apply fixture");

        assert!(state.show_secondary);
        assert!(state.show_occluder);
        assert!(state.duplicate_viewport_names);
        assert_eq!(state.status, "Fixture: duplicate viewport names");
    }

    #[test]
    fn forced_occluder_survives_fixture_resets() {
        let mut state = DemoState::new(true);
        state.show_occluder = false;

        state
            .apply_fixture(&fixture_call("basic.default"))
            .expect("apply fixture");

        assert!(state.show_occluder);
    }
}
