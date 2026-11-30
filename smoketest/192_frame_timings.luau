eguidev.fixture("basic.default")

local root = eguidev.root
local before = root:state()
assert(before ~= nil, "root viewport should be present")

local timings = root:frame_timings(5)
assert(#timings.frames == 5, "frame_timings should return the requested frame count")

local previous = before.frame_count
for _, frame in timings.frames do
    assert(frame.frame > previous, "timed frames should follow the call in order")
    assert(frame.passes >= 1, "a timed frame should run at least one pass")
    assert(frame.pass_ms >= 0, "a pass time should not be negative")
    previous = frame.frame
end

local summary = timings.pass_ms
assert(summary.min <= summary.median, "the median should not be below the minimum")
assert(summary.median <= summary.p95, "the p95 should not be below the median")
assert(summary.p95 <= summary.max, "the maximum should not be below the p95")
assert(timings.interval_ms ~= nil, "consecutive frames should report an interval")

local ok, failure = pcall(function()
    root:frame_timings(0)
end)
assert(not ok, "a count of zero should fail")
assert((failure :: any).code == "invalid_argument", "a count of zero should be an invalid argument")

eguidev.log({ pass_ms = summary, interval_ms = timings.interval_ms })
