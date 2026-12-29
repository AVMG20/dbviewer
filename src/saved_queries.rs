//! Naming queries: save, rename and delete saved queries, and the name prompt with its
//! "Name with AI" button (also used for console tabs). OWNER: shell agent.
use std::rc::Rc;

use dbviewer_core::{AiRequest, AiTask, SavedQuery, Settings};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::notification::Notification;
use gpui_component::{Disableable as _, Icon, WindowExt as _, h_flex, v_flex};

use crate::assets::Lucide;
use crate::shell_dialogs::{confirm, notify_error, notify_ok, prompt_with};
use crate::theme::{u, ui};
use crate::{shell_workspace, state};

/// SQL without what does not matter when comparing: outer whitespace and the last `;`.
pub fn bare_sql(sql: &str) -> &str {
    sql.trim().trim_end_matches(';').trim_end()
}

fn find(id: &str, cx: &App) -> Option<SavedQuery> {
    shell_workspace::ws(cx).read(cx).saved.iter().find(|s| s.id == id).cloned()
}

/// Called with the id of a query that was saved.
pub type OnSaved = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Asks for a name and saves `q` as a new query.
pub fn save_new(q: SavedQuery, on_saved: Option<OnSaved>, window: &mut Window, cx: &mut App) {
    let (default, sql) = (q.name.clone(), q.sql.clone());
    prompt_name("Save query", default, "Save", sql, window, cx, move |name, window, cx| {
        let (q, on_saved) = (SavedQuery { name: name.clone(), ..q.clone() }, on_saved.clone());
        let task = state::call(cx, move |core| core.save_query(q));
        finish(task, Some(format!("Saved “{name}”")), window, cx, move |q, window, cx| {
            if let Some(f) = on_saved {
                f(q.id, window, cx);
            }
        });
    });
}

/// `q` is `old`, edited in a console: asks whether to replace it or to save another one.
pub fn update_or_save(old: SavedQuery, q: SavedQuery, on_saved: OnSaved, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |d, _, cx| {
        let (update_id, sql) = (old.id.clone(), q.sql.clone());
        let (q, on_saved) = (q.clone(), on_saved.clone());
        let replace = Rc::new(move |window: &mut Window, cx: &mut App| {
            // the current copy: it may have been renamed in the meantime
            if let Some(old) = find(&update_id, cx) {
                let done = format!("Updated “{}”", old.name);
                store(SavedQuery { sql: sql.clone(), ..old }, Some(done), window, cx);
            }
        });
        let enter = replace.clone();
        let d = d.on_ok(move |_, window, cx| {
            enter(window, cx);
            true
        });
        d.title("Save query").w(px(440.)).child(
            v_flex()
                .gap(u(16.))
                .child(div().text_size(u(14.)).text_color(ui(cx).muted).child(format!("This started as “{}”. Replace that query with this version?", old.name)))
                .child(
                    // the first button gets the focus: Replace, which is what ↵ does
                    h_flex()
                        .flex_row_reverse()
                        .gap_2()
                        .child(Button::new("saved-update").primary().label("Replace").on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            replace(window, cx);
                        }))
                        .child(Button::new("saved-new").label("Save as new…").on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            save_new(q.clone(), Some(on_saved.clone()), window, cx);
                        }))
                        .child(Button::new("saved-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx))),
                ),
        )
    });
}

pub fn rename(id: &str, window: &mut Window, cx: &mut App) {
    let Some(q) = find(id, cx) else { return };
    prompt_name("Rename saved query", q.name.clone(), "Rename", q.sql.clone(), window, cx, move |name, window, cx| {
        // the current copy: the query may have been edited while the prompt was open
        let q = find(&q.id, cx).unwrap_or_else(|| q.clone());
        store(SavedQuery { name, ..q }, None, window, cx)
    });
}

/// Names a query with AI, without asking: renames the saved query with this SQL, or saves `q`.
pub fn ai_name(q: SavedQuery, window: &mut Window, cx: &mut App) {
    name_with_ai(q.sql.clone(), window, cx, move |name, window, cx| {
        let ws = shell_workspace::ws(cx);
        let saved = ws.read(cx).saved.iter().find(|s| if q.id.is_empty() { same_query(s, &q.conn_id, &q.sql) } else { s.id == q.id }).cloned();
        match saved {
            Some(s) => store(SavedQuery { name, ..s }, None, window, cx),
            // deleted in the meantime
            None if !q.id.is_empty() => {}
            None => store(SavedQuery { name, ..q }, None, window, cx),
        }
    });
}

/// Whether `q` is this statement on this connection.
pub fn same_query(q: &SavedQuery, conn_id: &str, sql: &str) -> bool {
    q.conn_id == conn_id && bare_sql(&q.sql) == bare_sql(sql)
}

/// A short name for `sql` from the fast naming model.
fn ask_name(sql: String, cx: &App) -> Task<dbviewer_core::Result<String>> {
    // "off" only turns the automatic names off, this one is asked for
    let model = match state::settings(cx).ai_name_model.trim() {
        Settings::NAME_OFF => Settings::default().ai_name_model,
        m => m.to_string(),
    };
    let req = AiRequest { request_id: uuid::Uuid::new_v4().to_string(), model, task: AiTask::Name, sql, ..Default::default() };
    state::call(cx, move |core| core.ai_run(&req, &mut |_| {}).map(|a| a.text))
}

/// Gets a name for `sql` from AI and hands it to `then`; a notification shows the progress.
pub fn name_with_ai(sql: String, window: &mut Window, cx: &mut App, then: impl FnOnce(String, &mut Window, &mut App) + 'static) {
    /// Notification id: the outcome replaces "Naming…".
    struct Naming;
    if sql.trim().is_empty() {
        return;
    }
    let task = ask_name(sql, cx);
    window.push_notification(Notification::info("Naming…").id::<Naming>().autohide(false), cx);
    window
        .spawn(cx, async move |cx| {
            let res = task.await;
            cx.update(|window, cx| match res {
                Ok(name) => {
                    window.push_notification(Notification::success(format!("Named “{name}”")).id::<Naming>(), cx);
                    then(name, window, cx);
                }
                Err(e) => window.push_notification(Notification::error(format!("Could not name it: {}", e.message)).id::<Naming>(), cx),
            })
            .ok();
        })
        .detach();
}

fn store(q: SavedQuery, done: Option<String>, window: &mut Window, cx: &mut App) {
    let task = state::call(cx, move |core| core.save_query(q));
    finish(task, done, window, cx, |_, _, _| {});
}

pub fn delete(id: &str, window: &mut Window, cx: &mut App) {
    let Some(q) = find(id, cx) else { return };
    confirm(window, cx, "Delete saved query", format!("Delete “{}”?", q.name), "Delete", true, move |window, cx| {
        let id = q.id.clone();
        let task = state::call(cx, move |core| core.delete_saved_query(&id));
        finish(task, None, window, cx, |_, _, _| {});
    });
}

/// Reloads the saved queries (⌘K, history list) after a change, or shows its error.
fn finish<T: 'static>(task: Task<dbviewer_core::Result<T>>, done: Option<String>, window: &mut Window, cx: &mut App, then: impl FnOnce(T, &mut Window, &mut App) + 'static) {
    window
        .spawn(cx, async move |cx| {
            let res = task.await;
            cx.update(|window, cx| match res {
                Ok(v) => {
                    shell_workspace::ws(cx).update(cx, |ws, cx| ws.reload(cx));
                    if let Some(done) = done {
                        notify_ok(window, cx, done);
                    }
                    then(v, window, cx);
                }
                Err(e) => notify_error(window, cx, e.message),
            })
            .ok();
        })
        .detach();
}

/// Asks for a name of `sql`; `on_ok` gets it trimmed and never empty. The button next to the
/// field fills in a name from AI.
pub fn prompt_name(
    title: &'static str,
    default: impl Into<SharedString>,
    ok_text: &'static str,
    sql: String,
    window: &mut Window,
    cx: &mut App,
    on_ok: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    let default = default.into();
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("Name").default_value(default));
    let field = cx.new(|cx| {
        // typing over a failed attempt hides its error
        let sub = cx.subscribe(&input, |this: &mut NameField, _, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                this.error = None;
                cx.notify();
            }
        });
        NameField { input: input.clone(), sql, error: None, task: None, _sub: sub }
    });
    prompt_with(window, cx, title.into(), None, ok_text.into(), input, field.into(), Rc::new(move |name, window, cx| {
        let name = name.trim();
        if !name.is_empty() {
            on_ok(name.to_string(), window, cx);
        }
    }));
}

struct NameField {
    input: Entity<InputState>,
    sql: String,
    error: Option<SharedString>,
    /// AI is thinking of a name.
    task: Option<Task<()>>,
    _sub: Subscription,
}

impl NameField {
    fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sql.trim().is_empty() || self.task.is_some() {
            return;
        }
        let before = self.input.read(cx).value();
        let task = ask_name(self.sql.clone(), cx);
        self.error = None;
        self.task = Some(cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            this.update_in(cx, |this, window, cx| {
                this.task = None;
                match res {
                    // a name typed in the meantime stays
                    Ok(name) if this.input.read(cx).value() == before => this.input.update(cx, |s, cx| {
                        s.set_value(name, window, cx);
                        s.focus(window, cx);
                        s.select_all(window, cx);
                    }),
                    Ok(_) => {}
                    Err(e) => this.error = Some(e.message.into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Render for NameField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = ui(cx);
        let busy = self.task.is_some();
        v_flex()
            .w_full()
            .gap(u(6.))
            .child(
                h_flex()
                    .w_full()
                    .gap(u(6.))
                    .child(div().flex_1().min_w_0().child(crate::shell_widgets::text_input(&self.input)))
                    .when(state::settings(cx).ai_enabled, |el| {
                        el.child(
                            Button::new("ai-name")
                                .ghost()
                                .icon(Icon::new(Lucide("sparkles")))
                                .label(if busy { "Naming…" } else { "Name with AI" })
                                .loading(busy)
                                .disabled(self.sql.trim().is_empty())
                                .on_click(cx.listener(|this, _, window, cx| this.ask(window, cx))),
                        )
                    }),
            )
            .children(self.error.clone().map(|e| div().w_full().text_size(u(12.5)).text_color(c.danger).child(e)))
    }
}
