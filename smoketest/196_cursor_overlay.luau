-- The cursor overlay shows where input goes. Pacing waits for the glide of
-- the cursor, and screenshots leave the cursor out.
eguidev.fixture("pointer.surface")
eguidev.configure({ cursor = true, pace_ms = 150 })

local pad = eguidev.widget("pointer.pad")
local started = os.clock()
pad:hover()
local paced_ms = (os.clock() - started) * 1000
assert(paced_ms >= 150, "a paced hover should wait for the glide, took " .. tostring(paced_ms))

-- The cursor rests on the center of the pad, but a pixel sample reads the pad.
local center = pad:sample_pixels({ { x = 150, y = 60 } })
assert(center[1].hex == "#285a8cff", "the sample should leave out the cursor, got " .. center[1].hex)

-- Without pacing, the cursor moves with the input.
eguidev.configure({ pace_ms = 0 })
local row = eguidev.widget("pointer.row")
started = os.clock()
row:click({ position = { x = 0.1, y = 0.5 } })
local unpaced_ms = (os.clock() - started) * 1000
eguidev.widget("pointer.status"):expect({ label = "Row clicked 1 time(s)." })

return { paced_ms = paced_ms, unpaced_ms = unpaced_ms }
