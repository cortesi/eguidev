-- A click at a position reaches the visible part of a covered widget, and a
-- drag can follow a path and hold its button.
eguidev.fixture("pointer.surface")

local row = eguidev.widget("pointer.row")
local status = eguidev.widget("pointer.status")
row:wait({ covered = true })

-- The card covers the center, so a click there fails before any input.
local ok, failure = pcall(function()
    row:click({ position = { x = 0.5, y = 0.5 } })
end)
assert(not ok, "a click under the card should fail")
local error = failure :: any
assert(error.code == "not_actionable", "a covered click is not actionable")
assert(error.details.reason == "covered", "a covered click names its reason")
status:expect({ label = "Fixture: pointer surface" })

-- The left edge of the row is uncovered.
row:click({ position = { x = 0.1, y = 0.5 } })
status:expect({ label = "Row clicked 1 time(s)." })

-- Two segments of four steps each, through a point above the straight line.
local pad = eguidev.widget("pointer.pad")
pad:drag_relative({ x = 0.9, y = 0.5 }, {
    from = { x = 0.1, y = 0.5 },
    via = { { x = 0.5, y = 0.1 } },
    steps = 4,
})
local path = (pad:state() :: WidgetState).data
assert(path.moves == 8, "each step should move in its own frame, got " .. tostring(path.moves))
assert(path.path > 250, "the path should detour through the via point, got " .. tostring(path.path))

-- A hold keeps the button down before the first move.
pad:drag_relative({ x = 0.5, y = 0.5 }, { from = { x = 0.1, y = 0.5 }, hold_ms = 300 })
local held = (pad:state() :: WidgetState).data
assert(held.held_ms >= 300, "the first move should follow the hold, got " .. tostring(held.held_ms))

-- The drop target opens only after a drag dwells on it.
local target = eguidev.widget("pointer.target")
pad:drag_to(target)
target:expect({ data = { pointer = "/opened", equals = false } })
pad:drag_to(target, { hold_end_ms = 500 })
target:expect({ data = { pointer = "/opened", equals = true } })

return { path = path, held_ms = held.held_ms }
