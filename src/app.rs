//! App shell: title bar (project switcher, breadcrumb), sidebar, tab bar (preview tabs, drag to
//! reorder, persistence per project), the active view, status bar, command palette, window
//! state. OWNER: shell agent.
use crate::actions::*;
use crate::assets::Lucide;
use crate::console_view::ConsoleView;
use crate::layout::{self, Pane};
use crate::result_view::ResultView;
use crate::palette::{CommandPalette, PaletteEvent, PaletteItem};
use crate::project_switcher::{ProjectSwitcher, SwitcherEvent};
use crate::shell_menu;
use crate::shell_dialogs::{confirm, ensure_connected, notify_error, prompt_text};
use crate::shell_widgets::{dot, icon_button, keycap};
use crate::shell_workspace::{self, WsEvent};
use crate::sidebar::{Sidebar, SidebarEvent};
use crate::state;
use crate::structure_view::StructureView;
use crate::table_view::TableView;
use crate::theme::{conn_color, u, ui};
use crate::views::ViewEvent;
use dbviewer_core::{Project, TableRef};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_component::popover::Popover;
use gpui_component::{Icon, IconName, TitleBar, WindowExt as _, h_flex, v_flex};
use serde::{Deserialize, Serialize};

const MAX_RECENT: usize = 20;

fn key_tabs(pid: &str) -> String {
    format!("rs:tabs:{pid}")
}
fn key_recent(pid: &str) -> String {
    format!("rs:recent:{pid}")
}

/// The single app view, reachable from global action handlers.
struct Shell(WeakEntity<DbApp>);
impl Global for Shell {}

pub fn init(cx: &mut App) {
    route::<OpenPalette>(cx, |this, w, cx| this.toggle_palette(w, cx));
    route::<NewConsole>(cx, |this, w, cx| this.new_console_for_active(w, cx));
    route::<NewConnection>(cx, |_, w, cx| crate::connection_dialog::open(None, w, cx));
    route::<ImportEnv>(cx, |this, w, cx| this.import_env(w, cx));
    route::<CloseTab>(cx, |this, w, cx| {
        if let Some(ix) = this.active {
            this.close_tab(ix, w, cx);
        }
    });
    route::<CloseAllTabs>(cx, |this, w, cx| this.close_many(0, CloseMany::All, w, cx));
    route::<NextTab>(cx, |this, w, cx| this.cycle_tab(1, w, cx));
    route::<PrevTab>(cx, |this, w, cx| this.cycle_tab(-1, w, cx));
    route::<SelectTab1>(cx, |this, w, cx| this.activate(0, w, cx));
    route::<SelectTab2>(cx, |this, w, cx| this.activate(1, w, cx));
    route::<SelectTab3>(cx, |this, w, cx| this.activate(2, w, cx));
    route::<SelectTab4>(cx, |this, w, cx| this.activate(3, w, cx));
    route::<SelectTab5>(cx, |this, w, cx| this.activate(4, w, cx));
    route::<SelectTab6>(cx, |this, w, cx| this.activate(5, w, cx));
    route::<SelectTab7>(cx, |this, w, cx| this.activate(6, w, cx));
    route::<SelectTab8>(cx, |this, w, cx| this.activate(7, w, cx));
    route::<SelectTab9>(cx, |this, w, cx| {
        let last = this.tabs.len().saturating_sub(1);
        this.activate(last, w, cx)
    });
    route::<ToggleSidebar>(cx, |_, _, cx| layout::toggle(Pane::Sidebar, cx));
    route::<FocusSidebar>(cx, |this, w, cx| {
        if !layout::visible(Pane::Sidebar, cx) {
            layout::toggle(Pane::Sidebar, cx);
        }
        this.sidebar.update(cx, |s, cx| s.focus(w, cx));
    });
    route::<OpenSettings>(cx, |_, w, cx| crate::settings_view::open_settings(w, cx));
    route::<OpenShortcuts>(cx, |_, w, cx| crate::settings_view::open_shortcuts(w, cx));
    route::<NewProject>(cx, |this, w, cx| this.new_project(w, cx));
}

/// Registers a global handler for `A` that runs `f` on the app view. Global handlers fire
/// regardless of which element has focus; the work is deferred until the window is free.
fn route<A: Action>(cx: &mut App, f: fn(&mut DbApp, &mut Window, &mut Context<DbApp>)) {
    cx.on_action(move |_: &A, cx: &mut App| {
        cx.defer(move |cx| {
            let Some(shell) = cx.try_global::<Shell>().and_then(|s| s.0.upgrade()) else { return };
            let Some(handle) = cx.active_window().or_else(|| cx.windows().first().copied()) else { return };
            handle
                .update(cx, |_, window, cx| {
                    if window.has_active_dialog(cx) {
                        return;
                    }
                    shell.update(cx, |this, cx| f(this, window, cx));
                })
                .ok();
        });
    });
}

/// "~/Library/Application Support/dbviewer" style label of the data dir.
pub fn data_dir_label(cx: &App) -> SharedString {
    let path = state::core(cx).data_dir().display().to_string();
    // component-wise: HOME=/Users/a must not turn /Users/ab/... into "~b/..."
    match std::env::var("HOME").ok().and_then(|home| std::path::Path::new(&path).strip_prefix(home).ok().map(|r| r.display().to_string())) {
        Some(rest) if rest.is_empty() => "~".into(),
        Some(rest) => format!("~/{rest}").into(),
        None => path.into(),
    }
}

// ------------------------------------------------------------------------------ tabs

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct TabSpec {
    id: String,
    /// "table" | "structure" | "console"
    kind: String,
    conn_id: String,
    schema: String,
    table: String,
    preview: bool,
    /// "result" tabs: the query (re-run on restore).
    #[serde(skip_serializing_if = "String::is_empty")]
    sql: String,
}

impl Default for TabSpec {
    fn default() -> Self {
        TabSpec { id: uuid::Uuid::new_v4().to_string(), kind: "table".into(), conn_id: String::new(), schema: String::new(), table: String::new(), preview: false, sql: String::new() }
    }
}

impl TabSpec {
    fn table_ref(&self) -> TableRef {
        TableRef { conn_id: self.conn_id.clone(), schema: self.schema.clone(), table: self.table.clone() }
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct SavedTabs {
    tabs: Vec<TabSpec>,
    active: String,
}

enum TabView {
    Table(Entity<TableView>),
    Structure(Entity<StructureView>),
    Console(Entity<ConsoleView>),
    Result(Entity<ResultView>),
}

impl TabView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            TabView::Table(v) => v.focus_handle(cx),
            TabView::Structure(v) => v.focus_handle(cx),
            TabView::Console(v) => v.focus_handle(cx),
            TabView::Result(v) => v.focus_handle(cx),
        }
    }
    fn element(&self) -> AnyElement {
        match self {
            TabView::Table(v) => v.clone().into_any_element(),
            TabView::Structure(v) => v.clone().into_any_element(),
            TabView::Console(v) => v.clone().into_any_element(),
            TabView::Result(v) => v.clone().into_any_element(),
        }
    }
    fn title(&self, cx: &App) -> SharedString {
        match self {
            TabView::Table(v) => v.read(cx).title(),
            TabView::Structure(v) => v.read(cx).title(),
            TabView::Console(v) => v.read(cx).title(),
            TabView::Result(v) => v.read(cx).title(),
        }
    }
    fn is_dirty(&self, cx: &App) -> bool {
        match self {
            TabView::Table(v) => v.read(cx).is_dirty(),
            TabView::Structure(v) => v.read(cx).is_dirty(),
            TabView::Console(v) => v.read(cx).is_dirty(),
            TabView::Result(v) => v.read(cx).is_dirty(),
        }
    }
    fn status_text(&self, cx: &App) -> Option<SharedString> {
        match self {
            TabView::Table(v) => v.read(cx).status_text(),
            TabView::Structure(v) => v.read(cx).status_text(),
            TabView::Console(v) => v.read(cx).status_text(),
            TabView::Result(v) => v.read(cx).status_text(),
        }
    }
}

struct Tab {
    spec: TabSpec,
    view: TabView,
    _sub: Subscription,
}

#[derive(Clone, Copy)]
enum CloseMany {
    Others,
    Right,
    All,
}

/// Drag payload for reordering tabs.
#[derive(Clone)]
struct DraggedTab {
    ix: usize,
    title: SharedString,
    icon: &'static str,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = ui(cx);
        h_flex()
            .h(u(32.))
            .px(u(14.))
            .gap(u(8.))
            .rounded(px(4.))
            .bg(c.bg)
            .border_1()
            .border_color(c.border)
            .shadow_md()
            .text_size(u(13.))
            .text_color(c.text)
            .child(Icon::new(Lucide(self.icon)).size(u(13.)).text_color(c.muted))
            .child(self.title.clone())
    }
}

fn tab_icon(kind: &str) -> &'static str {
    match kind {
        "structure" => "columns-3",
        "console" => "square-terminal",
        "result" => "rows-3",
        _ => "table",
    }
}

pub struct DbApp {
    sidebar: Entity<Sidebar>,
    tabs: Vec<Tab>,
    active: Option<usize>,
    /// Tab history (ids) for mouse back / forward across tabs, like a browser.
    tab_back: Vec<String>,
    tab_fwd: Vec<String>,
    project_id: String,
    restoring: bool,
    recent: Vec<TableRef>,
    palette: Option<(Entity<CommandPalette>, Subscription)>,
    switcher: Option<(Entity<ProjectSwitcher>, Subscription)>,
    /// Pending write of the window bounds.
    save_bounds: Option<Task<()>>,
    focus_handle: FocusHandle,
    tab_scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl DbApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.set_global(Shell(cx.entity().downgrade()));
        let sidebar = cx.new(|cx| Sidebar::new(window, cx));

        let ws = shell_workspace::ws(cx);
        let subs = vec![
            cx.subscribe_in(&sidebar, window, Self::on_sidebar_event),
            cx.subscribe_in(&ws, window, Self::on_ws_event),
            // saved while moving and resizing (with a delay): a crash keeps them too
            cx.observe_window_bounds(window, |this, window, cx| {
                this.save_bounds = Some(cx.spawn_in(window, async move |_, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                    cx.update(|window, cx| layout::save_window(window, cx)).ok();
                }));
            }),
            cx.observe_window_appearance(window, |_, _, cx| {
                if state::settings(cx).theme == "system" {
                    crate::theme::apply(cx);
                }
            }),
            cx.on_app_quit(|this, cx| {
                layout::save(cx);
                this.save_tabs(cx);
                state::flush_writes();
                async {}
            }),
        ];
        // Closing the last window quits the app after the window (and this view) is gone, so
        // the quit hook above may never run: save the bounds and tabs while the window exists.
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            layout::save_window(window, cx);
            layout::save(cx);
            weak.update(cx, |this, cx| this.save_tabs(cx)).ok();
            state::flush_writes();
            // staged edits would be gone: ask, and close from there
            let asked = weak.update(cx, |this, cx| this.dirty_tabs(cx).is_some()).unwrap_or(false);
            if asked {
                weak.update(cx, |this, cx| this.unless_dirty("Close and discard", window, cx, |window, _| window.remove_window())).ok();
            }
            !asked
        });

        let mut this = DbApp {
            sidebar,
            tabs: Vec::new(),
            active: None,
            tab_back: Vec::new(),
            tab_fwd: Vec::new(),
            project_id: String::new(),
            restoring: false,
            recent: Vec::new(),
            palette: None,
            switcher: None,
            save_bounds: None,
            focus_handle: cx.focus_handle(),
            tab_scroll: ScrollHandle::new(),
            _subs: subs,
        };
        if shell_workspace::ws(cx).read(cx).loaded {
            this.load_project(window, cx);
        }
        this.focus_handle.focus(window, cx);
        #[cfg(any(debug_assertions, feature = "screenshot"))]
        dbg_harness(cx.entity().downgrade(), window, cx); // DBG-HARNESS (dev builds only)
        this
    }

    // -------------------------------------------------------------- project / persistence

    fn on_ws_event(&mut self, _: &Entity<shell_workspace::Workspace>, ev: &WsEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            WsEvent::ProjectChanged => self.load_project(window, cx),
            WsEvent::Changed => {
                // Connections may have been deleted: close their tabs.
                let ws = shell_workspace::ws(cx);
                let gone: Vec<String> =
                    self.tabs.iter().map(|t| t.spec.conn_id.clone()).filter(|id| ws.read(cx).conn(id).is_none()).collect();
                if !gone.is_empty() && ws.read(cx).loaded {
                    self.close_where(|s| gone.contains(&s.conn_id), window, cx);
                }
                cx.notify();
            }
            WsEvent::StatusChanged(_) => cx.notify(),
            WsEvent::HistoryCleared(_) => {}
        }
    }

    fn load_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pid = shell_workspace::project_id(cx);
        if pid == self.project_id && !self.tabs.is_empty() {
            return;
        }
        // Tabs of the previous project were saved on every change; drop them.
        self.tabs.clear();
        self.active = None;
        self.tab_back.clear();
        self.tab_fwd.clear();
        self.project_id = pid.clone();
        self.restoring = true;
        cx.notify();
        let task = {
            let pid = pid.clone();
            state::call(cx, move |core| Ok((core.ui_state(&key_tabs(&pid))?, core.ui_state(&key_recent(&pid))?)))
        };
        cx.spawn_in(window, async move |this, cx| {
            let (tabs, recent) = task.await.unwrap_or_default();
            let saved: SavedTabs = tabs.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            let recent: Vec<TableRef> = recent.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            // Connect the connections the tabs need (silently; failures show in the views).
            let ws = cx.update(|_, cx| shell_workspace::ws(cx)).ok();
            if let Some(ws) = ws {
                let mut ids: Vec<String> = saved.tabs.iter().map(|t| t.conn_id.clone()).collect();
                ids.sort();
                ids.dedup();
                // start every connect first, then wait: one slow host doesn't serialize the rest
                let tasks: Vec<_> = ids
                    .into_iter()
                    .filter_map(|id| {
                        cx.update(|_, cx| {
                            ws.update(cx, |ws, cx| {
                                if ws.conn(&id).is_some() && !ws.is_connected(&id) { Some(ws.connect(&id, None, cx)) } else { None }
                            })
                        })
                        .ok()
                        .flatten()
                    })
                    .collect();
                for task in tasks {
                    let _ = task.await;
                }
            }
            this.update_in(cx, |this, window, cx| {
                if this.project_id != pid {
                    return;
                }
                this.restoring = false;
                this.recent = recent;
                let ws = shell_workspace::ws(cx);
                for spec in saved.tabs {
                    if ws.read(cx).conn(&spec.conn_id).is_none() || this.tabs.iter().any(|t| t.spec.id == spec.id) {
                        continue;
                    }
                    let tab = this.build_tab(spec, window, cx);
                    this.tabs.push(tab);
                }
                let active = this.tabs.iter().position(|t| t.spec.id == saved.active).or(if this.tabs.is_empty() { None } else { Some(0) });
                match active {
                    Some(ix) => this.activate(ix, window, cx),
                    None => this.sync_active(window, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn save_tabs(&self, cx: &App) {
        if self.restoring || self.project_id.is_empty() {
            return;
        }
        let saved = SavedTabs {
            tabs: self.tabs.iter().map(|t| t.spec.clone()).collect(),
            active: self.active.and_then(|ix| self.tabs.get(ix)).map(|t| t.spec.id.clone()).unwrap_or_default(),
        };
        if let Ok(json) = serde_json::to_string(&saved) {
            state::ui_set(cx, key_tabs(&self.project_id), json);
        }
    }

    fn push_recent(&mut self, t: &TableRef, cx: &App) {
        self.recent.retain(|r| r != t);
        self.recent.insert(0, t.clone());
        self.recent.truncate(MAX_RECENT);
        if let Ok(json) = serde_json::to_string(&self.recent) {
            state::ui_set(cx, key_recent(&self.project_id), json);
        }
    }

    // -------------------------------------------------------------- tabs

    fn build_tab(&mut self, spec: TabSpec, window: &mut Window, cx: &mut Context<Self>) -> Tab {
        let id = spec.id.clone();
        match spec.kind.as_str() {
            "structure" => {
                let view = cx.new(|cx| StructureView::new(spec.table_ref(), window, cx));
                let sub = cx.subscribe_in(&view, window, move |this, _, ev: &ViewEvent, window, cx| this.on_view_event(&id, ev, window, cx));
                Tab { spec, view: TabView::Structure(view), _sub: sub }
            }
            "result" => {
                let (conn, schema, sql) = (spec.conn_id.clone(), spec.schema.clone(), spec.sql.clone());
                let view = cx.new(|cx| ResultView::new(conn, schema, sql, None, window, cx));
                let sub = cx.subscribe_in(&view, window, move |this, _, ev: &ViewEvent, window, cx| this.on_view_event(&id, ev, window, cx));
                Tab { spec, view: TabView::Result(view), _sub: sub }
            }
            "console" => {
                let (tab_id, conn, schema) = (spec.id.clone(), spec.conn_id.clone(), spec.schema.clone());
                let view = cx.new(|cx| ConsoleView::with_id(tab_id, conn, schema, None, window, cx));
                let sub = cx.subscribe_in(&view, window, move |this, _, ev: &ViewEvent, window, cx| this.on_view_event(&id, ev, window, cx));
                Tab { spec, view: TabView::Console(view), _sub: sub }
            }
            _ => {
                let view = cx.new(|cx| TableView::new(spec.table_ref(), window, cx));
                let sub = cx.subscribe_in(&view, window, move |this, _, ev: &ViewEvent, window, cx| this.on_view_event(&id, ev, window, cx));
                Tab { spec, view: TabView::Table(view), _sub: sub }
            }
        }
    }

    fn on_view_event(&mut self, tab_id: &str, ev: &ViewEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            ViewEvent::TitleChanged => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.spec.id == tab_id)
                    && tab.spec.preview
                    && tab.view.is_dirty(cx)
                {
                    tab.spec.preview = false;
                    self.save_tabs(cx);
                }
                // the tab went to another table (foreign key, back / forward)
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.spec.id == tab_id)
                    && let TabView::Table(v) = &tab.view
                    && *v.read(cx).table_ref() != tab.spec.table_ref()
                {
                    let t = v.read(cx).table_ref().clone();
                    (tab.spec.conn_id, tab.spec.schema, tab.spec.table) = (t.conn_id, t.schema, t.table);
                    self.save_tabs(cx);
                    self.sync_active(window, cx);
                }
                // the console switched to another schema
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.spec.id == tab_id)
                    && let TabView::Console(v) = &tab.view
                    && v.read(cx).schema() != tab.spec.schema
                {
                    tab.spec.schema = v.read(cx).schema().to_string();
                    self.save_tabs(cx);
                }
                self.sync_title(window, cx);
                cx.notify();
            }
            ViewEvent::OpenTable(t) => self.open_table(t.clone(), false, true, window, cx),
            ViewEvent::OpenTableFiltered { table, where_clause, order_by } => {
                self.open_table_filtered(table.clone(), where_clause.clone(), order_by.clone(), window, cx)
            }
            ViewEvent::OpenResult { conn_id, schema, sql, result } => {
                // The same query already open in a tab: show the new rows there instead of a new tab.
                let existing = self.tabs.iter().position(|t| {
                    t.spec.kind == "result" && t.spec.conn_id == *conn_id && t.spec.schema == *schema && t.spec.sql.trim() == sql.trim()
                });
                let spec = match existing {
                    Some(ix) => self.tabs[ix].spec.clone(),
                    None => TabSpec { kind: "result".into(), conn_id: conn_id.clone(), schema: schema.clone(), sql: sql.clone(), ..Default::default() },
                };
                let id = spec.id.clone();
                let (c, s, q, r) = (conn_id.clone(), schema.clone(), sql.clone(), (**result).clone());
                let view = cx.new(|cx| ResultView::new(c, s, q, Some(r), window, cx));
                let sub = cx.subscribe_in(&view, window, move |this, _, ev: &ViewEvent, window, cx| this.on_view_event(&id, ev, window, cx));
                let tab = Tab { spec, view: TabView::Result(view), _sub: sub };
                let ix = match existing {
                    Some(ix) => {
                        self.tabs[ix] = tab;
                        ix
                    }
                    None => {
                        let ix = self.active.map(|a| a + 1).unwrap_or(self.tabs.len()).min(self.tabs.len());
                        self.tabs.insert(ix, tab);
                        ix
                    }
                };
                self.activate(ix, window, cx);
            }
            ViewEvent::OpenStructure(t) => self.open_structure(t.clone(), window, cx),
            ViewEvent::OpenConsole { conn_id, schema, sql } => self.open_console(conn_id.clone(), schema.clone(), sql.clone(), window, cx),
            ViewEvent::SchemaChanged { conn_id, schema } => {
                let (c, s) = (conn_id.clone(), schema.clone());
                self.sidebar.update(cx, |sb, cx| sb.reload_schema(&c, &s, cx));
            }
            ViewEvent::NavOut { forward } => self.nav_tab(*forward, window, cx),
        }
    }

    /// Opens a table in a (preview) tab, or activates its tab.
    pub fn open_table(&mut self, table: TableRef, preview: bool, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let conn = table.conn_id.clone();
        ensure_connected(&conn, window, cx, move |window, cx| {
            weak.update(cx, |this, cx| this.open_table_now(table, preview, focus, window, cx)).ok();
        });
    }

    /// FK navigation: shows `table` filtered by `where_clause` (reusing its tab when open).
    fn open_table_filtered(&mut self, table: TableRef, where_clause: String, order_by: String, window: &mut Window, cx: &mut Context<Self>) {
        self.push_recent(&table, cx);
        if let Some(ix) = self.tabs.iter().position(|t| t.spec.kind == "table" && t.spec.table_ref() == table) {
            if let TabView::Table(v) = &self.tabs[ix].view {
                let (t, w, o) = (table.clone(), where_clause, order_by);
                v.update(cx, |v, cx| v.navigate_query(t, w, o, window, cx));
            }
            self.tabs[ix].spec.preview = false;
            self.activate(ix, window, cx);
            return;
        }
        let spec = TabSpec { kind: "table".into(), conn_id: table.conn_id.clone(), schema: table.schema.clone(), table: table.table.clone(), ..Default::default() };
        let id = spec.id.clone();
        let view = cx.new(|cx| TableView::new_query(table, where_clause, order_by, window, cx));
        let sub = cx.subscribe_in(&view, window, move |this, _, ev: &ViewEvent, window, cx| this.on_view_event(&id, ev, window, cx));
        let ix = self.active.map(|a| a + 1).unwrap_or(self.tabs.len()).min(self.tabs.len());
        self.tabs.insert(ix, Tab { spec, view: TabView::Table(view), _sub: sub });
        self.activate(ix, window, cx);
    }

    fn open_table_now(&mut self, table: TableRef, preview: bool, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.push_recent(&table, cx);
        if let Some(ix) = self.tabs.iter().position(|t| t.spec.kind == "table" && t.spec.table_ref() == table) {
            if !preview {
                self.tabs[ix].spec.preview = false;
            }
            self.activate_with(ix, focus, window, cx);
            return;
        }
        let spec = TabSpec {
            kind: "table".into(),
            conn_id: table.conn_id.clone(),
            schema: table.schema.clone(),
            table: table.table.clone(),
            preview,
            ..Default::default()
        };
        let tab = self.build_tab(spec, window, cx);
        // Replace the current preview tab (unless it has unsaved edits).
        let preview_ix = self.tabs.iter().position(|t| t.spec.preview);
        let ix = match preview_ix {
            Some(pix) if preview && !self.tabs[pix].view.is_dirty(cx) => {
                self.tabs[pix] = tab;
                pix
            }
            _ => {
                let ix = self.active.map(|a| a + 1).unwrap_or(self.tabs.len()).min(self.tabs.len());
                self.tabs.insert(ix, tab);
                ix
            }
        };
        self.activate_with(ix, focus, window, cx);
    }

    pub fn open_structure(&mut self, table: TableRef, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let conn = table.conn_id.clone();
        ensure_connected(&conn, window, cx, move |window, cx| {
            weak.update(cx, |this, cx| {
                if let Some(ix) = this.tabs.iter().position(|t| t.spec.kind == "structure" && t.spec.table_ref() == table) {
                    this.activate(ix, window, cx);
                    return;
                }
                let spec = TabSpec {
                    kind: "structure".into(),
                    conn_id: table.conn_id.clone(),
                    schema: table.schema.clone(),
                    table: table.table.clone(),
                    ..Default::default()
                };
                let tab = this.build_tab(spec, window, cx);
                let ix = this.active.map(|a| a + 1).unwrap_or(this.tabs.len()).min(this.tabs.len());
                this.tabs.insert(ix, tab);
                this.activate(ix, window, cx);
            })
            .ok();
        });
    }

    pub fn open_console(&mut self, conn_id: String, schema: String, sql: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        ensure_connected(&conn_id.clone(), window, cx, move |window, cx| {
            weak.update(cx, |this, cx| {
                let spec = TabSpec { kind: "console".into(), conn_id: conn_id.clone(), schema: schema.clone(), ..Default::default() };
                let id = spec.id.clone();
                let tab_id = spec.id.clone();
                let view = cx.new(|cx| ConsoleView::with_id(tab_id, conn_id, schema, sql, window, cx));
                let sub = cx.subscribe_in(&view, window, move |this, _, ev: &ViewEvent, window, cx| this.on_view_event(&id, ev, window, cx));
                let ix = this.active.map(|a| a + 1).unwrap_or(this.tabs.len()).min(this.tabs.len());
                this.tabs.insert(ix, Tab { spec, view: TabView::Console(view), _sub: sub });
                this.activate(ix, window, cx);
            })
            .ok();
        });
    }

    /// ⌘T: a console for the active tab's connection (else the first connected one).
    fn new_console_for_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = shell_workspace::ws(cx);
        let from_tab = self.active.and_then(|ix| self.tabs.get(ix)).map(|t| (t.spec.conn_id.clone(), t.spec.schema.clone()));
        let target = from_tab.or_else(|| {
            let ws = ws.read(cx);
            ws.connections.iter().find(|c| ws.is_connected(&c.id)).or(ws.connections.first()).map(|c| (c.id.clone(), String::new()))
        });
        match target {
            Some((conn, schema)) => self.open_console(conn, schema, None, window, cx),
            None => notify_error(window, cx, "Add a connection first (⌘N)."),
        }
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_with(ix, true, window, cx);
    }

    fn activate_with(&mut self, ix: usize, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        // A new tab becomes current: the one we leave goes on the back stack.
        if let Some(prev) = self.active.and_then(|a| self.tabs.get(a)).map(|t| t.spec.id.clone())
            && prev != self.tabs[ix].spec.id
        {
            self.tab_back.retain(|id| *id != prev);
            self.tab_back.push(prev);
            self.tab_fwd.clear();
        }
        self.show_tab(ix, focus, window, cx);
    }

    /// Makes `ix` the active tab without touching the tab history.
    fn show_tab(&mut self, ix: usize, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.active = Some(ix);
        if focus || !self.sidebar.read(cx).focus_handle(cx).contains_focused(window, cx) {
            let handle = self.tabs[ix].view.focus_handle(cx);
            handle.focus(window, cx);
        }
        self.tab_scroll.scroll_to_item(ix);
        self.sync_active(window, cx);
        self.sync_nav(cx);
        self.save_tabs(cx);
        cx.notify();
    }

    /// Mouse back / forward past a view's own history: the previous / next tab in the tab history.
    fn nav_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.prune_nav();
        let (from, to) = if forward { (&mut self.tab_fwd, &mut self.tab_back) } else { (&mut self.tab_back, &mut self.tab_fwd) };
        let Some(id) = from.pop() else { return };
        let Some(ix) = self.tabs.iter().position(|t| t.spec.id == id) else { return };
        if let Some(cur) = self.active.and_then(|a| self.tabs.get(a)) {
            to.push(cur.spec.id.clone());
        }
        self.show_tab(ix, true, window, cx);
    }

    /// Drops closed tabs from the tab history.
    fn prune_nav(&mut self) {
        let tabs = &self.tabs;
        let active = self.active.and_then(|a| tabs.get(a)).map(|t| t.spec.id.as_str());
        for stack in [&mut self.tab_back, &mut self.tab_fwd] {
            stack.retain(|id| Some(id.as_str()) != active && tabs.iter().any(|t| t.spec.id == *id));
            stack.dedup();
        }
    }

    /// Tells the active table view whether back / forward can leave it for another tab.
    fn sync_nav(&mut self, cx: &mut Context<Self>) {
        self.prune_nav();
        let (back, fwd) = (!self.tab_back.is_empty(), !self.tab_fwd.is_empty());
        if let Some(TabView::Table(v)) = self.active.and_then(|a| self.tabs.get(a)).map(|t| &t.view) {
            v.update(cx, |v, cx| v.set_outer_nav(back, fwd, cx));
        }
    }

    fn sync_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let table = self.active.and_then(|ix| self.tabs.get(ix)).filter(|t| t.spec.kind != "console" && t.spec.kind != "result").map(|t| t.spec.table_ref());
        self.sidebar.update(cx, |s, cx| s.set_active(table, cx));
        self.sync_title(window, cx);
    }

    fn sync_title(&self, window: &mut Window, cx: &App) {
        let title = match self.active.and_then(|ix| self.tabs.get(ix)) {
            Some(t) => format!("{} — DB Viewer", t.view.title(cx)),
            None => "DB Viewer".into(),
        };
        window.set_window_title(&title);
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        if self.tabs[ix].view.is_dirty(cx) {
            let title = self.tabs[ix].view.title(cx);
            let id = self.tabs[ix].spec.id.clone();
            let weak = cx.entity().downgrade();
            confirm(window, cx, "Discard changes?", format!("“{title}” has unsaved changes."), "Close and discard", true, move |window, cx| {
                weak.update(cx, |this, cx| {
                    if let Some(ix) = this.tabs.iter().position(|t| t.spec.id == id) {
                        this.remove_tab(ix, window, cx);
                    }
                })
                .ok();
            });
            return;
        }
        self.remove_tab(ix, window, cx);
    }

    /// Names the tabs with staged edits (`None` = there are none).
    fn dirty_tabs(&self, cx: &App) -> Option<String> {
        let names: Vec<String> = self.tabs.iter().filter(|t| t.view.is_dirty(cx)).map(|t| format!("“{}”", t.view.title(cx))).collect();
        match names.len() {
            0 => None,
            1 => Some(format!("{} has unsaved changes.", names[0])),
            _ => Some(format!("{} have unsaved changes.", names.join(", "))),
        }
    }

    /// Does what drops all tabs; asks first when that loses staged edits.
    fn unless_dirty(&mut self, ok: &'static str, window: &mut Window, cx: &mut Context<Self>, then: impl Fn(&mut Window, &mut App) + 'static) {
        match self.dirty_tabs(cx) {
            // asked already (⌘Q twice)
            Some(_) if window.has_active_dialog(cx) => {}
            Some(text) => confirm(window, cx, "Discard changes?", text, ok, true, then),
            None => window.defer(cx, then),
        }
    }

    fn switch_project(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if id == self.project_id {
            return;
        }
        self.unless_dirty("Switch and discard", window, cx, move |_, cx| shell_workspace::ws(cx).update(cx, |ws, cx| ws.switch_project(&id, cx)));
    }

    fn remove_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let was_active = self.active == Some(ix);
        self.tabs.remove(ix);
        if self.tabs.is_empty() {
            self.active = None;
            self.focus_handle.focus(window, cx);
            self.sync_active(window, cx);
            self.save_tabs(cx);
            cx.notify();
        } else if was_active {
            let next = ix.min(self.tabs.len() - 1);
            self.activate(next, window, cx);
        } else {
            if let Some(a) = self.active
                && a > ix
            {
                self.active = Some(a - 1);
            }
            self.sync_nav(cx);
            self.save_tabs(cx);
            cx.notify();
        }
    }

    fn close_where(&mut self, pred: impl Fn(&TabSpec) -> bool, window: &mut Window, cx: &mut Context<Self>) {
        let active_id = self.active.and_then(|ix| self.tabs.get(ix)).map(|t| t.spec.id.clone());
        let active_ix = self.active;
        self.tabs.retain(|t| !pred(&t.spec));
        match active_id.and_then(|id| self.tabs.iter().position(|t| t.spec.id == id)) {
            Some(ix) => {
                self.active = Some(ix);
                self.save_tabs(cx);
                cx.notify();
            }
            None if self.tabs.is_empty() => {
                self.active = None;
                self.focus_handle.focus(window, cx);
                self.sync_active(window, cx);
                self.save_tabs(cx);
                cx.notify();
            }
            None => {
                let ix = active_ix.unwrap_or(0).min(self.tabs.len() - 1);
                self.activate(ix, window, cx);
            }
        }
    }

    fn close_many(&mut self, ix: usize, which: CloseMany, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| {
                let in_range = match which {
                    CloseMany::Others => *i != ix,
                    CloseMany::Right => *i > ix,
                    CloseMany::All => true,
                };
                in_range && !t.view.is_dirty(cx)
            })
            .map(|(_, t)| t.spec.id.clone())
            .collect();
        if !matches!(which, CloseMany::All) && self.active.is_some_and(|a| ids.contains(&self.tabs[a].spec.id)) {
            self.active = Some(ix);
        }
        self.close_where(|s| ids.contains(&s.id), window, cx);
    }

    fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from >= self.tabs.len() || from == to {
            return;
        }
        let active_id = self.active.and_then(|ix| self.tabs.get(ix)).map(|t| t.spec.id.clone());
        let tab = self.tabs.remove(from);
        let to = to.min(self.tabs.len());
        self.tabs.insert(to, tab);
        self.active = active_id.and_then(|id| self.tabs.iter().position(|t| t.spec.id == id));
        self.save_tabs(cx);
        cx.notify();
    }

    fn rename_console(&mut self, ix: usize, ai: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(TabView::Console(v)) = self.tabs.get(ix).map(|t| &t.view) {
            v.clone().update(cx, |v, cx| if ai { v.ai_rename(window, cx) } else { v.rename(window, cx) });
        }
    }

    fn pin_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(t) = self.tabs.get_mut(ix)
            && t.spec.preview
        {
            t.spec.preview = false;
            self.save_tabs(cx);
            cx.notify();
        }
    }

    fn cycle_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        let len = self.tabs.len() as isize;
        let cur = self.active.unwrap_or(0) as isize;
        self.activate((cur + delta).rem_euclid(len) as usize, window, cx);
    }

    // -------------------------------------------------------------- sidebar

    fn on_sidebar_event(&mut self, _: &Entity<Sidebar>, ev: &SidebarEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            SidebarEvent::OpenTable { table, preview, focus } => self.open_table(table.clone(), *preview, *focus, window, cx),
            SidebarEvent::OpenStructure(t) => self.open_structure(t.clone(), window, cx),
            SidebarEvent::OpenConsole { conn_id, schema, sql } => self.open_console(conn_id.clone(), schema.clone(), sql.clone(), window, cx),
            SidebarEvent::ConnectionRemoved(id) => {
                let id = id.clone();
                self.close_where(|s| s.conn_id == id, window, cx);
            }
        }
    }

    // -------------------------------------------------------------- projects

    fn new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        prompt_text(window, cx, "New project", "Project name", "", "Create", move |name, window, cx| {
            let weak = weak.clone();
            let name = name.trim().to_string();
            if name.is_empty() {
                return;
            }
            let task = state::call(cx, move |core| core.save_project(Project { name, ..Default::default() }));
            window
                .spawn(cx, async move |cx| {
                    let res = task.await;
                    cx.update(|window, cx| match res {
                        Ok(p) => {
                            shell_workspace::ws(cx).update(cx, |ws, cx| ws.reload_projects(cx));
                            weak.update(cx, |this, cx| this.switch_project(p.id, window, cx)).ok();
                        }
                        Err(e) => notify_error(window, cx, e.message),
                    })
                    .ok();
                })
                .detach();
        });
    }

    fn rename_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = shell_workspace::ws(cx).read(cx).project().cloned() else { return };
        let current = p.name.clone();
        prompt_text(window, cx, "Rename project", "Project name", current, "Rename", move |name, window, cx| {
            let name = name.trim().to_string();
            if name.is_empty() {
                return;
            }
            let mut p = p.clone();
            p.name = name;
            let task = state::call(cx, move |core| core.save_project(p));
            window
                .spawn(cx, async move |cx| {
                    let res = task.await;
                    cx.update(|window, cx| match res {
                        Ok(_) => shell_workspace::ws(cx).update(cx, |ws, cx| ws.reload_projects(cx)),
                        Err(e) => notify_error(window, cx, e.message),
                    })
                    .ok();
                })
                .detach();
        });
    }

    fn delete_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = shell_workspace::ws(cx);
        let Some(p) = ws.read(cx).project().cloned() else { return };
        if ws.read(cx).projects.len() <= 1 {
            notify_error(window, cx, "The last project cannot be deleted.");
            return;
        }
        let n = ws.read(cx).connections.len();
        confirm(
            window,
            cx,
            "Delete project",
            format!("Delete “{}” with its {n} connection{} and saved queries?", p.name, if n == 1 { "" } else { "s" }),
            "Delete",
            true,
            move |window, cx| {
                let id = p.id.clone();
                let pid = p.id.clone();
                let task = state::call(cx, move |core| core.delete_project(&id));
                window
                    .spawn(cx, async move |cx| {
                        let res = task.await;
                        cx.update(|window, cx| match res {
                            Ok(()) => {
                                // its saved tabs and recents are never read again (empty value = delete)
                                state::ui_set(cx, key_tabs(&pid), "");
                                state::ui_set(cx, key_recent(&pid), "");
                                shell_workspace::ws(cx).update(cx, |ws, cx| {
                                let next = ws.projects.iter().find(|x| x.id != ws.project_id).map(|x| x.id.clone()).unwrap_or_default();
                                ws.reload_projects(cx);
                                ws.switch_project(&next, cx);
                                })
                            }
                            Err(e) => notify_error(window, cx, e.message),
                        })
                        .ok();
                    })
                    .detach();
            },
        );
    }

    fn import_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Import".into()) });
        let core = state::core(cx);
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let res = cx.background_spawn(async move { state::guard(|| core.import_env_file(&path)).unwrap_or_else(Err) }).await;
            cx.update(|window, cx| match res {
                Ok(r) => crate::connection_dialog::open(Some(r.config), window, cx),
                Err(e) => notify_error(window, cx, e.message),
            })
            .ok();
        })
        .detach();
    }

    // -------------------------------------------------------------- palette

    fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.dismiss_palette(window, cx);
            return;
        }
        let recent = self.recent.clone();
        let view = cx.new(|cx| CommandPalette::new(recent, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &PaletteEvent, window, cx| match ev {
            PaletteEvent::Confirm { item, secondary } => {
                let (item, secondary) = (item.clone(), *secondary);
                this.dismiss_palette(window, cx);
                this.on_palette_pick(item, secondary, window, cx);
            }
            PaletteEvent::Dismiss => this.dismiss_palette(window, cx),
        });
        self.palette = Some((view, sub));
        cx.notify();
    }

    fn dismiss_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_some() {
            self.focus_main(window, cx);
            cx.notify();
        }
    }

    fn focus_main(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active.and_then(|ix| self.tabs.get(ix)) {
            Some(tab) => tab.view.focus_handle(cx).focus(window, cx),
            None => self.focus_handle.focus(window, cx),
        }
    }

    // -------------------------------------------------------------- project switcher

    fn open_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.switcher.is_some() {
            return;
        }
        let view = cx.new(|cx| ProjectSwitcher::new(window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &SwitcherEvent, window, cx| {
            this.close_switcher(cx);
            // A dialog gives focus back to what had it when it opened, so not to the switcher's input.
            if matches!(ev, SwitcherEvent::New | SwitcherEvent::Rename | SwitcherEvent::Delete) {
                this.focus_main(window, cx);
            }
            match ev {
                SwitcherEvent::Switch(id) => this.switch_project(id.clone(), window, cx),
                SwitcherEvent::New => this.new_project(window, cx),
                SwitcherEvent::Rename => this.rename_project(window, cx),
                SwitcherEvent::Delete => this.delete_project(window, cx),
                SwitcherEvent::Dismiss => {}
            }
        });
        self.switcher = Some((view, sub));
        cx.notify();
    }

    // The popover gives focus back to where it was when it opened.
    fn close_switcher(&mut self, cx: &mut Context<Self>) {
        if self.switcher.take().is_some() {
            cx.notify();
        }
    }

    fn on_palette_pick(&mut self, item: PaletteItem, secondary: bool, window: &mut Window, cx: &mut Context<Self>) {
        match item {
            PaletteItem::Table { table } => {
                if secondary {
                    self.open_structure(table, window, cx)
                } else {
                    self.open_table(table, false, true, window, cx)
                }
            }
            PaletteItem::Connection(id) => {
                if !layout::visible(Pane::Sidebar, cx) {
                    layout::toggle(Pane::Sidebar, cx);
                }
                self.sidebar.update(cx, |s, cx| s.reveal_connection(&id, window, cx));
            }
            PaletteItem::Saved(id) => {
                let ws = shell_workspace::ws(cx);
                let q = ws.read(cx).saved.iter().find(|s| s.id == id).cloned();
                if let Some(q) = q {
                    let conn = if ws.read(cx).conn(&q.conn_id).is_some() {
                        Some(q.conn_id.clone())
                    } else {
                        self.active.and_then(|ix| self.tabs.get(ix)).map(|t| t.spec.conn_id.clone()).or_else(|| ws.read(cx).connections.first().map(|c| c.id.clone()))
                    };
                    if let Some(conn) = conn {
                        self.open_console(conn, String::new(), Some(q.sql), window, cx);
                    }
                }
            }
            PaletteItem::Project(id) => self.switch_project(id, window, cx),
            PaletteItem::Action(id) => crate::palette::run_action(id, window, cx),
        }
    }

    // -------------------------------------------------------------- render

    fn render_title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = ui(cx);
        let ws = shell_workspace::ws(cx);
        let ws_r = ws.read(cx);
        let project_name = ws_r.project_name();
        let weak = cx.entity().downgrade();

        // Breadcrumb of the active tab.
        let crumbs: Vec<SharedString> = match self.active.and_then(|ix| self.tabs.get(ix)) {
            Some(t) => {
                let conn = ws_r.conn(&t.spec.conn_id).map(|c| c.name.clone()).unwrap_or_default();
                let mut v: Vec<SharedString> = vec![conn.into()];
                let schema = if t.spec.schema.is_empty() {
                    ws_r.statuses.get(&t.spec.conn_id).map(|s| s.default_schema.clone()).unwrap_or_default()
                } else {
                    t.spec.schema.clone()
                };
                if !schema.is_empty() && schema != "main" {
                    v.push(schema.into());
                }
                v.push(t.view.title(cx));
                v
            }
            None => Vec::new(),
        };
        let crumb_color = self.active.and_then(|ix| self.tabs.get(ix)).and_then(|t| ws_r.conn(&t.spec.conn_id)).and_then(|c| conn_color(c.color));
        let n = crumbs.len();

        let switcher = self.switcher.as_ref().map(|(v, _)| v.clone());
        let project_button = Popover::new("project-switcher")
            .anchor(Anchor::TopLeft)
            .trigger(Button::new("project-switcher-button").label(project_name).ghost().h(u(28.)).dropdown_caret(true))
            .open(switcher.is_some())
            .when_some(switcher.as_ref(), |el, v| el.track_focus(&v.read(cx).input_focus(cx)))
            .on_open_change(move |open, window, cx| {
                let open = *open;
                weak.update(cx, |this, cx| if open { this.open_switcher(window, cx) } else { this.close_switcher(cx) }).ok();
            })
            .p_0()
            .rounded(px(10.))
            .bg(c.popover)
            .border_color(c.border)
            .content(move |_, _, _| match &switcher {
                Some(v) => v.clone().into_any_element(),
                None => div().into_any_element(),
            });

        let action_button = |id: &'static str, icon: Icon, tooltip: &'static str, action: Box<dyn Action>| {
            icon_button(id, icon).tooltip(tooltip).on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
        };

        TitleBar::new()
            .h(u(44.))
            .bg(c.title_bar)
            .border_color(c.border)
            .child(
                h_flex()
                    .gap(u(4.))
                    .min_w_0()
                    // the bar itself never shrinks: leave room for the window buttons and the right side
                    .max_w(window.viewport_size().width - px(90.) - u(230.).to_pixels(window.rem_size()))
                    .child(
                        icon_button("toggle-sidebar", Icon::new(if layout::visible(Pane::Sidebar, cx) { IconName::PanelLeftClose } else { IconName::PanelLeftOpen }))
                            .tooltip("Toggle sidebar (⌘B)")
                            .on_click(cx.listener(|_, _, _, cx| layout::toggle(Pane::Sidebar, cx))),
                    )
                    .child(project_button)
                    .when(n > 0, |el| el.child(div().px(u(2.)).text_size(u(14.)).text_color(c.placeholder).child("/")))
                    .when_some(crumb_color, |el, color| el.child(dot(color, 7.)))
                    .children(crumbs.into_iter().enumerate().map(|(i, s)| {
                        h_flex()
                            .gap(u(6.))
                            .min_w_0()
                            .when(i > 0, |el| el.child(Icon::new(IconName::ChevronRight).size(u(12.)).text_color(c.placeholder)))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(u(14.))
                                    .text_color(if i + 1 == n { c.text } else { c.muted })
                                    .child(s),
                            )
                    })),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap(u(4.))
                    .pr(u(10.))
                    .child(
                        h_flex()
                            .id("palette-trigger")
                            .h(u(28.))
                            .px(u(10.))
                            .gap(u(8.))
                            .mr(u(6.))
                            .rounded(px(4.))
                            .border_1()
                            .border_color(c.border)
                            .bg(c.bg)
                            .cursor_pointer()
                            .text_size(u(13.))
                            .text_color(c.placeholder)
                            .hover(|s| s.border_color(c.selected))
                            .child(Icon::new(IconName::Search).size(u(13.)))
                            .child("Go to…")
                            .child(div().pl(u(12.)).text_size(u(12.)).child("⌘K"))
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenPalette), cx)),
                    )
                    .child(action_button("tb-console", Icon::new(IconName::SquareTerminal), "New console (⌘T)", Box::new(NewConsole)))
                    .child(action_button("tb-settings", Icon::new(IconName::Settings), "Settings (⌘,)", Box::new(OpenSettings))),
            )
    }

    fn render_tab(&self, ix: usize, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        let c = ui(cx);
        let active = self.active == Some(ix);
        let title = tab.view.title(cx);
        let dirty = tab.view.is_dirty(cx);
        let icon = tab_icon(&tab.spec.kind);
        let color = shell_workspace::ws(cx).read(cx).conn(&tab.spec.conn_id).and_then(|c| conn_color(c.color));
        let weak = cx.entity().downgrade();
        let group: SharedString = format!("tab-{ix}").into();
        let preview = tab.spec.preview;
        let console = matches!(tab.view, TabView::Console(_));
        // there is SQL to name the console after
        let has_sql = matches!(&tab.view, TabView::Console(v) if !v.read(cx).name_source(cx).trim().is_empty());

        let close = div()
            .id(("tab-close", ix))
            .flex_none()
            .size(u(20.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .hover(|s| s.bg(c.selected))
            .map(|el| {
                if dirty {
                    el.child(div().size(u(8.)).rounded_full().bg(c.muted).group_hover(group.clone(), |s| s.invisible()))
                        .child(
                            div()
                                .absolute()
                                .invisible()
                                .group_hover(group.clone(), |s| s.visible())
                                .child(Icon::new(IconName::Close).size(u(14.)).text_color(c.muted)),
                        )
                        .relative()
                } else {
                    el.when(!active, |el| el.invisible().group_hover(group.clone(), |s| s.visible()))
                        .child(Icon::new(IconName::Close).size(u(14.)).text_color(c.muted))
                }
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.close_tab(ix, window, cx);
            }));

        h_flex()
            .id(("tab", ix))
            .group(group)
            .relative()
            .h_full()
            .flex_none()
            .pl(u(16.))
            .pr(u(8.))
            .gap(u(8.))
            .border_r_1()
            .border_color(c.border)
            .text_size(u(14.))
            .map(|el| if active { el.bg(c.bg).text_color(c.text) } else { el.border_b_1().text_color(c.muted).hover(|s| s.text_color(c.text)) })
            .when_some(color, |el, color| {
                el.child(div().absolute().top_0().left_0().right_0().h(px(2.)).bg(if active { color } else { color.opacity(0.5) }))
            })
            .child(Icon::new(Lucide(icon)).size(u(14.)).text_color(if active { c.accent } else { c.muted }))
            .child(div().max_w(u(360.)).truncate().when(preview, |d| d.italic()).child(title.clone()))
            .child(close)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    if ev.modifiers.shift {
                        this.close_tab(ix, window, cx);
                    } else {
                        if ev.click_count >= 2 {
                            this.pin_tab(ix, cx);
                        }
                        if this.active != Some(ix) {
                            this.activate(ix, window, cx);
                        }
                    }
                }),
            )
            .on_mouse_up(MouseButton::Middle, cx.listener(move |this, _, window, cx| this.close_tab(ix, window, cx)))
            .on_drag(DraggedTab { ix, title, icon }, |tab, _, _, cx| cx.new(|_| tab.clone()))
            .drag_over::<DraggedTab>(move |style, dragged, _, _| {
                if dragged.ix == ix {
                    style
                } else if dragged.ix > ix {
                    style.border_l_2().border_color(c.accent)
                } else {
                    style.border_r_2().border_color(c.accent)
                }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| this.move_tab(dragged.ix, ix, cx)))
            .context_menu(move |menu: PopupMenu, _, cx| {
                let ai = state::settings(cx).ai_enabled;
                let item = |label: &'static str, f: fn(&mut DbApp, usize, &mut Window, &mut Context<DbApp>)| {
                    let weak = weak.clone();
                    shell_menu::item(label).on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| f(this, ix, window, cx)).ok();
                    })
                };
                shell_menu::menu(menu)
                    .when(console, |m| {
                        m.item(item("Rename…", |this, ix, w, cx| this.rename_console(ix, false, w, cx)).icon(Icon::new(Lucide("pencil"))))
                            .when(ai, |m| {
                                m.item(item("Name with AI", |this, ix, w, cx| this.rename_console(ix, true, w, cx)).icon(Icon::new(Lucide("sparkles"))).disabled(!has_sql))
                            })
                            .separator()
                    })
                    .item(item("Close", |this, ix, w, cx| this.close_tab(ix, w, cx)).keys("⌘W"))
                    .item(item("Close others", |this, ix, w, cx| this.close_many(ix, CloseMany::Others, w, cx)))
                    .item(item("Close to the right", |this, ix, w, cx| this.close_many(ix, CloseMany::Right, w, cx)))
                    .separator()
                    .item(item("Close all", |this, ix, w, cx| this.close_many(ix, CloseMany::All, w, cx)))
                    .when(preview, |m| m.separator().item(item("Keep open", |this, ix, _, cx| this.pin_tab(ix, cx)).icon(Icon::new(Lucide("pin")))))
            })
            .into_any_element()
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = ui(cx);
        let tabs: Vec<AnyElement> = self.tabs.iter().enumerate().map(|(ix, t)| self.render_tab(ix, t, cx)).collect();
        h_flex()
            .h(u(40.))
            .flex_none()
            .w_full()
            .bg(c.title_bar)
            .child(h_flex().id("tabs").h_full().min_w_0().flex_shrink(1.).overflow_x_scroll().track_scroll(&self.tab_scroll).children(tabs))
            .child(
                div()
                    .id("tab-bar-empty")
                    .flex_1()
                    .h_full()
                    .border_b_1()
                    .border_color(c.border)
                    .drag_over::<DraggedTab>(move |style, _, _, _| style.border_l_2().border_color(c.accent))
                    .on_drop(cx.listener(|this, dragged: &DraggedTab, _, cx| {
                        let last = this.tabs.len().saturating_sub(1);
                        this.move_tab(dragged.ix, last, cx)
                    }))
                    .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                        if ev.click_count() == 2 {
                            this.new_console_for_active(window, cx);
                        }
                    })),
            )
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = ui(cx);
        let row = |id: &'static str, label: &'static str, keys: &'static str, action: Box<dyn Action>| {
            h_flex()
                .id(id)
                .w(u(320.))
                .h(u(34.))
                .px(u(12.))
                .rounded(px(4.))
                .justify_between()
                .text_size(u(14.))
                .text_color(c.muted)
                .hover(|s| s.bg(c.hover).text_color(c.text))
                .child(label)
                .child(keycap(keys, cx))
                .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
        };
        let ws = shell_workspace::ws(cx);
        let ws = ws.read(cx);
        let hint = if !ws.loaded {
            "Loading…"
        } else if self.restoring {
            "Restoring tabs…"
        } else if ws.connections.is_empty() {
            "Add a connection to get started"
        } else {
            "Open a table from the sidebar"
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(u(2.))
            .child(Icon::new(Lucide("database")).size(u(28.)).text_color(c.placeholder).mb(u(10.)))
            .child(div().mb(u(4.)).text_size(u(20.)).font_weight(FontWeight::SEMIBOLD).text_color(c.muted).child("DB Viewer"))
            .child(div().mb(u(20.)).text_size(u(14.)).text_color(c.placeholder).child(hint))
            .child(row("e-new", "New connection", "⌘N", Box::new(NewConnection)))
            .child(row("e-palette", "Go to table…", "⌘K", Box::new(OpenPalette)))
            .child(row("e-console", "New console", "⌘T", Box::new(NewConsole)))
            .child(row("e-settings", "Settings", "⌘,", Box::new(OpenSettings)))
            .child(row("e-keys", "Keyboard shortcuts", "⌘/", Box::new(OpenShortcuts)))
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = ui(cx);
        let ws = shell_workspace::ws(cx);
        let ws = ws.read(cx);
        let tab = self.active.and_then(|ix| self.tabs.get(ix));
        let left: Option<AnyElement> = tab.and_then(|t| ws.conn(&t.spec.conn_id).map(|conn| (t, conn))).map(|(t, conn)| {
            let status = ws.statuses.get(&t.spec.conn_id);
            let connected = status.is_some_and(|s| s.connected);
            let mut parts = vec![conn.name.clone()];
            match status {
                Some(s) if s.connected => {
                    if !s.server_version.is_empty() {
                        parts.push(s.server_version.clone());
                    }
                    if !s.database.is_empty() && s.database != conn.name {
                        parts.push(s.database.clone());
                    }
                }
                Some(s) if !s.error.is_empty() => parts.push(s.error.clone()),
                _ => parts.push("not connected".into()),
            }
            h_flex()
                .gap(u(6.))
                .min_w_0()
                .child(dot(if connected { c.success } else { c.placeholder }, 7.))
                .child(div().truncate().child(parts.join(" · ")))
                .when(conn.read_only, |el| el.child(Icon::new(Lucide("lock")).size(u(12.))))
                .into_any_element()
        });
        let status_text = tab.and_then(|t| t.view.status_text(cx));
        h_flex()
            .h(u(28.))
            .flex_none()
            .px(u(12.))
            .gap(u(16.))
            .justify_between()
            .bg(c.status_bar)
            .border_t_1()
            .border_color(c.border)
            .text_size(u(13.))
            .text_color(c.muted)
            .child(h_flex().min_w_0().flex_1().children(left))
            .child(
                h_flex()
                    .gap(u(16.))
                    .flex_none()
                    .when_some(status_text, |el, s| el.child(div().truncate().max_w(u(420.)).child(s)))
                    .child(div().text_color(c.placeholder).child(data_dir_label(cx))),
            )
    }
}

impl Focusable for DbApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DbApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = ui(cx);
        let content: AnyElement = match self.active.and_then(|ix| self.tabs.get(ix)) {
            Some(tab) => tab.view.element(),
            None => self.render_empty(cx).into_any_element(),
        };
        let sidebar = layout::visible(Pane::Sidebar, cx).then(|| {
            div().h_full().w(layout::size_of(Pane::Sidebar, window, cx)).min_w(Pane::Sidebar.min()).child(self.sidebar.clone())
        });
        let divider = sidebar.is_some().then(|| layout::divider(Pane::Sidebar));

        v_flex()
            .id("dbviewer")
            .key_context("DbApp")
            .on_action(cx.listener(|this, _: &Quit, window, cx| this.unless_dirty("Quit and discard", window, cx, |_, cx| cx.quit())))
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(c.bg)
            .text_color(c.text)
            .text_size(u(14.))
            // Table views handle these themselves (their own history first); this covers the rest.
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Back), cx.listener(|this, _, window, cx| this.nav_tab(false, window, cx)))
            .on_mouse_down(MouseButton::Navigate(NavigationDirection::Forward), cx.listener(|this, _, window, cx| this.nav_tab(true, window, cx)))
            .child(self.render_title_bar(window, cx))
            .child(
                h_flex().flex_1().min_h_0().w_full().on_drag_move(layout::drag_listener(Pane::Sidebar)).children(sidebar).child(
                    v_flex()
                        .relative()
                        .flex_1()
                        .min_w(layout::MIN_CONTENT)
                        .h_full()
                        .when(!self.tabs.is_empty(), |el| el.child(self.render_tab_bar(cx)))
                        .child(div().flex_1().min_h_0().w_full().child(content))
                        .children(divider),
                ),
            )
            .child(self.render_status_bar(cx))
            .when_some(self.palette.as_ref().map(|(v, _)| v.clone()), |el, view| {
                el.child(
                    div().absolute().top_0().left_0().size_full().flex().justify_center().pt(u(64.)).child(view),
                )
            })
    }
}

// DBG-HARNESS: drives the UI from $DBV_DEBUG for screenshots; not in release builds.
#[cfg(any(debug_assertions, feature = "screenshot"))]
fn dbg_harness(app: WeakEntity<DbApp>, window: &mut Window, cx: &mut App) {
    let script = std::env::var("DBV_DEBUG").unwrap_or_default();
    window
        .spawn(cx, async move |cx| {
            for step in script.split(';').filter(|s| !s.is_empty()) {
                cx.background_executor().timer(std::time::Duration::from_millis(700)).await;
                let (cmd, arg) = step.split_once('=').unwrap_or((step, ""));
                let (cmd, arg) = (cmd.to_string(), arg.to_string());
                let app = app.clone();
                cx.update(|window, cx| {
                    let Some(app) = app.upgrade() else { return };
                    app.update(cx, |this, cx| this.dbg_step(&cmd, &arg, window, cx));
                })
                .ok();
            }
            // Force frames even when macOS skips them for an occluded window.
            for _ in 0..60 {
                cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
                cx.update(|window, cx| window.draw(cx).clear(cx)).ok();
            }
        })
        .detach();
}

#[cfg(any(debug_assertions, feature = "screenshot"))]
impl DbApp {
    fn dbg_step(&mut self, cmd: &str, arg: &str, window: &mut Window, cx: &mut Context<Self>) {
        let p: Vec<String> = arg.split(':').map(|s| s.to_string()).collect();
        let tref = |p: &[String]| TableRef { conn_id: p[0].clone(), schema: p.get(1).cloned().unwrap_or_default(), table: p.get(2).cloned().unwrap_or_default() };
        match cmd {
            "expand" => self.sidebar.update(cx, |s, cx| s.reveal_connection(arg, window, cx)),
            "filter" | "expandtable" | "select" => self.sidebar.update(cx, |s, cx| s.dbg(cmd, arg, window, cx)),
            "open" => self.open_table(tref(&p), false, true, window, cx),
            "preview" => self.open_table(tref(&p), true, false, window, cx),
            "structure" => self.open_structure(tref(&p), window, cx),
            "console" => self.open_console(arg.into(), String::new(), None, window, cx),
            "palette" => {
                self.toggle_palette(window, cx);
                if let Some((v, _)) = &self.palette {
                    let input = v.read(cx).dbg_input();
                    let a = arg.to_string();
                    input.update(cx, |i, cx| i.set_value(a.clone(), window, cx));
                    v.update(cx, |v, cx| v.dbg_query(a, cx));
                }
            }
            "dialog" => match arg {
                "settings" => crate::settings_view::open_settings(window, cx),
                "shortcuts" => crate::settings_view::open_shortcuts(window, cx),
                "password" => crate::shell_dialogs::prompt_password(window, cx, "Connect to Magento", "Enter the password for this connection.", |_, _, _| {}),
                "newproject" => self.new_project(window, cx),
                "delete" => confirm(window, cx, "Delete connection", "Delete “Magento”? Its saved password is removed too.", "Delete", true, |_, _| {}),
                d => {
                    let mut cfg = dbviewer_core::ConnectionConfig::default();
                    match d {
                        "mysql" => cfg.driver = dbviewer_core::Driver::Mysql,
                        "sqlite" => cfg.driver = dbviewer_core::Driver::Sqlite,
                        "ssh" => {
                            cfg.driver = dbviewer_core::Driver::Mysql;
                            cfg.host = "db.internal".into();
                            cfg.ssh.enabled = true;
                            cfg.ssh.auth_method = "key".into();
                            cfg.color = dbviewer_core::ConnColor::Red;
                            cfg.ssl_mode = "require".into();
                        }
                        _ => {}
                    }
                    crate::connection_dialog::open(Some(cfg), window, cx)
                }
            },
            "zoom" => {
                let z: f32 = arg.parse().unwrap_or(1.);
                state::update_settings(cx, |s| s.zoom = z);
            }
            "theme" => {
                let t = arg.to_string();
                state::update_settings(cx, |s| s.theme = t);
            }
            "width" => window.resize(size(px(arg.parse().unwrap_or(860.)), px(760.))),
            "key" => {
                if let Ok(ks) = Keystroke::parse(Box::leak(arg.to_string().into_boxed_str())) {
                    window.defer(cx, |window, cx| {
                        window.dispatch_keystroke(ks, cx);
                    });
                }
            }
            "closepalette" => self.dismiss_palette(window, cx),
            "switcher" => {
                self.open_switcher(window, cx);
                if let Some((v, _)) = &self.switcher {
                    let q = arg.to_string();
                    v.update(cx, |v, cx| v.dbg_query(q, window, cx));
                }
            }
            "notify" => notify_error(window, cx, arg.to_string()),
            "wait" => {}
            "proj" => shell_workspace::ws(cx).update(cx, |ws, cx| ws.switch_project(arg, cx)),
            "setred" => {
                let core = state::core(cx);
                let mut c = core.get_connection(arg).unwrap();
                c.color = dbviewer_core::ConnColor::Red;
                core.save_connection(c).unwrap();
                shell_workspace::ws(cx).update(cx, |ws, cx| ws.reload(cx));
            }
            "size" => window.resize(size(px(p[0].parse().unwrap_or(860.)), px(p[1].parse().unwrap_or(520.)))),
            "click" | "dbl" | "rclick" | "cmdclick" => {
                let position = point(px(p[0].parse().unwrap_or(0.)), px(p[1].parse().unwrap_or(0.)));
                let button = if cmd == "rclick" { MouseButton::Right } else { MouseButton::Left };
                let modifiers = if cmd == "cmdclick" { Modifiers::command() } else { Modifiers::default() };
                let n = if cmd == "dbl" { 2 } else { 1 };
                window.spawn(cx, async move |cx| {
                    let mut evs = vec![PlatformInput::MouseMove(MouseMoveEvent { position, modifiers, ..Default::default() })];
                    for c in 1..=n {
                        evs.push(PlatformInput::MouseDown(MouseDownEvent { button, position, modifiers, click_count: c, first_mouse: false }));
                        evs.push(PlatformInput::MouseUp(MouseUpEvent { button, position, modifiers, click_count: c }));
                    }
                    for ev in evs {
                        cx.update(|window, cx| { window.dispatch_event(ev, cx); }).ok();
                        cx.background_executor().timer(std::time::Duration::from_millis(40)).await;
                        cx.update(|window, cx| window.draw(cx).clear(cx)).ok();
                    }
                }).detach();
            }
            "type" => {
                let t = arg.to_string();
                window.spawn(cx, async move |cx| {
                    for ch in t.chars() {
                        let key = if ch == ' ' { "space".to_string() } else { ch.to_string() };
                        if let Ok(ks) = Keystroke::parse(Box::leak(key.into_boxed_str())) { cx.update(|window, cx| { window.dispatch_keystroke(ks, cx); }).ok(); }
                        cx.background_executor().timer(std::time::Duration::from_millis(30)).await;
                        cx.update(|window, cx| window.draw(cx).clear(cx)).ok();
                    }
                }).detach();
            }
            "clip" => cx.write_to_clipboard(ClipboardItem::new_string(arg.to_string())),
            _ => eprintln!("dbg: unknown {cmd}"),
        }
        cx.notify();
    }
}
