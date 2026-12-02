--!strict

-- The gallery of the demo app, and the test of `edev gallery` itself. `edev
-- smoke` runs these pages too, with their assertions and no capture.
local gallery = require("edev/gallery")

return gallery.pages({
    {
        id = "basic-default",
        group = "Basic",
        title = "Initial state",
        caption = "The demo form as it opens, waiting for input.",
        fixture = "basic.default",
        marker = "basic.status",
    },
    {
        id = "basic-empty",
        group = "Basic",
        title = "Empty form",
        caption = "Inputs cleared and the toggle off.",
        tags = { "empty" },
        fixture = "basic.empty",
        marker = "basic.status",
        check = function()
            eguidev.widget("basic.enabled"):expect({ value = false })
        end,
    },
    {
        id = "basic-scrolled",
        group = "Basic",
        title = "Scrolled list",
        caption = "The scroll area walked in frames from the top to the end.",
        tags = { "scroll" },
        fixture = "basic.default",
        marker = "basic.scroll",
        scroll = "basic.scroll",
        sizes = { "small" },
    },
    {
        id = "basic-preview",
        group = "Widgets",
        title = "Preview image",
        caption = "One widget, cropped to its rectangle, at the window's own size.",
        fixture = "basic.default",
        target = { widget = "basic.preview.image" },
        resize = false,
    },
    {
        id = "secondary-viewport",
        group = "Viewports",
        title = "Secondary viewport",
        caption = "A second native window, captured at its own size.",
        tags = { "viewport" },
        fixture = "viewports.default",
        target = { viewport = "secondary" },
        resize = false,
    },
})
