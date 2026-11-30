# Automation architecture

Eguidev separates app instrumentation, in-process automation, and external process lifecycle.

## Layers and MCP ownership

1. `eguidev` records widget, viewport, fixture, diagnostic, and frame state. It also owns the one
   shared automation condition and domain-error model.
2. `eguidev_runtime` attaches to an instrumented app. It owns strict Luau evaluation, waits,
   actions, screenshots, dumps, and the app MCP server.
3. `edev` launches the app and owns process lifecycle, CLI sessions, smoke suites, recording, and
   failure collection.

The app MCP server lists `script_eval`, `script_api`, and launcher-only `app_close`. Agents must
not call `app_close`. Edev owns `stop` and `restart`. The Edev launcher MCP server lists exactly
`start`, `stop`, `restart`, and `status`. It never forwards app tools. Successful lifecycle
results include a descriptor with the launch id, the transport `unix`, and the direct app MCP
endpoint. A caller connects to that endpoint for scripting.

The endpoint is a Unix domain socket. Edev names a new socket path for each launch below
`.edev-instances/`, or below the temporary directory when the path would exceed the 104 bytes of
`sun_path` on macOS, and passes it in `EGUIDEV_MCP_ADDR`. The app binds the socket with mode 0600,
so that no other local user can drive `script_eval`. Edev removes the socket when the app ends, and
the cleanup of a stale instance removes the socket of its record.

The CLI performs that sequence internally through one app session: register the launcher, start
the process, connect to the returned app endpoint, run the command, and shut down with the original
error taking precedence over cleanup errors.

## Script installation and evaluation

The canonical declaration is `crates/eguidev_runtime/luau/eguidev.d.luau`. `edev docs` returns
its exact bytes, and `script_api` answers discovery queries over it: an overview, a path list, or
one source or symbol. Every submitted source is parsed and checked in strict mode before runtime
construction or app side effects.

The trusted private library in `eguidev.luau` receives seven hidden native capability tables in a
fixed order: query, action, wait, capture, fixture, diagnostic, and record. It freezes its local
kernel, constructs the public `eguidev` namespace, and returns that namespace as the one declared
source value. Tenant scripts cannot resolve the hidden registry names and have no filesystem or
network access. `require` resolves only the named modules that the caller supplies.

Parsing, checking, compilation, execution, and async host calls share one script deadline. A
script failure becomes a structured `ScriptEvalOutcome`, not an MCP protocol failure. Reachable
`ImageRef` values also become MCP image content blocks.

## References and snapshots

`eguidev.widget(id)` and `eguidev.viewport(id)` create immutable live references without reading
state. `eguidev.wait_viewport(filter)` waits for one semantic match and rejects absent or ambiguous
results. `Viewport:widget(id)` creates an exact reference that retains that viewport scope. Reads
resolve references against the latest coherent capture; `state()` returns `nil` for an absent
target.

Collections and returned records are frozen. Repeated construction of the same reference is
identity-stable within one evaluation. Widget snapshots carry `(viewport_id, id)`, the canonical
identity used by waits, dumps, diffs, observations, and errors.

## Conditions, fixtures, and actions

`WidgetCondition` and `ViewportCondition` are the shared readiness language. Widget waits accept a
condition or a strict Luau predicate. Absence is `{ present = false }`. Actionable readiness is
`{ actionable = true }`, which also requires the widget to be uncovered by another egui layer.
`Widget:expect(...)` extends the same condition with relations, hierarchy, text-fit, and paint
checks.

`WidgetState.covered` reports whether another egui layer sits over the widget's action point, such
as a floating card or a modal backdrop. Pointer admission and `{ actionable = true }` both require
`covered = false`. `scroll_into_view()`'s readiness poll does not, since scrolling cannot uncover a
widget under a fixed overlay.

Fixture registration stores precondition and ready `FixtureTargetSpec` values. A fixture without
preconditions is a baseline that is safe to invoke independently. A fixture with preconditions is
a transition whose caller must first establish the declared entry state. Rust validates params and
invokes the handler once, then returns values and any dynamic ready targets. The private Luau
library owns orchestration:

1. wait for every precondition;
2. invoke the raw native handler once;
3. unless `wait = false`, observe one fresh frame;
4. merge static and dynamic ready targets and wait for each condition;
5. return values and frozen observations.

High-level actions use the same private wait policy, re-resolve the live target immediately before
queuing input, and auto-settle by default. Raw `Viewport:input(...)` validates and queues one event
without a wait or settlement. This is the boundary for scripts that intentionally control the
frame transition themselves.

## Frame and input pipeline

`FrameGuard` installs an egui input/output plugin for each context. At each pass:

1. The input hook drains queued actions for that viewport and appends egui events.
2. egui processes the frame.
3. The output hook records identity diagnostics. After the last pass of a frame, it also records
   the time of the frame.
4. Frame completion fills a missing widget role or label from egui's AccessKit node. It captures
   widget and viewport snapshots, answers layer probes, and applies viewport commands. Then it
   paints the overlays and the optional cursor, and wakes waiters. While runtime keep-alive is on,
   it requests another repaint.

The context of an attached runtime keeps AccessKit enabled, so egui builds the nodes that step 4
reads. A screenshot sends one egui command with a callback, and egui answers the callback when it
paints the next frame. A capture fails at once if egui drops the callback unanswered. It also fails
at once if no frame arrives and AppKit reports the window minimized. When the integration shuts
down, the exit hook of the plugin releases the context and the commands still queued for it.

The plugin keeps a stack of the frames whose passes run, because an immediate child viewport runs
its frame inside a pass of its parent. A frame that requests a discard runs a second pass, and its
time covers both passes. A click at a position asks the next frame of its viewport, through a layer
probe, which egui layer claims that point.

The cursor overlay paints on a layer painter, so it adds no egui area. It takes no input, and it
changes neither `covered` nor `widgets_at`. A frame of a viewport with a pending screenshot leaves
the cursor out. A paced action starts a glide of the cursor that advances with the input time of
egui, and waits for the frame that ends it.

Settle requires input and viewport commands to drain, an action frame to be processed, a clean
capture, a fresh frame, and the optional app-idle provider to agree. Timeout details identify the
incomplete phases and whether the target viewport produced frames.

## Egui diagnostics and failure bundles

The runtime journals `id_clash` and `rect_changed_id` warnings from completed viewport output.
Each evaluation begins at the current journal tail. Viewport reads and clears dismiss only that
evaluation's entries. Before returning, evaluation waits for diagnostic completion on every
targeted viewport; an earlier script error remains primary if this barrier also fails.

Smoke runs fail on undismissed diagnostics by default. Failure bundles can include the structured
outcome, tree dumps, diagnostics, viewport screenshots, and captured app output. All collection
uses `script_eval`, so the CLI and MCP paths share one automation implementation.

## Managed shutdown

The app server exposes a private `app_close` tool. A registered `DevMcp::on_shutdown` handler can
publish an application-owned shutdown request without a UI frame. Without this handler, the tool
queues root-viewport closure through the UI-thread action queue and requests a repaint. The tool
confirms only that it accepted the request.

Edev keeps the launcher ownership channel open while it waits for the existing supervisor or
child-exit event. `[app].shutdown_grace_secs` sets one asynchronous deadline for both the close
request and process exit, and defaults to 30 seconds. Edev kills the managed process group only
when the app connection is unavailable, the close request fails, or the deadline expires. Launcher `stop` and `status`
identify graceful and forced results. One-shot commands fail when teardown is forced.

## Platform presentation

On macOS, a connected Edev session owns temporary background or foreground presentation. The
default background mode keeps covered windows rendering without changing ordinary direct app
launches. Child-viewport screenshot fallback uses native window capture and requires Screen
Recording permission. `eframe::Renderer::Glow` remains the recommended automation backend where
idle `wgpu` frame delivery stalls.
