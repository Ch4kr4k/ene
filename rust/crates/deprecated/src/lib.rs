//! Retired ene code, kept for reference. The workspace excludes this crate
//! (`exclude` in `rust/Cargo.toml`), so nothing here is built, linted or
//! tested with ene. See README.md.

pub mod com;
pub mod compat_harness;
pub mod lane_completion;
pub mod lane_tracking;
pub mod provider_capabilities;
pub mod social;
pub mod x11;

/// What the model was told about the `X11` tool (its `ToolSpec` in
/// `tools/src/specs.rs`; it required `PermissionMode::DangerFullAccess`).
pub const X11_DESCRIPTION: &str = "Control the user's Linux desktop (X11) like a person: `windows` lists windows (id, title, class, geometry); `screen` gives screen size, mouse position and the active window; `screenshot` captures the screen, a `window` or a region (x, y, width, height) and shows it to you; `focus`, `close`, `move_resize` a window; `launch` a program (`command`, optionally `wait_for` its window title); `wait_window`; `type` text and `key` presses (xdotool names: \"ctrl+s\", \"Return\", \"alt+Tab\", several separated by spaces) into the focused window, or into `window` (refused when that window is hidden or can't get focus, so input never lands elsewhere); `click` (button 1 left, 3 right; count 2 = double), `move_mouse`, `drag` (x, y to to_x, to_y), `scroll` (direction, count) at screen coordinates, or relative to `window`'s top-left corner when `window` is given; `clipboard_get`, `clipboard_set`. `window` is an id or part of a title. Take a screenshot to check what happened before acting further. Cheaper than screenshots: `ocr` returns the text of a `window`/region (or `image` file) with screen boxes; the accessibility actions work on named controls of GTK/Qt/Electron apps: `ui_apps`, `ui_find` (app, name, role e.g. \"push button\"), `ui_tree` (app or element, depth), `ui_click`, `ui_read`, `ui_set_text` (element id from ui_find, text). Prefer the `Browser` tool for web pages.";

/// The `X11` tool's input schema. `execute_tool` in `tools/src/lib.rs` ran a
/// call as `x11::run(input).and_then(x11::render)`.
#[must_use]
pub fn x11_input_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "action": { "type": "string", "enum": ["windows", "screen", "screenshot", "focus", "type", "key", "click", "move_mouse", "drag", "scroll", "close", "move_resize", "launch", "wait_window", "clipboard_get", "clipboard_set", "ocr", "ui_apps", "ui_find", "ui_tree", "ui_click", "ui_read", "ui_set_text"] },
            "element": { "type": "string", "description": "Element id from ui_find/ui_tree" },
            "app": { "type": "string" },
            "name": { "type": "string" },
            "role": { "type": "string" },
            "depth": { "type": "integer", "minimum": 0 },
            "image": { "type": "string" },
            "window": { "type": "string" },
            "text": { "type": "string" },
            "keys": { "type": "string" },
            "x": { "type": "integer" },
            "y": { "type": "integer" },
            "to_x": { "type": "integer" },
            "to_y": { "type": "integer" },
            "width": { "type": "integer" },
            "height": { "type": "integer" },
            "button": { "type": "integer", "minimum": 1, "maximum": 9 },
            "count": { "type": "integer", "minimum": 1 },
            "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
            "command": { "type": "string" },
            "wait_for": { "type": "string" },
            "timeout": { "type": "integer", "minimum": 1 }
        },
        "required": ["action"],
        "additionalProperties": false
    })
}
