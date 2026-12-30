//! Sizes the user dragged: the window and the panes (sidebar, console editor, executed queries,
//! record panel). Kept over restarts and between tabs.
//!
//! A saved size never locks the app: the window reopens on a screen that exists with its title
//! bar in reach, and panes only shrink the space next to them down to `Pane::rest`.
use std::time::Duration;

use gpui::*;
use gpui_component::resizable::resize_handle;
use serde::{Deserialize, Serialize};

use crate::state;

const KEY_LAYOUT: &str = "rs:layout";
const KEY_WINDOW: &str = "rs:window";
const DEFAULT_WINDOW: Size<Pixels> = size(px(1360.), px(860.));
pub const MIN_WINDOW: Size<Pixels> = size(px(860.), px(520.));
/// Width the tabs keep next to the sidebar (the console toolbar fits).
pub const MIN_CONTENT: Pixels = px(600.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Sidebar,
    /// The console's SQL editor (the results get the rest).
    Editor,
    /// The console's executed queries.
    History,
    /// The record panel of a table.
    Record,
    /// The full value of the current cell, below a grid.
    Value,
}

impl Pane {
    pub fn min(self) -> Pixels {
        match self {
            Pane::Sidebar | Pane::History => px(180.),
            Pane::Editor | Pane::Value => px(80.),
            Pane::Record => px(240.),
        }
    }

    fn max(self) -> Pixels {
        if self == Pane::Sidebar { px(560.) } else { Pixels::MAX }
    }

    /// Space the other side of the divider always keeps.
    pub fn rest(self) -> Pixels {
        match self {
            Pane::Sidebar => MIN_CONTENT,
            Pane::Editor | Pane::Value => px(120.),
            Pane::History | Pane::Record => px(240.),
        }
    }

    fn default_size(self, window: &Window) -> Pixels {
        match self {
            Pane::Sidebar => px(260.),
            Pane::Editor => window.viewport_size().height * 0.4,
            Pane::History => px(300.),
            Pane::Record => px(360.),
            Pane::Value => px(170.),
        }
    }
}

/// Pane sizes (0 = default) and which panes are hidden.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Layout {
    sidebar: f32,
    editor: f32,
    history: f32,
    record: f32,
    value: f32,
    sidebar_hidden: bool,
    history_hidden: bool,
    value_shown: bool,
}

impl Layout {
    fn slot(&mut self, pane: Pane) -> &mut f32 {
        match pane {
            Pane::Sidebar => &mut self.sidebar,
            Pane::Editor => &mut self.editor,
            Pane::History => &mut self.history,
            Pane::Record => &mut self.record,
            Pane::Value => &mut self.value,
        }
    }

    /// The same panes shown, at their default sizes.
    fn without_sizes(self) -> Layout {
        Layout { sidebar_hidden: self.sidebar_hidden, history_hidden: self.history_hidden, value_shown: self.value_shown, ..Default::default() }
    }
}

#[derive(Default)]
struct LayoutState {
    layout: Layout,
    /// Pending write: dragging changes a size many times a second.
    save: Option<Task<()>>,
}
impl Global for LayoutState {}

pub fn init(cx: &mut App) {
    let read = |key: &str| state::ui_get(cx, key).and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    let saved = read(KEY_LAYOUT).or_else(|| {
        // older versions: the sidebar and the console kept their own sizes
        let (shell, console) = (read("rs:shell").unwrap_or_default(), read("rs:console").unwrap_or_default());
        Some(serde_json::json!({
            "sidebar": shell["sidebarWidth"].as_f64().unwrap_or(0.),
            "sidebarHidden": shell["sidebarHidden"].as_bool().unwrap_or(false),
            "editor": console["editorHeight"].as_f64().unwrap_or(0.),
            "historyHidden": console["historyHidden"].as_bool().unwrap_or(false),
        }))
    });
    let layout: Layout = saved.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    let layout = if state::settings(cx).remember_layout { layout } else { layout.without_sizes() };
    cx.set_global(LayoutState { layout, save: None });
}

fn get(cx: &App) -> Layout {
    cx.try_global::<LayoutState>().map(|s| s.layout).unwrap_or_default()
}

fn update(cx: &mut App, f: impl FnOnce(&mut Layout)) {
    let mut layout = get(cx);
    f(&mut layout);
    if layout == get(cx) {
        return;
    }
    let save = cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(400)).await;
        cx.update(|cx| save(cx));
    });
    cx.set_global(LayoutState { layout, save: Some(save) });
    cx.refresh_windows();
}

/// Writes a size that is still waiting for its delayed save (call before quitting).
pub fn save(cx: &mut App) {
    if cx.try_global::<LayoutState>().is_none_or(|s| s.save.is_none()) {
        return;
    }
    cx.global_mut::<LayoutState>().save = None;
    if let Ok(json) = serde_json::to_string(&get(cx)) {
        state::ui_set(cx, KEY_LAYOUT, json);
    }
}

pub fn size_of(pane: Pane, window: &Window, cx: &App) -> Pixels {
    let saved = *get(cx).slot(pane);
    if saved.is_finite() && saved > 0. { px(saved).min(pane.max()).max(pane.min()) } else { pane.default_size(window) }
}

/// Whether the space right of the sidebar is narrower than `need` (in `theme::u` units).
pub fn narrower_than(need: f32, window: &Window, cx: &App) -> bool {
    let sidebar = if visible(Pane::Sidebar, cx) { size_of(Pane::Sidebar, window, cx) } else { px(0.) };
    window.viewport_size().width - sidebar < crate::theme::u(need).to_pixels(window.rem_size())
}

pub fn visible(pane: Pane, cx: &App) -> bool {
    let l = get(cx);
    match pane {
        Pane::Sidebar => !l.sidebar_hidden,
        Pane::History => !l.history_hidden,
        Pane::Value => l.value_shown,
        Pane::Editor | Pane::Record => true,
    }
}

pub fn toggle(pane: Pane, cx: &mut App) {
    update(cx, |l| match pane {
        Pane::Sidebar => l.sidebar_hidden = !l.sidebar_hidden,
        Pane::History => l.history_hidden = !l.history_hidden,
        Pane::Value => l.value_shown = !l.value_shown,
        Pane::Editor | Pane::Record => {}
    });
}

/// Default sizes for the window and every pane.
pub fn reset(window: &mut Window, cx: &mut App) {
    update(cx, |l| *l = l.without_sizes());
    if !window.is_fullscreen() {
        let area = window.display(cx).map(|d| d.visible_bounds().size).unwrap_or(DEFAULT_WINDOW);
        window.resize(DEFAULT_WINDOW.min(&area));
    }
}

// ---- dragging ------------------------------------------------------------------------------

/// Drag payload of a divider.
#[derive(Clone)]
pub struct PaneDrag(Pane);

impl Render for PaneDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// The divider of `pane`: put it last in the element that starts at the divider (relative).
/// Double-click gives the pane its default size.
pub fn divider(pane: Pane) -> impl IntoElement {
    let (id, axis) = match pane {
        Pane::Sidebar => ("divide-sidebar", Axis::Horizontal),
        Pane::Editor => ("divide-editor", Axis::Vertical),
        Pane::History => ("divide-history", Axis::Horizontal),
        Pane::Record => ("divide-record", Axis::Horizontal),
        Pane::Value => ("divide-value", Axis::Vertical),
    };
    resize_handle(id, axis).on_drag(PaneDrag(pane), |d: &PaneDrag, _, _, cx| cx.new(|_| d.clone())).on_click(move |ev, _, cx| {
        if ev.click_count() == 2 {
            update(cx, |l| *l.slot(pane) = 0.);
        }
    })
}

/// `on_drag_move` listener for the element that holds `pane` and what is next to it.
pub fn drag_listener(pane: Pane) -> impl Fn(&DragMoveEvent<PaneDrag>, &mut Window, &mut App) {
    move |ev, _, cx| {
        if ev.drag(cx).0 != pane {
            return;
        }
        let (at, b) = (ev.event.position, ev.bounds);
        let (wanted, space) = match pane {
            Pane::Sidebar => (at.x - b.left(), b.size.width),
            Pane::Editor => (at.y - b.top(), b.size.height),
            Pane::History | Pane::Record => (b.right() - at.x, b.size.width),
            Pane::Value => (b.bottom() - at.y, b.size.height),
        };
        let size = wanted.min(pane.max()).min(space - pane.rest()).max(pane.min());
        update(cx, |l| *l.slot(pane) = f32::from(size).round());
    }
}

// ---- window --------------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct SavedWindow {
    state: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    /// The display the position is relative to ("" = saved by an older version: the primary).
    #[serde(default)]
    display: String,
}

/// Where the window opens: as it was, else centered at the default size.
pub fn restore_window(cx: &App) -> (WindowBounds, Option<DisplayId>) {
    let saved = state::ui_get(cx, KEY_WINDOW).and_then(|s| serde_json::from_str::<SavedWindow>(&s).ok()).filter(|_| state::settings(cx).remember_layout);
    let found = saved.as_ref().and_then(|s| cx.displays().into_iter().find(|d| d.uuid().is_ok_and(|u| u.to_string() == s.display)));
    let same_display = found.is_some() || saved.as_ref().is_some_and(|s| s.display.is_empty());
    let display = found.or_else(|| cx.primary_display());
    let id = display.as_ref().map(|d| d.id());
    let area = display.map(|d| d.visible_bounds()).filter(|a| a.size.width > px(0.) && a.size.height > px(0.));
    let area = area.unwrap_or(Bounds::new(Point::default(), DEFAULT_WINDOW));
    let fallback = Bounds::centered_at(area.center(), DEFAULT_WINDOW.min(&area.size));
    let Some(s) = saved else { return (WindowBounds::Windowed(fallback), id) };
    let bounds = fit_window(Bounds::new(point(px(s.x), px(s.y)), size(px(s.w), px(s.h))), area, same_display).unwrap_or(fallback);
    let bounds = match s.state.as_str() {
        "maximized" => WindowBounds::Maximized(bounds),
        "fullscreen" => WindowBounds::Fullscreen(bounds),
        _ => WindowBounds::Windowed(bounds),
    };
    (bounds, id)
}

/// Saved bounds made usable in `area` (a display without menu bar and dock): never larger than
/// it or smaller than the minimum, with enough of the title bar in reach to move the window.
/// Centered when it was on a display that is gone; `None` when the values make no sense.
fn fit_window(saved: Bounds<Pixels>, area: Bounds<Pixels>, same_display: bool) -> Option<Bounds<Pixels>> {
    /// Part of the title bar that stays on the display.
    const GRIP: Size<Pixels> = size(px(200.), px(44.));
    let values = [saved.origin.x, saved.origin.y, saved.size.width, saved.size.height];
    if values.iter().any(|v| !f32::from(*v).is_finite()) || saved.size.width < px(400.) || saved.size.height < px(300.) {
        return None;
    }
    let fitted = saved.size.max(&MIN_WINDOW).min(&area.size);
    if !same_display {
        return Some(Bounds::centered_at(area.center(), fitted));
    }
    let x = saved.origin.x.min(area.right() - GRIP.width).max(area.left() - fitted.width + GRIP.width);
    let y = saved.origin.y.min(area.bottom() - GRIP.height).max(area.top());
    Some(Bounds::new(point(x, y), fitted))
}

/// Saves where the window is (on the writer thread).
pub fn save_window(window: &Window, cx: &App) {
    let (state, b) = match window.window_bounds() {
        WindowBounds::Windowed(b) => ("windowed", b),
        WindowBounds::Maximized(b) => ("maximized", b),
        WindowBounds::Fullscreen(b) => ("fullscreen", b),
    };
    if b.size.width < px(400.) || b.size.height < px(300.) {
        return;
    }
    let display = window.display(cx).and_then(|d| d.uuid().ok()).map(|u| u.to_string()).unwrap_or_default();
    let saved = SavedWindow { state: state.into(), x: b.origin.x.into(), y: b.origin.y.into(), w: b.size.width.into(), h: b.size.height.into(), display };
    if let Ok(json) = serde_json::to_string(&saved) {
        state::ui_set(cx, KEY_WINDOW, json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn b(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn window_stays_usable() {
        let area = b(0., 25., 1500., 900.);
        let fit = |saved| fit_window(saved, area, true);
        // sensible bounds are kept, also partly off the display
        assert_eq!(fit(b(100., 80., 1200., 700.)), Some(b(100., 80., 1200., 700.)));
        assert_eq!(fit(b(-300., 80., 1200., 700.)), Some(b(-300., 80., 1200., 700.)));
        // larger than the display, or off it
        assert_eq!(fit(b(0., 25., 3000., 2000.)), Some(b(0., 25., 1500., 900.)));
        assert_eq!(fit(b(5000., 5000., 1200., 700.)), Some(b(1300., 881., 1200., 700.)));
        assert_eq!(fit(b(-5000., -5000., 1200., 700.)), Some(b(-1000., 25., 1200., 700.)));
        // too small for the app, or nonsense
        assert_eq!(fit(b(100., 80., 500., 400.)), Some(b(100., 80., 860., 520.)));
        assert_eq!(fit(b(100., 80., 10., 10.)), None);
        assert_eq!(fit(b(f32::NAN, 80., 1200., 700.)), None);
        // the display is gone
        assert_eq!(fit_window(b(-2000., 80., 1200., 700.), area, false), Some(b(150., 125., 1200., 700.)));
    }
}
