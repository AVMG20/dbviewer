//! Console tab: SQL editor on top, results below, with a draggable divider in between. Executed
//! queries are kept per console and can be put back into the editor; ⌘\ opens a small prompt in
//! the editor that writes or changes SQL with AI.
//! Text helpers and the saved document in `console_model.rs`, rendering in `console_ui.rs`.
//! OWNER: data agent.
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use dbviewer_core::copy::CopyFormat;
use dbviewer_core::{AiAnswer, AiEvent, AiProvider, AiRequest, AiTask, AiTurn, ConnColor, Driver, ErrorCode, QueryHistory, QueryRequest, QueryResult, SavedQuery, sqlparam, sqltext};
use gpui::*;
use gpui_component::WindowExt as _;
use gpui_component::input::{EditorState, Escape, InputEvent, InputState, RopeExt as _, Spacer, SpacerProvider};

use crate::console_model::*;
use crate::data_ai;
use crate::data_dialogs;
use crate::data_sql::{self, SharedSqlContext};
use crate::data_ui;
use crate::grid::{DataGrid, GridEvent};
use crate::layout::{self, Pane};
use crate::saved_queries;
use crate::shell_workspace::WsEvent;
use crate::state;
use crate::views::ViewEvent;

actions!(console_view, [RunStatement, RunAll, StopRunning, AskAi, FormatSql, SaveQuery, ToggleHistory, FocusEditor]);

pub(crate) const CONTEXT: &str = "ConsoleView";
/// Rows the history list shows at most; the search finds the others.
const LIST_MAX: usize = 200;

struct KeysBound;
impl Global for KeysBound {}

fn ensure_keys(cx: &mut App) {
    if cx.has_global::<KeysBound>() {
        return;
    }
    cx.set_global(KeysBound);
    // these three also have a meaning inside a text input: bound at the same depth to win there
    let input = Some("ConsoleView > Input");
    cx.bind_keys([
        KeyBinding::new("cmd-enter", RunStatement, Some(CONTEXT)),
        KeyBinding::new("cmd-enter", RunStatement, input),
        KeyBinding::new("cmd-shift-enter", RunAll, Some(CONTEXT)),
        KeyBinding::new("cmd-shift-enter", RunAll, input),
        KeyBinding::new("cmd-.", StopRunning, Some(CONTEXT)),
        KeyBinding::new("cmd-.", StopRunning, input),
        KeyBinding::new("cmd-\\", AskAi, Some(CONTEXT)),
        KeyBinding::new("alt-shift-f", FormatSql, Some(CONTEXT)),
        KeyBinding::new("cmd-s", SaveQuery, Some(CONTEXT)),
        KeyBinding::new("cmd-y", ToggleHistory, Some(CONTEXT)),
        KeyBinding::new("cmd-l", FocusEditor, Some(CONTEXT)),
    ]);
}

/// What the last run produced.
#[derive(Default)]
pub(crate) struct Output {
    pub entries: Vec<ResultEntry>,
    pub active: usize,
    /// The run failed as a whole (no connection, canceled, ...): no entries.
    pub error: String,
    pub canceled: bool,
    pub sql: String,
    /// The schema it ran in (the picker can have changed since).
    pub schema: String,
}

impl Output {
    /// Error and the statement it belongs to, for the shown result.
    pub fn shown_error(&self) -> Option<(&str, &str)> {
        if !self.error.is_empty() {
            return Some((&self.error, &self.sql));
        }
        let r = &self.entries.get(self.active)?.result;
        (!r.error.is_empty()).then_some((r.error.as_str(), r.statement.as_str()))
    }
}

pub(crate) struct RunningQuery {
    query_id: String,
    /// Stop was pressed; the server has not answered yet.
    pub stopping: bool,
    /// Fetches another page: the results stay when it fails or is stopped.
    paging: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HistoryScope {
    Console,
    Connection,
}

pub(crate) enum PromptState {
    Idle,
    Running { request_id: String, status: String, _task: Option<Task<()>> },
    /// An answer without SQL, or an error.
    Message { text: String, error: bool },
}

/// The statement the prompt changes, as it was when the prompt opened.
#[derive(Clone)]
pub(crate) struct Target {
    range: Range<usize>,
    sql: String,
}

/// The inline AI prompt (⌘\).
pub(crate) struct AiPrompt {
    pub input: Entity<EditorState>,
    pub target: Option<Target>,
    /// Change `target`; else write a new statement at `at`.
    pub edit: bool,
    at: usize,
    pub state: PromptState,
    /// Blank rows the editor keeps free for the box.
    pub gap: Rc<Cell<Gap>>,
    _sub: Subscription,
}

impl AiPrompt {
    pub fn running(&self) -> bool {
        matches!(self.state, PromptState::Running { .. })
    }
}

/// `rows` blank rows above (or below) buffer line `line`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Gap {
    pub line: usize,
    pub above: bool,
    pub rows: usize,
}

struct GapSpacer(Rc<Cell<Gap>>);

impl SpacerProvider for GapSpacer {
    fn spacers(&self, _: Range<usize>, _: &App) -> Vec<Spacer> {
        let g = self.0.get();
        vec![if g.above { Spacer::above(g.line, g.rows) } else { Spacer::below(g.line, g.rows) }]
    }
}

pub struct ConsoleView {
    tab_id: String,
    pub(crate) conn_id: String,
    pub(crate) schema: String,
    pub(crate) focus: FocusHandle,
    pub(crate) driver: Driver,
    pub(crate) conn_name: String,
    color: ConnColor,
    project_id: String,
    title: SharedString,
    titled: bool,
    /// The connection (dialect, production color) is known: nothing runs before that.
    ready: bool,
    pub(crate) editor: Entity<EditorState>,
    pub(crate) sql_ctx: SharedSqlContext,
    pub(crate) schemas: Vec<String>,
    /// Executed queries of this console, oldest first.
    pub(crate) history: Vec<HistoryItem>,
    /// Executed queries of the whole connection, newest first (loaded when shown).
    pub(crate) conn_history: Vec<HistoryItem>,
    pub(crate) scope: HistoryScope,
    /// The pane right of the editor lists the saved queries instead of the history.
    pub(crate) show_saved: bool,
    pub(crate) history_scroll: ScrollHandle,
    /// Filters the history and the saved queries.
    pub(crate) search: Entity<InputState>,
    /// Ids of the saved queries put into this console, the last one at the end: ⌘S on an edited
    /// one offers to update it.
    linked: Vec<String>,
    /// Values last filled in for `:name` parameters.
    params: HashMap<String, String>,
    /// Index in `history` of the query ↑ / ↓ put into the editor.
    recall: Option<usize>,
    pub(crate) running: Option<RunningQuery>,
    pub(crate) output: Option<Output>,
    /// Rows per result page.
    pub(crate) page_size: u32,
    pub(crate) prompt: Option<AiPrompt>,
    selection: Option<SharedString>,
    /// Pending write of the document (typing is saved with a short delay).
    save_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ViewEvent> for ConsoleView {}

impl Focusable for ConsoleView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.read(cx).focus_handle(cx)
    }
}

impl ConsoleView {
    #[allow(dead_code)]
    pub fn new(conn_id: String, schema: String, sql: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_id(uuid::Uuid::new_v4().to_string(), conn_id, schema, sql, window, cx)
    }

    /// A console persisted under `tab_id` (ui_state `rs:console:<conn>:<tab_id>`): restores its
    /// text and history when saved, else starts with `sql`.
    pub fn with_id(tab_id: String, conn_id: String, schema: String, sql: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        ensure_keys(cx);
        let sql_ctx = data_sql::new_context(Driver::Postgres, true, false);
        let editor = cx.new(|cx| {
            let mut st = EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .folding(false)
                .soft_wrap(true)
                .indent_guides(false)
                .searchable(true)
                .active_line_only_when_focused(true)
                .placeholder("SELECT …");
            st.lsp_mut().completion_provider = Some(Rc::new(data_sql::SqlCompletion { ctx: sql_ctx.clone() }));
            st
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search…"));
        let ws = crate::shell_workspace::ws(cx);
        let subs = vec![
            cx.subscribe(&search, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    this.history_scroll.set_offset(point(px(0.), px(0.)));
                    this.load_conn_history(cx);
                    cx.notify();
                }
            }),
            cx.subscribe(&ws, |this, _, ev: &WsEvent, cx| {
                if matches!(ev, WsEvent::HistoryCleared(id) if *id == this.conn_id) {
                    this.forget_history(cx);
                }
            }),
            cx.subscribe_in(&editor, window, |this, _, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    this.edited(cx);
                }
            }),
            // the history list shows the saved queries and their names
            cx.observe(&ws, |this, _, cx| {
                // the connection was edited while this console is open
                if let Some(cfg) = crate::shell_workspace::connection(cx, &this.conn_id) {
                    (this.color, this.conn_name) = (cfg.color, cfg.name);
                }
                cx.notify();
            }),
            // typing is saved with a delay: don't lose the tail when the tab or the app closes
            cx.on_release(|this, cx| this.flush(cx)),
            cx.on_app_quit(|this, cx| {
                this.flush(cx);
                state::flush_writes();
                async {}
            }),
        ];
        let mut this = ConsoleView {
            tab_id,
            conn_id,
            schema,
            focus: cx.focus_handle(),
            driver: Driver::Postgres,
            conn_name: String::new(),
            color: ConnColor::None,
            project_id: String::new(),
            title: "Console".into(),
            titled: false,
            ready: false,
            editor,
            sql_ctx,
            schemas: Vec::new(),
            history: Vec::new(),
            conn_history: Vec::new(),
            scope: HistoryScope::Console,
            show_saved: false,
            history_scroll: ScrollHandle::new(),
            search,
            linked: Vec::new(),
            params: HashMap::new(),
            recall: None,
            running: None,
            output: None,
            page_size: RESULT_PAGE,
            prompt: None,
            selection: None,
            save_task: None,
            _subs: subs,
        };
        if let Some(sql) = sql.filter(|s| !s.trim().is_empty()) {
            this.link_saved(&sql, cx);
            this.editor.update(cx, |s, cx| s.set_value(sql, window, cx));
            this.save(cx);
        }
        this.init(window, cx);
        this
    }

    fn init(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let conn = self.conn_id.clone();
        let (key, old_key) = (console_key(&self.conn_id, &self.tab_id), thread_key(&self.conn_id, &self.tab_id));
        data_sql::load_index(&self.sql_ctx, self.conn_id.clone(), self.schema.clone(), cx);
        let task = state::run(cx, move |core| {
            let cfg = core.get_connection(&conn).ok();
            let driver = core.driver_of(&conn).unwrap_or_default();
            let doc: Option<ConsoleDoc> =
                data_ui::load_ui_json(core, &key).or_else(|| data_ui::load_ui_json::<serde_json::Value>(core, &old_key).map(|t| doc_from_thread(&t)));
            (cfg, driver, doc)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (cfg, driver, doc) = task.await;
            this.update_in(cx, |this, window, cx| {
                if let Some(cfg) = cfg {
                    this.conn_name = cfg.name;
                    this.color = cfg.color;
                    this.project_id = cfg.project_id;
                }
                this.driver = driver;
                this.sql_ctx.borrow_mut().driver = driver;
                if let Some(doc) = doc {
                    this.restore(doc, window, cx);
                }
                this.ready = true;
                cx.emit(ViewEvent::TitleChanged);
                cx.notify();
            })
            .ok();
            #[cfg(debug_assertions)]
            Self::debug_script(this, cx).await;
        })
        .detach();
        // needs the connection, so it can take a while
        let conn = self.conn_id.clone();
        let task = state::run(cx, move |core| core.schemas(&conn).map(|v| v.into_iter().filter(|s| !s.is_system).map(|s| s.name).collect::<Vec<_>>()));
        cx.spawn(async move |this, cx| {
            if let Ok(schemas) = task.await {
                this.update(cx, |this, cx| {
                    this.schemas = schemas;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Dev-only, for screenshots: `DBVIEWER_DEBUG_CONSOLE_SQL` fills the editor,
    /// `DBVIEWER_DEBUG_KEYS` sends keystrokes ("cmd-enter wait cmd-\\ text:hello"); `drag:x1,y1,x2,y2` drags with the mouse, `menu:x,y` right-clicks.
    #[cfg(debug_assertions)]
    async fn debug_script(this: WeakEntity<Self>, cx: &mut AsyncWindowContext) {
        if let Ok(sql) = std::env::var("DBVIEWER_DEBUG_CONSOLE_SQL") {
            this.update_in(cx, |this, window, cx| {
                this.editor.update(cx, |s, cx| s.set_value(sql, window, cx));
                this.save(cx);
            })
            .ok();
        }
        let Ok(script) = std::env::var("DBVIEWER_DEBUG_KEYS") else { return };
        let timer = cx.background_executor().clone();
        let pause = |ms: u64| timer.timer(Duration::from_millis(ms));
        pause(400).await;
        this.update_in(cx, |this, window, cx| this.focus_editor(window, cx)).ok();
        for step in script.split_whitespace() {
            pause(40).await;
            if step == "wait" {
                pause(700).await;
                continue;
            }
            if let Some(d) = step.strip_prefix("drag:") {
                let n: Vec<f32> = d.split(',').filter_map(|v| v.parse().ok()).collect();
                let [x1, y1, x2, y2] = n[..] else { continue };
                let (at, button) = (|t: f32| point(px(x1 + (x2 - x1) * t), px(y1 + (y2 - y1) * t)), MouseButton::Left);
                let events = [
                    PlatformInput::MouseMove(MouseMoveEvent { position: at(0.), ..Default::default() }),
                    PlatformInput::MouseDown(MouseDownEvent { button, position: at(0.), click_count: 1, ..Default::default() }),
                    PlatformInput::MouseMove(MouseMoveEvent { position: at(0.5), pressed_button: Some(button), ..Default::default() }),
                    PlatformInput::MouseMove(MouseMoveEvent { position: at(1.), pressed_button: Some(button), ..Default::default() }),
                    PlatformInput::MouseUp(MouseUpEvent { button, position: at(1.), click_count: 1, ..Default::default() }),
                ];
                for ev in events {
                    pause(150).await;
                    cx.update(|window, cx| {
                        window.dispatch_event(ev, cx);
                    })
                    .ok();
                }
                continue;
            }
            if let Some(d) = step.strip_prefix("menu:") {
                let n: Vec<f32> = d.split(',').filter_map(|v| v.parse().ok()).collect();
                let [x, y] = n[..] else { continue };
                let (position, button) = (point(px(x), px(y)), MouseButton::Right);
                for ev in [
                    PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }),
                    PlatformInput::MouseDown(MouseDownEvent { button, position, click_count: 1, ..Default::default() }),
                    PlatformInput::MouseUp(MouseUpEvent { button, position, click_count: 1, ..Default::default() }),
                ] {
                    pause(150).await;
                    cx.update(|window, cx| {
                        window.dispatch_event(ev, cx);
                    })
                    .ok();
                }
                continue;
            }
            let keys: Vec<String> = match step.strip_prefix("text:") {
                Some(t) => t.chars().map(|c| if c == '_' { "space".into() } else { c.to_string() }).collect(),
                None => vec![step.to_string()],
            };
            for key in keys {
                pause(15).await;
                if let Ok(ks) = Keystroke::parse(Box::leak(key.into_boxed_str())) {
                    cx.update(|window, cx| {
                        window.dispatch_keystroke(ks, cx);
                    })
                    .ok();
                }
            }
        }
    }

    // ---- contract with the shell -----------------------------------------------------------

    /// The schema it runs in, "" = the connection's default.
    pub fn schema(&self) -> &str {
        &self.schema
    }

    #[allow(dead_code)]
    pub fn conn_id(&self) -> &str {
        &self.conn_id
    }

    pub fn title(&self) -> SharedString {
        self.title.clone()
    }

    /// The text is saved while typing: closing a console never loses anything unsaved.
    pub fn is_dirty(&self) -> bool {
        false
    }

    pub fn status_text(&self) -> Option<SharedString> {
        if let Some(r) = &self.running {
            return Some(if r.stopping { "Stopping…" } else { "Running query…" }.into());
        }
        if self.prompt.as_ref().is_some_and(|p| p.running()) {
            return Some("Asking Claude…".into());
        }
        self.selection.clone().or_else(|| {
            let out = self.output.as_ref()?;
            out.entries.get(out.active).filter(|e| e.result.error.is_empty()).map(|e| result_summary(&e.result).into())
        })
    }

    // ---- document --------------------------------------------------------------------------

    fn restore(&mut self, doc: ConsoleDoc, window: &mut Window, cx: &mut Context<Self>) {
        if !doc.title.is_empty() {
            self.title = doc.title.into();
            self.titled = true;
        }
        if !doc.schema.is_empty() && doc.schema != self.schema {
            self.schema = doc.schema;
            data_sql::load_index(&self.sql_ctx, self.conn_id.clone(), self.schema.clone(), cx);
        }
        self.history = doc.history;
        self.linked = doc.linked;
        // text typed while loading stays
        if self.text(cx).is_empty() {
            self.editor.update(cx, |s, cx| s.set_value(doc.sql, window, cx));
        }
    }

    pub(crate) fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    fn cursor(&self, cx: &App) -> usize {
        self.editor.read(cx).cursor()
    }

    pub(crate) fn save(&mut self, cx: &App) {
        self.save_task = None;
        let doc = ConsoleDoc {
            title: if self.titled { self.title.to_string() } else { String::new() },
            schema: self.schema.clone(),
            sql: self.text(cx),
            history: self.history.clone(),
            linked: self.linked.clone(),
        };
        data_ui::save_ui_json(cx, console_key(&self.conn_id, &self.tab_id), &doc);
    }

    /// Writes typing that is still waiting for its delayed save.
    fn flush(&mut self, cx: &App) {
        if self.save_task.is_some() {
            self.save(cx);
        }
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            this.update(cx, |this, cx| this.save(cx)).ok();
        }));
        self.follow_target(cx);
        cx.notify();
    }

    /// One edit of the editor's text (one ⌘Z step), leaving the caret at `caret`.
    fn replace_range(&mut self, range: Range<usize>, text: String, caret: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |s, cx| {
            s.set_selected_range(range, cx);
            s.replace(text, window, cx);
            s.set_selected_range(caret..caret, cx);
        });
        self.edited(cx);
    }

    pub(crate) fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |s, cx| s.focus(window, cx));
    }

    fn set_title(&mut self, title: SharedString, cx: &mut Context<Self>) {
        if title.trim().is_empty() {
            return;
        }
        self.title = title;
        self.titled = true;
        cx.emit(ViewEvent::TitleChanged);
        self.save(cx);
    }

    /// What a name of this console is about: its text, or the last query when that is empty.
    pub fn name_source(&self, cx: &App) -> String {
        let text = self.text(cx);
        match self.history.last() {
            Some(h) if text.trim().is_empty() => h.sql.clone(),
            _ => text,
        }
    }

    /// Asks for a new title.
    pub fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        saved_queries::prompt_name("Rename console", self.title.clone(), "Rename", self.name_source(cx), window, cx, move |name, _, cx| {
            weak.update(cx, |this, cx| this.set_title(name.into(), cx)).ok();
        });
    }

    /// Titles the console after its SQL with AI, without asking.
    pub fn ai_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        saved_queries::name_with_ai(self.name_source(cx), window, cx, move |name, _, cx| {
            weak.update(cx, |this, cx| this.set_title(name.into(), cx)).ok();
        });
    }

    /// Titles the console from its first AI prompt: the first words right away, then a short
    /// name from Claude (`settings.ai_name_model`, skipped when "off"). The AI name only replaces
    /// the first-words title, never one that changed in the meantime.
    fn auto_title(&mut self, prompt: &str, cx: &mut Context<Self>) {
        if self.titled {
            return;
        }
        let first_words = title_from(prompt);
        self.set_title(first_words.clone(), cx);
        let model = state::settings(cx).ai_name_model.trim().to_string();
        if model == dbviewer_core::Settings::NAME_OFF {
            return;
        }
        let req = AiRequest {
            request_id: uuid::Uuid::new_v4().to_string(),
            conn_id: self.conn_id.clone(),
            schema: self.schema.clone(),
            model,
            task: AiTask::Name,
            prompt: prompt.to_string(),
            ..Default::default()
        };
        let task = state::run(cx, move |core| core.ai_run(&req, &mut |_| {}));
        cx.spawn(async move |this, cx| {
            let Ok(ans) = task.await else { return };
            let t = ans.text.trim().trim_matches(['"', '\'', '.']).lines().next().unwrap_or("").trim().to_string();
            if !t.is_empty() && t.chars().count() < 60 {
                this.update(cx, |this, cx| {
                    if this.title == first_words {
                        this.set_title(t.into(), cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn set_schema(&mut self, schema: String, cx: &mut Context<Self>) {
        if schema == self.schema {
            return;
        }
        self.schema = schema;
        data_sql::load_index(&self.sql_ctx, self.conn_id.clone(), self.schema.clone(), cx);
        self.save(cx);
        cx.emit(ViewEvent::TitleChanged);
        cx.notify();
    }

    // ---- editor commands -------------------------------------------------------------------

    /// Formats the selection, or everything.
    pub(crate) fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let sel = self.editor.read(cx).selected_range();
        let range = if sel.is_empty() { 0..text.len() } else { sel };
        let Some(formatted) = sqltext::format_sql(self.driver, &text[range.clone()]) else {
            window.push_notification("Left as it is: formatting would change more than the layout here", cx);
            return;
        };
        if !formatted.trim().is_empty() && formatted != text[range.clone()] {
            let caret = range.start + formatted.len();
            self.replace_range(range, formatted, caret, window, cx);
        }
        self.focus_editor(window, cx);
    }

    /// The SQL a run or save is about: the selection, else the statement at the cursor.
    fn current_sql(&self, cx: &App) -> Option<String> {
        let selected = self.editor.read(cx).selected_value();
        if !selected.trim().is_empty() {
            return Some(selected.trim().to_string());
        }
        sqltext::statement_at(self.driver, &self.text(cx), self.cursor(cx)).map(|s| s.sql)
    }

    pub(crate) fn save_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sql) = self.current_sql(cx) else {
            window.push_notification("Nothing to save yet", cx);
            return;
        };
        let ws = crate::shell_workspace::ws(cx);
        let ws = ws.read(cx);
        if let Some(q) = ws.saved.iter().find(|q| saved_queries::same_query(q, &self.conn_id, &sql)) {
            let text = format!("Already saved as “{}”", q.name);
            window.push_notification(text, cx);
            return;
        }
        // the saved query this was: put in here, and no longer there as it was saved
        let doc = self.text(cx);
        let edited = self.linked.iter().rev().filter_map(|id| ws.saved.iter().find(|q| q.id == *id)).find(|q| find_statement(self.driver, &doc, &q.sql).is_none()).cloned();
        let weak = cx.entity().downgrade();
        let on_saved: saved_queries::OnSaved = Rc::new(move |id, _, cx| {
            weak.update(cx, |this, cx| this.link(id, cx)).ok();
        });
        let name = if self.titled { self.title.to_string() } else { String::new() };
        let q = self.new_saved(name, sql);
        match edited {
            Some(old) => saved_queries::update_or_save(old, q, on_saved, window, cx),
            None => saved_queries::save_new(q, Some(on_saved), window, cx),
        }
    }

    fn link(&mut self, id: String, cx: &App) {
        self.linked.retain(|l| *l != id);
        self.linked.push(id);
        self.save(cx);
    }

    /// Remembers that `sql`, about to be put into the editor, is a saved query (when it is one).
    fn link_saved(&mut self, sql: &str, cx: &App) {
        let ws = crate::shell_workspace::ws(cx);
        let saved = &ws.read(cx).saved;
        let same = |q: &&SavedQuery| saved_queries::bare_sql(&q.sql) == saved_queries::bare_sql(sql);
        if let Some(q) = saved.iter().filter(|q| q.conn_id == self.conn_id).find(same).or_else(|| saved.iter().find(same)) {
            self.linked.retain(|l| *l != q.id);
            self.linked.push(q.id.clone());
        }
    }

    /// A saved query of this connection, not stored yet.
    pub(crate) fn new_saved(&self, name: String, sql: String) -> SavedQuery {
        SavedQuery { project_id: self.project_id.clone(), conn_id: self.conn_id.clone(), name, sql, ..Default::default() }
    }

    // ---- history ---------------------------------------------------------------------------

    /// The History and Saved buttons share the pane right of the editor: the one it shows hides
    /// it, the other one switches it.
    pub(crate) fn toggle_list(&mut self, saved: bool, cx: &mut Context<Self>) {
        if self.show_saved == saved || !layout::visible(Pane::History, cx) {
            layout::toggle(Pane::History, cx);
        }
        if self.show_saved != saved {
            self.show_saved = saved;
            self.history_scroll.set_offset(point(px(0.), px(0.)));
        }
        cx.notify();
    }

    pub(crate) fn set_scope(&mut self, scope: HistoryScope, cx: &mut Context<Self>) {
        self.scope = scope;
        self.history_scroll.set_offset(point(px(0.), px(0.)));
        self.load_conn_history(cx);
        cx.notify();
    }

    fn load_conn_history(&mut self, cx: &mut Context<Self>) {
        if self.scope != HistoryScope::Connection {
            return;
        }
        let conn = self.conn_id.clone();
        let search = self.search.read(cx).value();
        let term = search.to_string();
        // the names shown in the list are searched too
        let names: HashMap<String, String> = self.saved_queries(cx).into_iter().filter(|(q, _)| q.conn_id == conn).map(|(q, _)| (saved_queries::bare_sql(&q.sql).to_string(), q.name)).collect();
        let task = state::call(cx, move |core| {
            let mut seen = HashSet::new();
            let matches = |sql: &str| matches_search(&term, names.get(saved_queries::bare_sql(sql)).map_or("", |n| n), sql);
            Ok(core.history(&conn, "", 5000)?.into_iter().filter(|h| seen.insert(h.sql.clone()) && matches(&h.sql)).take(LIST_MAX).map(history_item).collect())
        });
        cx.spawn(async move |this, cx| {
            let Ok(items) = task.await else { return };
            this.update(cx, |this, cx| {
                // typed on: the answer to the newer search follows
                if this.search.read(cx).value() == search {
                    this.conn_history = items;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Clears what the list shows: the history of this console, or of the whole connection.
    pub(crate) fn clear_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        if self.scope == HistoryScope::Console {
            let text = "They stay in “All”, the history of the connection.";
            crate::shell_dialogs::confirm(window, cx, "Clear the history of this console?", text, "Clear", true, move |_, cx| {
                weak.update(cx, |this, cx| this.forget_history(cx)).ok();
            });
            return;
        }
        let conn = self.conn_id.clone();
        let text = format!("Removes every executed query of “{}”, in all its consoles. Saved queries stay.", self.conn_name);
        crate::shell_dialogs::confirm(window, cx, "Clear the history of this connection?", text, "Clear", true, move |window, cx| {
            let id = conn.clone();
            let task = state::call(cx, move |core| core.clear_history(&id));
            let conn = conn.clone();
            window
                .spawn(cx, async move |cx| {
                    let res = task.await;
                    cx.update(|window, cx| match res {
                        // the open consoles still have theirs in memory
                        Ok(()) => crate::shell_workspace::ws(cx).update(cx, |_, cx| cx.emit(WsEvent::HistoryCleared(conn))),
                        Err(e) => crate::shell_dialogs::notify_error(window, cx, format!("Could not clear the history: {}", e.message)),
                    })
                    .ok();
                })
                .detach();
        });
    }

    fn forget_history(&mut self, cx: &mut Context<Self>) {
        self.history.clear();
        self.conn_history.clear();
        self.recall = None;
        self.params.clear();
        self.save(cx);
        self.load_conn_history(cx);
        cx.notify();
    }

    /// The saved queries of the project: those of this connection first, each with the name of
    /// its connection.
    pub(crate) fn saved_queries(&self, cx: &App) -> Vec<(SavedQuery, String)> {
        let ws = crate::shell_workspace::ws(cx);
        let ws = ws.read(cx);
        let mut list: Vec<_> = ws.saved.iter().map(|q| (q.clone(), ws.conn(&q.conn_id).map(|c| c.name.clone()).unwrap_or_default())).collect();
        list.sort_by_key(|(q, _)| q.conn_id != self.conn_id);
        list
    }

    /// Puts an executed or saved query back: goes to it when it is still in the editor, else adds it
    /// at the end.
    pub(crate) fn put_back(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.link_saved(sql, cx);
        let doc = self.text(cx);
        match find_statement(self.driver, &doc, sql) {
            Some(r) => self.editor.update(cx, |s, cx| s.set_selected_range(r.end..r.end, cx)),
            None => {
                let ins = insert_statement(self.driver, &doc, doc.len(), sql);
                self.replace_range(ins.range, ins.text, ins.caret, window, cx);
            }
        }
        self.focus_editor(window, cx);
    }

    /// ↑ / ↓ while the editor is empty or shows a recalled query: the previous / next executed
    /// query, like in a shell. Inside a longer query the keys move the cursor first.
    pub(crate) fn recall(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let ed = self.editor.read(cx);
        if ed.completion_menu_state().open || self.history.is_empty() {
            return false;
        }
        let text = ed.value();
        let row = ed.cursor_position().line as usize;
        let shown = self.recall.filter(|i| self.history.get(*i).is_some_and(|h| h.sql == *text));
        if (!text.is_empty() && shown.is_none()) || (up && row > 0) || (!up && row < text.matches('\n').count()) {
            return false;
        }
        let last = self.history.len() - 1;
        let next = match (shown, up) {
            (None, true) => Some(last),
            (None, false) => return false,
            (Some(i), true) => Some(i.saturating_sub(1)),
            (Some(i), false) => (i < last).then_some(i + 1),
        };
        self.recall = next;
        let sql = next.map(|i| self.history[i].sql.clone()).unwrap_or_default();
        let (len, caret) = (text.len(), sql.len());
        self.replace_range(0..len, sql, caret, window, cx);
        true
    }

    // ---- running ---------------------------------------------------------------------------

    /// ⌘↵: runs the selection, or the statement at the cursor.
    pub(crate) fn run_statement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.current_sql(cx) {
            Some(sql) => self.run_sql(sql, false, window, cx),
            None if self.text(cx).trim().is_empty() => {}
            None => window.push_notification("No statement at the cursor", cx),
        }
    }

    pub(crate) fn run_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_sql(self.text(cx), false, window, cx);
    }

    pub(crate) fn run_explain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sql) = self.current_sql(cx) {
            self.run_sql(sql, true, window, cx);
        }
    }

    /// Runs SQL, asking first for its `:name` values and when it is risky. `explain` shows its plan instead.
    pub(crate) fn run_sql(&mut self, sql: String, explain: bool, window: &mut Window, cx: &mut Context<Self>) {
        // the completion list would stay open over the results
        self.editor.update(cx, |s, cx| {
            if s.completion_menu_state().open {
                s.route_overlay_action(Box::new(Escape), window, cx);
            }
        });
        if !self.ready || self.running.is_some() || sqltext::split_statements(self.driver, &sql).is_empty() {
            return;
        }
        let names = sqlparam::param_names(self.driver, &sql);
        if names.is_empty() {
            return self.run_filled(sql, explain, window, cx);
        }
        let weak = cx.entity().downgrade();
        data_dialogs::ask_params(names, &self.params, window, cx, move |values, window, cx| {
            weak.update(cx, |this, cx| {
                let filled = sqlparam::fill_params(this.driver, &sql, |name| values.get(name).cloned().unwrap_or_default());
                this.params.extend(values);
                this.run_filled(filled, explain, window, cx);
            })
            .ok();
        });
    }

    /// Runs SQL whose parameters are filled in.
    fn run_filled(&mut self, sql: String, explain: bool, window: &mut Window, cx: &mut Context<Self>) {
        match self.risk_message(&sql).filter(|_| !explain) {
            Some(msg) => {
                let weak = cx.entity().downgrade();
                let count = sqlparam::count_matching(self.driver, &sql).map(|sql| QueryRequest { conn_id: self.conn_id.clone(), schema: self.schema.clone(), sql, ..Default::default() });
                data_dialogs::confirm_sql("Run this statement?", msg, sql.clone(), count, true, window, cx, move |window, cx| {
                    weak.update(cx, |this, cx| this.start(sql.clone(), false, window, cx)).ok();
                });
            }
            None => self.start(sql, explain, window, cx),
        }
    }

    /// Why SQL needs confirmation (writes on red connections, UPDATE/DELETE without WHERE).
    fn risk_message(&self, sql: &str) -> Option<String> {
        let stmts = sqltext::split_statements(self.driver, sql);
        let no_where: Vec<_> = stmts.iter().filter(|s| s.no_where).map(|s| s.kind.to_uppercase()).collect();
        let red = self.color == ConnColor::Red;
        if !no_where.is_empty() {
            Some(format!("{} without WHERE changes every row of the table.{}", no_where.join(" / "), if red { " This is a production connection." } else { "" }))
        } else if red && stmts.iter().any(|s| s.writes) {
            Some(format!("This writes to “{}”, a production (red) connection.", self.conn_name))
        } else {
            None
        }
    }

    fn start(&mut self, sql: String, explain: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let stmts = sqltext::split_statements(self.driver, &sql);
        if !self.titled {
            self.set_title(statement_label(self.driver, &sql), cx);
        }
        let ddl = stmts.iter().any(|s| matches!(s.kind.as_str(), "create" | "alter" | "drop" | "rename" | "truncate" | "comment"));
        let query_id = uuid::Uuid::new_v4().to_string();
        self.running = Some(RunningQuery { query_id: query_id.clone(), stopping: false, paging: false });
        // the text that runs is on disk before it runs
        self.save(cx);
        let req = QueryRequest {
            conn_id: self.conn_id.clone(),
            query_id: query_id.clone(),
            sql: sql.clone(),
            schema: self.schema.clone(),
            max_rows: self.page_size,
            session_id: self.tab_id.clone(),
            page: None,
        };
        let schema = self.schema.clone();
        let task = state::call(cx, move |core| if explain { core.explain(&req).map(|r| vec![r]) } else { core.run_query(&req) });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            this.update_in(cx, |this, window, cx| {
                // given up on (Stop pressed twice): a newer run may be showing
                if this.running.as_ref().is_some_and(|r| r.query_id == query_id) {
                    this.finished(sql, schema, explain, ddl, res, window, cx);
                }
            })
            .ok();
        })
        .detach();
        cx.emit(ViewEvent::TitleChanged);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn finished(&mut self, sql: String, schema: String, explain: bool, ddl: bool, res: dbviewer_core::Result<Vec<QueryResult>>, window: &mut Window, cx: &mut Context<Self>) {
        self.running = None;
        self.selection = None;
        let mut out = Output { sql, schema, ..Default::default() };
        match res {
            Ok(results) => {
                if !explain {
                    for r in &results {
                        let summary = if r.error.is_empty() { result_summary(r) } else { String::new() };
                        push_history(&mut self.history, HistoryItem { sql: r.statement.clone(), at: now_secs(), summary, error: r.error.clone() });
                    }
                }
                out.active = results.iter().position(|r| !r.error.is_empty()).or_else(|| results.iter().rposition(|r| r.has_result_set)).unwrap_or(results.len().saturating_sub(1));
                out.entries = self.make_entries(results, out.schema.clone(), window, cx);
                // the session stays in the database of a `USE`: the picker follows, and with it
                // export, explain and the next session
                if let Some(e) = out.entries.iter().rev().find(|e| e.result.error.is_empty() && sqltext::use_target(self.driver, &e.result.statement).is_some()) {
                    self.set_schema(e.schema.clone(), cx);
                }
            }
            Err(e) => {
                out.canceled = e.code == ErrorCode::Canceled;
                out.error = if out.canceled { "Canceled".into() } else { e.message };
                if !explain {
                    push_history(&mut self.history, HistoryItem { sql: out.sql.clone(), at: now_secs(), summary: String::new(), error: out.error.clone() });
                }
            }
        }
        crate::shell_workspace::refresh_status(&self.conn_id, cx);
        self.output = Some(out);
        self.recall = None;
        self.history_scroll.set_offset(point(px(0.), px(0.)));
        self.load_conn_history(cx);
        if ddl {
            data_sql::load_index(&self.sql_ctx, self.conn_id.clone(), self.schema.clone(), cx);
            cx.emit(ViewEvent::SchemaChanged { conn_id: self.conn_id.clone(), schema: self.schema.clone() });
        }
        self.save(cx);
        cx.emit(ViewEvent::TitleChanged);
        cx.notify();
    }

    /// Shows the rows from `offset` on in the active result, `size` per page. Runs its statement
    /// again; the rows on screen stay until the new ones are there.
    pub(crate) fn show_page(&mut self, offset: i64, size: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sql) = self.active_entry().filter(|e| e.pageable).map(|e| e.result.statement.clone()) else { return };
        self.read_again(sql, offset, size, "Could not load the page", window, cx, move |this, ix, r, cx| {
            this.page_size = size;
            this.set_page(ix, r, cx);
        });
    }

    /// Counts all rows of the active result.
    pub(crate) fn count_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sql) = self.active_entry().filter(|e| e.pageable).and_then(|e| count_query(self.driver, &e.result)) else { return };
        self.read_again(sql, 0, 1, "Could not count the rows", window, cx, |this, ix, r, _| {
            let entry = this.output.as_mut().and_then(|o| o.entries.get_mut(ix));
            if let (Some(entry), Some(n)) = (entry, counted(&r)) {
                entry.result.total = n;
            }
        });
    }

    /// Runs `sql`, which only reads, for the active result where that ran; what is on screen stays.
    /// `then` gets the index of that result.
    #[allow(clippy::too_many_arguments)]
    fn read_again(&mut self, sql: String, offset: i64, size: u32, failed: &'static str, window: &mut Window, cx: &mut Context<Self>, then: impl FnOnce(&mut Self, usize, QueryResult, &mut Context<Self>) + 'static) {
        if self.running.is_some() {
            return;
        }
        let Some(out) = &self.output else { return };
        let ix = out.active;
        let Some(entry) = out.entries.get(ix) else { return };
        let query_id = uuid::Uuid::new_v4().to_string();
        let req = QueryRequest {
            conn_id: self.conn_id.clone(),
            query_id: query_id.clone(),
            sql,
            schema: entry.schema.clone(),
            max_rows: size,
            session_id: self.tab_id.clone(),
            page: Some(offset),
        };
        self.running = Some(RunningQuery { query_id: query_id.clone(), stopping: false, paging: true });
        let task = state::call(cx, move |core| core.run_query(&req));
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            this.update_in(cx, |this, window, cx| {
                // given up on (Stop pressed twice): a newer run may be showing
                if this.running.as_ref().is_none_or(|r| r.query_id != query_id) {
                    return;
                }
                let stopped = this.running.take().is_some_and(|r| r.stopping);
                let res = res.map_err(|e| e.message).and_then(|r| match r.into_iter().next() {
                    Some(r) if r.error.is_empty() => Ok(r),
                    Some(r) => Err(r.error),
                    None => Err("canceled".into()),
                });
                match res {
                    Ok(r) => then(this, ix, r, cx),
                    Err(_) if stopped => {}
                    Err(e) => crate::shell_dialogs::notify_error(window, cx, format!("{failed}: {e}")),
                }
                cx.emit(ViewEvent::TitleChanged);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.emit(ViewEvent::TitleChanged);
        cx.notify();
    }

    /// Puts a fetched page in result `ix`.
    fn set_page(&mut self, ix: usize, mut r: QueryResult, cx: &mut Context<Self>) {
        let Some(out) = &mut self.output else { return };
        let active = out.active == ix;
        let Some(entry) = out.entries.get_mut(ix) else { return };
        if let Some(grid) = &entry.grid {
            grid.update(cx, |g, cx| {
                g.set_row_offset(r.offset);
                g.set_result(&r.columns, r.rows.clone(), false, cx);
            });
        }
        if r.total < 0 {
            r.total = entry.result.total; // counted before
        }
        entry.result = r;
        if active {
            self.selection = None;
        }
    }

    /// Wraps results in entries (grids for result sets) and subscribes to the grids.
    fn make_entries(&mut self, results: Vec<QueryResult>, mut schema: String, window: &mut Window, cx: &mut Context<Self>) -> Vec<ResultEntry> {
        let (driver, conn) = (self.driver, self.conn_id.clone());
        let mut out = Vec::new();
        let pageable = can_page(driver, &results.iter().map(|r| r.statement.as_str()).collect::<Vec<_>>());
        for (r, pageable) in results.into_iter().zip(pageable) {
            let label = statement_label(driver, &r.statement);
            if let Some(name) = sqltext::use_target(driver, &r.statement).filter(|_| r.error.is_empty()) {
                schema = name;
            }
            let schema = schema.clone();
            if !r.has_result_set || !r.error.is_empty() {
                out.push(ResultEntry { label, schema, result: r, grid: None, pageable: false, _sub: None });
                continue;
            }
            let grid = cx.new(DataGrid::new);
            grid.update(cx, |g, cx| {
                g.set_source(r.source.clone(), driver);
                g.set_console_conn(Some(conn.clone()), driver);
                g.set_client_sort(true);
                g.set_result(&r.columns, r.rows.clone(), false, cx);
                g.set_editable(false, cx);
            });
            let sub = cx.subscribe_in(&grid, window, |this, grid, ev: &GridEvent, _, cx| match ev {
                GridEvent::Navigate { table, where_clause } => {
                    cx.emit(ViewEvent::OpenTableFiltered { table: table.clone(), where_clause: where_clause.clone(), order_by: String::new() })
                }
                GridEvent::SelectionChanged => {
                    this.selection = grid.read(cx).stats().text();
                    cx.emit(ViewEvent::TitleChanged);
                }
                _ => {}
            });
            out.push(ResultEntry { label, schema, result: r, grid: Some(grid), pageable, _sub: Some(sub) });
        }
        out
    }

    /// Cancels the running query. A second time stops waiting for the server's answer.
    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(r) = &mut self.running else { return };
        if r.stopping {
            let paging = r.paging;
            self.running = None;
            if paging {
                cx.emit(ViewEvent::TitleChanged);
                cx.notify();
                return;
            }
            self.output = Some(Output { canceled: true, error: "Stopped waiting for the server. The query may still finish there.".into(), ..Default::default() });
        } else {
            r.stopping = true;
            let id = r.query_id.clone();
            state::run(cx, move |core| core.cancel_query(&id)).detach();
        }
        cx.emit(ViewEvent::TitleChanged);
        cx.notify();
    }

    /// After a "needs a password" error: asks for the password, connects and runs the SQL again.
    /// The failed attempt never reached the server, and the new run goes through the usual
    /// confirmation.
    pub(crate) fn connect_and_retry(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let conn_id = self.conn_id.clone();
        // Enter and the Connect button both submit the prompt: connect and run once
        let fired = Rc::new(Cell::new(false));
        crate::shell_dialogs::prompt_password(window, cx, "Connect", "Enter the database password (leave empty when it has none).", move |pw, window, cx| {
            if fired.replace(true) {
                return;
            }
            let conn_id = conn_id.clone();
            let task = state::call(cx, move |core| core.connect(&conn_id, Some(pw)));
            let (weak, sql) = (weak.clone(), sql.clone());
            window
                .spawn(cx, async move |cx| {
                    let res = task.await;
                    cx.update(|window, cx| match res {
                        Ok(_) => {
                            weak.update(cx, |this, cx| this.run_sql(sql, false, window, cx)).ok();
                        }
                        Err(e) => crate::shell_dialogs::notify_error(window, cx, e.message),
                    })
                    .ok();
                })
                .detach();
        });
    }

    // ---- results ---------------------------------------------------------------------------

    pub(crate) fn show_result(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(out) = &mut self.output {
            out.active = ix;
        }
        self.selection = self.active_entry().and_then(|e| e.grid.as_ref()).and_then(|g| g.read(cx).stats().text());
        cx.emit(ViewEvent::TitleChanged);
        cx.notify();
    }

    pub(crate) fn active_entry(&self) -> Option<&ResultEntry> {
        self.output.as_ref().and_then(|o| o.entries.get(o.active))
    }

    /// "Open in tab": a plain single-table SELECT opens the table (with its WHERE / ORDER BY);
    /// anything else opens the result full-tab.
    pub(crate) fn open_result(&mut self, cx: &mut Context<Self>) {
        let Some((result, ran_in)) = self.active_entry().map(|e| (e.result.clone(), e.schema.clone())) else { return };
        let sql = result.statement.clone();
        if let Some((table, schema, where_clause, order_by)) = simple_select(&sql) {
            let schema = if schema.is_empty() { result.source.as_ref().map(|t| t.schema.clone()).unwrap_or(ran_in) } else { schema };
            let table = dbviewer_core::TableRef { conn_id: self.conn_id.clone(), schema, table };
            cx.emit(ViewEvent::OpenTableFiltered { table, where_clause, order_by });
            return;
        }
        cx.emit(ViewEvent::OpenResult { conn_id: self.conn_id.clone(), schema: ran_in, sql, result: Box::new(result) });
    }

    pub(crate) fn export_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((r, schema)) = self.active_entry().map(|e| (&e.result, e.schema.clone())) else { return };
        let src = data_dialogs::ExportSource {
            conn_id: self.conn_id.clone(),
            schema,
            page: None,
            sql: r.statement.clone(),
            columns: r.columns.iter().map(|c| c.name.clone()).collect(),
            name: "query".into(),
        };
        data_dialogs::open_export_dialog(src, window, cx);
    }

    pub(crate) fn copy_result(&mut self, format: CopyFormat, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.active_entry().map(|e| &e.result) else { return };
        let cols: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
        let text = dbviewer_core::copy::render(format, &cols, &r.rows, true, &crate::grid::null_text(cx));
        let note = crate::grid::copied_note(r.rows.iter().flatten());
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        window.push_notification(note.unwrap_or_else(|| "Copied".into()), cx);
    }

    // ---- AI prompt -------------------------------------------------------------------------

    /// ⌘\: opens the prompt at the cursor, or closes it.
    pub(crate) fn toggle_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt.is_some() {
            self.close_prompt(window, cx);
        } else {
            let (text, at) = (self.text(cx), self.cursor(cx));
            let target = statement_near(self.driver, &text, at).map(|s| Target { range: s.start..s.end, sql: s.sql });
            self.open_prompt(target, at, window, cx);
        }
    }

    /// Whether the prompt could open (AI can be off in the settings).
    fn open_prompt(&mut self, target: Option<Target>, at: usize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !state::settings(cx).ai_enabled {
            window.push_notification("AI features are turned off in Settings", cx);
            return false;
        }
        let ctx = data_sql::new_context(self.driver, false, true);
        data_sql::load_index(&ctx, self.conn_id.clone(), self.schema.clone(), cx);
        let input = data_sql::line_editor("", &ctx, window, cx);
        input.update(cx, |s, cx| {
            s.set_highlighter("text", cx);
            s.focus(window, cx);
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => this.submit_prompt(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        let gap = Rc::new(Cell::new(Gap { rows: 4, ..Default::default() }));
        self.prompt = Some(AiPrompt { input, edit: target.is_some(), target, at, state: PromptState::Idle, gap: gap.clone(), _sub: sub });
        self.editor.update(cx, |s, cx| s.set_spacer_provider(Some(Rc::new(GapSpacer(gap))), cx));
        self.place_prompt(cx);
        true
    }

    pub(crate) fn close_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_prompt(cx);
        self.prompt = None;
        self.editor.update(cx, |s, cx| s.set_spacer_provider(None, cx));
        self.focus_editor(window, cx);
        cx.emit(ViewEvent::TitleChanged);
        cx.notify();
    }

    /// Esc: stops a running request, else closes the prompt.
    pub(crate) fn escape_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt.as_ref().is_some_and(|p| p.running()) {
            self.cancel_prompt(cx);
        } else {
            self.close_prompt(window, cx);
        }
    }

    pub(crate) fn cancel_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &mut self.prompt else { return };
        if let PromptState::Running { request_id, .. } = std::mem::replace(&mut p.state, PromptState::Idle) {
            state::run(cx, move |core| core.cancel_ai(&request_id)).detach();
        }
        cx.emit(ViewEvent::TitleChanged);
        cx.notify();
    }

    pub(crate) fn set_prompt_edit(&mut self, edit: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.prompt {
            p.edit = edit && p.target.is_some();
            p.input.update(cx, |s, cx| s.focus(window, cx));
        }
        self.place_prompt(cx);
    }

    /// Keeps the gap for the box above the statement it changes, or where the new one goes.
    fn place_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &self.prompt else { return };
        self.editor.update(cx, |s, cx| {
            let line = |offset: usize| s.text().offset_to_position(offset.min(s.text().len())).line as usize;
            let (line, above) = match &p.target {
                Some(t) if p.edit => (line(t.range.start), true),
                Some(t) => (line(t.range.end), false),
                None => (line(p.at), true),
            };
            p.gap.set(Gap { line, above, ..p.gap.get() });
            s.refresh_spacers(cx);
        });
        cx.notify();
    }

    /// The box needs `rows` blank rows (measured while drawing).
    pub(crate) fn set_prompt_rows(&mut self, rows: usize, cx: &mut Context<Self>) {
        let Some(p) = &self.prompt else { return };
        if p.gap.get().rows != rows {
            p.gap.set(Gap { rows, ..p.gap.get() });
            self.editor.update(cx, |s, cx| s.refresh_spacers(cx));
            cx.notify();
        }
    }

    /// The text changed while the prompt is open: find its statement again. When the statement
    /// itself was edited, the prompt continues with a new query at the cursor.
    fn follow_target(&mut self, cx: &mut Context<Self>) {
        let (text, cursor) = (self.text(cx), self.cursor(cx));
        let driver = self.driver;
        let Some(p) = &mut self.prompt else { return };
        if let Some(t) = &mut p.target {
            if text.get(t.range.clone()) != Some(t.sql.as_str()) {
                match find_statement(driver, &text, &t.sql) {
                    Some(r) => t.range = r,
                    // while running the answer belongs to the old text: it is added, not swapped in
                    None if p.running() => (p.target, p.edit, p.at) = (None, false, cursor),
                    None => {
                        p.target = statement_near(driver, &text, cursor).map(|s| Target { range: s.start..s.end, sql: s.sql });
                        (p.edit, p.at) = (p.edit && p.target.is_some(), cursor);
                    }
                }
            }
        } else {
            p.at = cursor;
        }
        self.place_prompt(cx);
    }

    pub(crate) fn submit_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &self.prompt else { return };
        let prompt = p.input.read(cx).value().trim().to_string();
        if prompt.is_empty() || p.running() {
            return;
        }
        let history = match &p.target {
            Some(t) if p.edit => vec![AiTurn { role: "user".into(), text: "My SQL. Change it as I ask next and reply with all of it.".into(), sql: t.sql.clone(), ..Default::default() }],
            _ => Vec::new(),
        };
        self.auto_title(&prompt, cx);
        let req = AiRequest { task: AiTask::Ask, tables: mentions(&prompt), prompt, history, allow_explore: true, ..Default::default() };
        self.ask(req, window, cx);
    }

    /// "Fix with AI" on a failed statement: the prompt opens on it and starts right away.
    pub(crate) fn fix(&mut self, sql: String, error: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt.is_some() {
            self.close_prompt(window, cx);
        }
        self.put_back(&sql, window, cx);
        let Some(range) = find_statement(self.driver, &self.text(cx), &sql) else { return };
        let (sql, at) = (self.text(cx)[range.clone()].to_string(), range.end);
        if self.open_prompt(Some(Target { range, sql: sql.clone() }), at, window, cx) {
            self.ask(AiRequest { task: AiTask::Fix, sql, error, ..Default::default() }, window, cx);
        }
    }

    fn ask(&mut self, req: AiRequest, window: &mut Window, cx: &mut Context<Self>) {
        let request_id = uuid::Uuid::new_v4().to_string();
        let req = AiRequest {
            request_id: request_id.clone(),
            conn_id: self.conn_id.clone(),
            schema: self.schema.clone(),
            provider: AiProvider::Claude,
            model: data_ai::default_model(AiProvider::Claude, cx),
            effort: state::settings(cx).ai_effort.clone(),
            ..req
        };
        let id = request_id.clone();
        let task = data_ai::run_streaming(
            req,
            window,
            cx,
            |this: &mut Self, ev, _, cx| {
                if let Some(PromptState::Running { status, .. }) = this.prompt.as_mut().map(|p| &mut p.state) {
                    match ev {
                        AiEvent::Status { text } => *status = text,
                        AiEvent::ReadTables { tables } => *status = format!("Read {}", data_ui::plural(tables.len() as i64, "table", "tables")),
                        AiEvent::Explored { .. } => *status = "Looked at the data".into(),
                        AiEvent::Text { .. } => *status = "Writing SQL".into(),
                        AiEvent::Thinking { .. } => *status = "Thinking".into(),
                    }
                    cx.notify();
                }
            },
            move |this: &mut Self, res, window, cx| {
                // the prompt may have been closed and opened again meanwhile
                let current = matches!(this.prompt.as_ref().map(|p| &p.state), Some(PromptState::Running { request_id, .. }) if *request_id == id);
                if current {
                    this.answered(res, window, cx);
                }
            },
        );
        if let Some(p) = &mut self.prompt {
            p.state = PromptState::Running { request_id, status: "Asking Claude".into(), _task: Some(task) };
        }
        cx.emit(ViewEvent::TitleChanged);
        cx.notify();
    }

    /// Puts the SQL into the editor (one ⌘Z step) and closes the prompt; an answer without SQL
    /// or an error stays in the box.
    fn answered(&mut self, res: dbviewer_core::Result<AiAnswer>, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let Some(p) = &mut self.prompt else { return };
        let sql = match res {
            Ok(ans) if !ans.sql.trim().is_empty() => ans.sql,
            other => {
                p.state = match other {
                    Ok(ans) => PromptState::Message { text: ans.text.trim().to_string(), error: false },
                    Err(e) if e.code == ErrorCode::Canceled => PromptState::Idle,
                    Err(e) => PromptState::Message { text: e.message, error: true },
                };
                cx.emit(ViewEvent::TitleChanged);
                cx.notify();
                return;
            }
        };
        p.state = PromptState::Idle;
        let edit = match &p.target {
            Some(t) if p.edit => {
                // the `;` behind the statement stays: only a trailing comment needs its own
                let closed = with_semicolon(self.driver, &sql);
                let body = closed.trim_end_matches(';').to_string();
                Insertion { caret: t.range.start + body.trim_end().len(), range: t.range.clone(), text: body }
            }
            Some(t) => insert_statement(self.driver, &text, t.range.end, &sql),
            None => insert_statement(self.driver, &text, p.at, &sql),
        };
        self.close_prompt(window, cx);
        self.replace_range(edit.range, edit.text, edit.caret, window, cx);
    }
}

/// "SELECT users": keyword and first table of the first statement.
fn statement_label(driver: Driver, sql: &str) -> SharedString {
    let first = sqltext::split_statements(driver, sql).into_iter().next();
    first.map(|s| format!("{} {}", s.kind.to_uppercase(), s.table).trim().to_string()).unwrap_or_default().into()
}

fn history_item(h: QueryHistory) -> HistoryItem {
    let ms = data_ui::fmt_ms(h.duration_ms);
    let summary = match h.row_count {
        _ if !h.error.is_empty() => String::new(),
        n if n >= 0 => format!("{} · {ms}", data_ui::plural(n, "row", "rows")),
        _ => ms,
    };
    HistoryItem { sql: h.sql, at: parse_utc(&h.ran_at), summary, error: h.error }
}

impl Render for ConsoleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_console(window, cx)
    }
}
