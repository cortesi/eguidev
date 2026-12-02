--!strict

-- The page declaration of `edev gallery`.
--
-- A gallery script declares its pages and returns `gallery.pages({...})`. A
-- page is a fixture with its params, the actions that put the app into the
-- state to show, the target to capture, and the metadata that the viewer
-- groups and labels it by. Each page asserts what it captures: its marker must
-- be present, and its optional check must pass. Thus a page is also a test,
-- and `edev gallery --check` runs every page without a capture.
--
-- edev renders this module for each run with the sizes and exports of the
-- `[gallery]` config, and offers it to the script as `require("edev/gallery")`.
--
-- Every capture runs in an explicit statement. Capture order is the only order
-- that the runtime guarantees, and a table constructor does not promise one.

export type Size = {
    name: string,
    width: number,
    height: number,
}

-- An image that the run writes to a fixed path of the repository, besides the
-- gallery, such as a README screenshot.
export type Export = {
    page: string,
    size: string,
    frame: number,
}

export type Config = {
    sizes: { Size },
    index_size: string,
    thumbnail_edge: number,
    check: boolean,
    exports: { Export },
}

-- What a page captures. Without a target, the page captures the root viewport.
export type Target = {
    -- The name of a viewport, such as a second window.
    viewport: string?,
    -- A widget, cropped to its interaction rectangle.
    widget: string?,
}

-- Optional work that runs after the fixture and before the capture.
export type Step = (viewport: Viewport, size: Size) -> ()

export type Page = {
    -- Stable identity. It names the image files and the viewer anchor.
    id: string,
    -- Heading of the viewer. Pages of one group stay together, in script order.
    group: string,
    title: string,
    caption: string,
    -- Words for the filter of the viewer, such as "empty" or "error".
    tags: { string }?,
    -- Fixture that makes the state. A page without one must have a prepare
    -- step that makes it.
    fixture: string?,
    params: FixtureParams?,
    prepare: Step?,
    -- Widget that proves that the page rendered. It is asserted before capture.
    marker: string?,
    -- Assertions that run before the capture.
    check: Step?,
    target: Target?,
    -- Whether each size resizes the captured viewport. A page that shows a
    -- window of a fixed size sets it to false, and captures one shot at the
    -- window's own size, under the size name "native".
    resize: boolean?,
    -- The names of the sizes to capture. The default is each size of the
    -- config.
    sizes: { string }?,
    -- Scroll area that the capture walks in frames. Absent means one frame.
    scroll: string?,
    -- Widget that the capture scrolls into view for the last frame.
    anchor: string?,
    -- Layout analysis of each shot. A dense page can turn it off.
    layout: boolean?,
}

export type Shot = {
    size: string,
    width: number,
    height: number,
    actual_width: number,
    actual_height: number,
    scale: number,
    frame: number,
    frames: number,
    -- True when the frames skip content between the top and the bottom.
    sampled: boolean,
    offset: number,
    actual_offset: number,
    -- One reduced capture of the index size feeds the grid of the viewer.
    thumbnail: boolean,
    -- A PNG capture at native size for an export of the config.
    export: boolean,
    image: ImageRef,
    issues: { LayoutIssue },
}

export type Entry = {
    id: string,
    -- Why the page could not be captured. A capture run reports the page as
    -- failed, and keeps the other pages of its script.
    error: string?,
    group: string,
    title: string,
    caption: string,
    tags: { string },
    fixture: string,
    params: FixtureParams,
    shots: { Shot },
}

-- edev replaces the marked line with the `[gallery]` config of each run. The
-- value here keeps the template a valid module for the type checker.
local CONFIG: Config = { sizes = {}, index_size = "", thumbnail_edge = 640, check = true, exports = {} } --@edev-config

local gallery = {}

-- The sizes of the config, in order.
gallery.sizes = CONFIG.sizes

-- The name of the one shot of a page that does not resize its window.
local NATIVE = "native"

-- A long page samples its full height instead of its first screens.
local MAX_FRAMES = 4

-- One frame per 90 percent of a screen keeps a little overlap between frames.
local STEP_FRACTION = 0.9

type Framing = {
    offsets: { number },
    sampled: boolean,
}

local function framing(meta: ScrollAreaMeta?): Framing
    if meta == nil or meta.max_offset.y <= 1 then
        return { offsets = { 0 }, sampled = false }
    end
    local reach = meta.max_offset.y
    local screen = math.max(meta.viewport_size.y * STEP_FRACTION, 1)
    local needed = 1 + math.ceil(reach / screen)
    local count = math.min(MAX_FRAMES, needed)
    local offsets = {}
    for index = 1, count do
        -- The last frame always lands on `max_offset`, so the end of a page is
        -- never lost.
        table.insert(offsets, reach * (index - 1) / (count - 1))
    end
    return { offsets = offsets, sampled = needed > MAX_FRAMES }
end

local function scroll_meta(id: string?): ScrollAreaMeta?
    if id == nil then
        return nil
    end
    local state = eguidev.widget(id):state()
    if state == nil then
        return nil
    end
    return state.scroll_state
end

local function observed_offset(id: string?): number
    local meta = scroll_meta(id)
    return if meta == nil then 0 else meta.offset.y
end

local function target_viewport(page: Page): Viewport
    local target = page.target
    if target ~= nil and target.viewport ~= nil then
        return eguidev.wait_viewport({ name = target.viewport })
    end
    return eguidev.root
end

local function exported(page: Page, size: string, frame: number): boolean
    for _, export in CONFIG.exports do
        if export.page == page.id and export.size == size and export.frame == frame then
            return true
        end
    end
    return false
end

-- Capture at the observed pixel size, so no reduction runs and the largest
-- window stays as legible as the smallest.
local function native_edge(inner: Vec, scale: number): number
    return math.ceil(math.max(inner.x, inner.y) * scale)
end

local function screenshot(page: Page, viewport: Viewport, format: "jpeg" | "png", edge: number): ImageRef
    local target = page.target
    if target ~= nil and target.widget ~= nil then
        return eguidev.widget(target.widget):screenshot({ format = format, max_dimension = edge })
    end
    return viewport:screenshot({ format = format, max_dimension = edge })
end

local function issues_of(page: Page, viewport: Viewport): { LayoutIssue }
    if page.layout == false then
        return {}
    end
    local target = page.target
    if target ~= nil and target.widget ~= nil then
        return eguidev.widget(target.widget):layout_issues()
    end
    return viewport:layout_issues()
end

-- Put the page into its state at one size: resize, apply the fixture, run the
-- prepare step, and assert the marker and the check.
local function resize_to(viewport: Viewport, size: Size)
    viewport:resize({ inner_size = { x = size.width, y = size.height } })
    -- A fixture can be ready before the window manager applies a resize. Wait
    -- for the requested size before a prepare step clicks a widget.
    eguidev.wait(function()
        local settled = viewport:state()
        return settled ~= nil
            and math.abs(settled.inner_size.x - size.width) <= 1
            and math.abs(settled.inner_size.y - size.height) <= 1
    end, { timeout_ms = 15000 })
end

local function arrive(page: Page, size: Size, resize: boolean): Viewport
    local fixture = page.fixture
    local target = page.target
    local named = target ~= nil and target.viewport ~= nil
    if resize and not named then
        -- The root window exists before the fixture, so the fixture lays out
        -- its state at the new size.
        resize_to(eguidev.root, size)
    end
    if fixture ~= nil then
        eguidev.fixture(fixture, page.params)
    end
    -- A named viewport can open with the fixture, so it resizes after it.
    local viewport = target_viewport(page)
    if resize and named then
        resize_to(viewport, size)
    end
    -- Reapplying the same fixture keeps the identity of its ready marker. Wait
    -- until the state has reached the view before a prepare step acts on it.
    eguidev.wait_frames(2)
    local prepare = page.prepare
    if prepare ~= nil then
        prepare(viewport, size)
    end
    local marker = page.marker
    if marker ~= nil then
        eguidev.widget(marker):expect({ present = true })
    end
    local check = page.check
    if check ~= nil then
        check(viewport, size)
    end
    return viewport
end

-- Captures one page at one size and appends its shots.
local function capture_size(page: Page, size: Size, resize: boolean, shots: { Shot })
    local viewport = arrive(page, size, resize)
    if CONFIG.check then
        return
    end

    -- A window manager can clamp a resize, so record what the app reports.
    local state = viewport:state()
    assert(state ~= nil, page.id .. " has no viewport state")
    local inner = state.inner_size
    local scale = state.pixels_per_point
    local native = native_edge(inner, scale)

    local scroll = page.scroll
    local frames = framing(scroll_meta(scroll))
    local last = #frames.offsets
    for frame, offset in frames.offsets do
        if scroll ~= nil and frame > 1 then
            if frame == last then
                if page.anchor ~= nil then
                    eguidev.widget(page.anchor):scroll_into_view()
                else
                    eguidev.widget(scroll):scroll_to({ align = "bottom" })
                end
            else
                eguidev.widget(scroll):scroll_to({ offset = { x = 0, y = offset } })
            end
        end
        local image = screenshot(page, viewport, "jpeg", native)
        local issues = issues_of(page, viewport)
        table.insert(shots, {
            size = size.name,
            width = size.width,
            height = size.height,
            actual_width = inner.x,
            actual_height = inner.y,
            scale = scale,
            frame = frame,
            frames = last,
            sampled = frames.sampled,
            offset = offset,
            actual_offset = observed_offset(scroll),
            thumbnail = false,
            export = false,
            image = image,
            issues = issues,
        })
        if exported(page, size.name, frame) then
            local png = screenshot(page, viewport, "png", native)
            table.insert(shots, {
                size = size.name,
                width = size.width,
                height = size.height,
                actual_width = inner.x,
                actual_height = inner.y,
                scale = scale,
                frame = frame,
                frames = last,
                sampled = frames.sampled,
                offset = offset,
                actual_offset = observed_offset(scroll),
                thumbnail = false,
                export = true,
                image = png,
                issues = {},
            })
        end
    end

    if resize and size.name ~= CONFIG.index_size then
        return
    end
    -- One reduced capture feeds the index grid. A grid of native captures
    -- would decode gigabytes in the browser.
    if scroll ~= nil and last > 1 then
        eguidev.widget(scroll):scroll_to({ offset = { x = 0, y = 0 } })
    end
    table.insert(shots, {
        size = size.name,
        width = size.width,
        height = size.height,
        actual_width = inner.x,
        actual_height = inner.y,
        scale = scale,
        frame = 1,
        frames = 1,
        sampled = false,
        offset = 0,
        actual_offset = observed_offset(scroll),
        thumbnail = true,
        export = false,
        image = screenshot(page, viewport, "jpeg", math.min(CONFIG.thumbnail_edge, native)),
        issues = {},
    })
end

local function wanted(page: Page, size: Size): boolean
    local names = page.sizes
    if names == nil then
        return true
    end
    for _, name in names do
        if name == size.name then
            return true
        end
    end
    return false
end

local function message_of(err: any): string
    if type(err) == "table" and type(err.message) == "string" then
        return err.message
    end
    return tostring(err)
end

-- Captures one page at each of its sizes. In check mode an error fails the
-- script, as a smoke test fails. A capture run keeps going: the page reports
-- its error, and the other pages of the script still capture.
function gallery.page(page: Page): Entry
    local shots: { Shot } = {}
    local function capture_all()
        if page.resize == false then
            capture_size(page, { name = NATIVE, width = 0, height = 0 }, false, shots)
        else
            for _, size in CONFIG.sizes do
                if wanted(page, size) then
                    capture_size(page, size, true, shots)
                end
            end
        end
    end
    local failure: string? = nil
    if CONFIG.check then
        capture_all()
    else
        local ok, err = pcall(capture_all)
        if not ok then
            failure = message_of(err)
            shots = {}
        end
    end
    return {
        id = page.id,
        error = failure,
        group = page.group,
        title = page.title,
        caption = page.caption,
        tags = page.tags or {},
        fixture = page.fixture or "",
        params = page.params or {},
        shots = shots,
    }
end

-- Captures an ordered list of pages.
function gallery.pages(pages: { Page }): { Entry }
    local entries: { Entry } = {}
    for _, page in pages do
        table.insert(entries, gallery.page(page))
    end
    return entries
end

return gallery
