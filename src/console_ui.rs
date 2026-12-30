//! Rendering of the console: toolbar, editor with the history list and the inline AI prompt,
//! and the results pane. OWNER: data agent.
use dbviewer_core::{Driver, SavedQuery};
use dbviewer_core::copy::CopyFormat;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Editor, EditorState, Escape, IndentInline, Input, MoveDown, MoveUp};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::spinner::Spinner;
use gpui_component::text::TextView;
use gpui_component::{ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex};

use crate::assets::Lucide;
use crate::console_model::*;
use crate::console_view::*;
use crate::data_sql;
use crate::data_ui::{self, DIcon};
use crate::layout::{self, Pane};
use crate::saved_queries::{self, same_query};
use crate::shell_menu;
use crate::state;
use crate::theme::u;

const PROMPT_W: Pixels = px(680.);
/// Space between the prompt box and the text above and below it.
const PROMPT_GAP: Pixels = px(5.);

impl ConsoleView {
    pub(crate) fn render_console(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let bg = cx.theme().background;
        let toolbar = self.render_toolbar(window, cx);
        let editor = self.render_editor(window, cx);
        let history = layout::visible(Pane::History, cx).then(|| self.render_history(window, cx));
        let results = self.render_results(cx);
        let editor_h = layout::size_of(Pane::Editor, window, cx);
        v_flex()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .bg(bg)
            .on_action(cx.listener(|this, _: &RunStatement, window, cx| {
                // in the prompt ⌘↵ is just ↵
                match &this.prompt {
                    Some(p) if p.input.read(cx).focus_handle(cx).is_focused(window) => this.submit_prompt(window, cx),
                    _ => this.run_statement(window, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &RunAll, window, cx| this.run_all(window, cx)))
            .on_action(cx.listener(|this, _: &StopRunning, _, cx| if this.running.is_some() { this.stop(cx) } else { this.cancel_prompt(cx) }))
            .on_action(cx.listener(|this, _: &AskAi, window, cx| this.toggle_prompt(window, cx)))
            .on_action(cx.listener(|this, _: &FormatSql, window, cx| this.format(window, cx)))
            .on_action(cx.listener(|this, _: &SaveQuery, window, cx| this.save_query(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleHistory, _, cx| this.toggle_list(false, cx)))
            .on_action(cx.listener(|this, _: &FocusEditor, window, cx| this.focus_editor(window, cx)))
            .child(toolbar)
            // both sides can shrink to their minimum: a size from a larger window still fits
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .on_drag_move(layout::drag_listener(Pane::Editor))
                    .child(
                        h_flex()
                            .w_full()
                            .h(editor_h)
                            .min_h(Pane::Editor.min())
                            .items_start()
                            .on_drag_move(layout::drag_listener(Pane::History))
                            .child(div().flex_1().min_w(Pane::History.rest()).h_full().child(editor))
                            .children(history),
                    )
                    .child(div().relative().flex_1().min_h(Pane::Editor.rest()).w_full().child(results).child(layout::divider(Pane::Editor))),
            )
            .into_any_element()
    }

    fn render_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let run = match &self.running {
            Some(r) => Button::new("stop")
                .small()
                .danger()
                .icon(Icon::new(DIcon::Stop))
                .label(if r.stopping { "Stopping…" } else { "Stop" })
                .tooltip(if r.stopping { "Click again to stop waiting" } else { "Cancel the query (⌘.)" })
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
            None => Button::new("run")
                .small()
                .primary()
                .icon(Icon::new(DIcon::Play))
                .label("Run")
                .tooltip("Run the statement at the cursor, or the selection (⌘↵)")
                .on_click(cx.listener(|this, _, window, cx| this.run_statement(window, cx))),
        };
        let busy = self.running.is_some();
        let list_shown = layout::visible(Pane::History, cx);
        // a narrow console has no room for all the labels
        let narrow = layout::narrower_than(760., window, cx);
        let action = |id: &'static str, icon: DIcon, label: &'static str, tip: &'static str| Button::new(id).small().ghost().icon(Icon::new(icon)).label(label).tooltip(tip);
        let minor = |id: &'static str, icon: DIcon, label: &'static str, tip: &'static str| if narrow { data_ui::icon_button(id, icon, tip) } else { action(id, icon, label, tip) };
        let schema_label = match (self.schema.is_empty(), self.driver) {
            (false, _) => self.schema.clone(),
            (true, Driver::Sqlite) => "main".to_string(),
            (true, _) => "default".to_string(),
        };
        let schema_label = if narrow { crate::grid::truncate_chars(&schema_label, 12) } else { schema_label };
        let (schemas, current, weak) = (self.schemas.clone(), self.schema.clone(), cx.entity().downgrade());
        h_flex()
            .h(u(44.))
            .flex_none()
            .px_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(run)
            .child(action("run-all", DIcon::Rows, "Run all", "Run every statement (⇧⌘↵)").disabled(busy).on_click(cx.listener(|this, _, window, cx| this.run_all(window, cx))))
            .child(data_ui::vsep(cx).mx_1())
            .child(action("ask-ai", DIcon::Sparkles, "Ask AI", "Write or change SQL with AI (⌘\\)").on_click(cx.listener(|this, _, window, cx| this.toggle_prompt(window, cx))))
            .child(minor("format", DIcon::Braces, "Format", "Format the selection, or everything (⌥⇧F)").on_click(cx.listener(|this, _, window, cx| this.format(window, cx))))
            .child(minor("explain", DIcon::ListTree, "Explain", "Show the plan of the statement at the cursor").disabled(busy).on_click(cx.listener(|this, _, window, cx| this.run_explain(window, cx))))
            .child(action("save", DIcon::Bookmark, "Save", "Save the statement at the cursor, or the selection (⌘S)").on_click(cx.listener(|this, _, window, cx| this.save_query(window, cx))))
            .child(div().flex_1().min_w_0())
            .child(
                Button::new("schema").small().ghost().icon(Icon::new(DIcon::Database)).label(schema_label).dropdown_caret(true).tooltip("Schema").dropdown_menu(move |menu, _, _| {
                    let mut menu = menu.label("Schema");
                    for s in &schemas {
                        let (weak, name) = (weak.clone(), s.clone());
                        menu = menu.item(PopupMenuItem::new(s.clone()).checked(*s == current).on_click(move |_, _, cx| {
                            weak.update(cx, |this, cx| this.set_schema(name.clone(), cx)).ok();
                        }));
                    }
                    menu
                }),
            )
            .child(
                action("saved", DIcon::Bookmark, "Saved", "Saved queries of this project")
                    .selected(list_shown && self.show_saved)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_list(true, cx))),
            )
            .child(
                action("history", DIcon::Clock, "History", "Executed queries (⌘Y)")
                    .selected(list_shown && !self.show_saved)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_list(false, cx))),
            )
            .into_any_element()
    }

    // ---- editor ----------------------------------------------------------------------------

    fn render_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let prompt = self.prompt.is_some().then(|| self.render_prompt(window, cx));
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(
                div()
                    .size_full()
                    .pt(u(6.))
                    .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                        crate::data_sql::tab_accepts_completion(&this.editor, window, cx);
                    }))
                    .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                        if this.recall(true, window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                        if this.recall(false, window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                        if this.running.is_some() && !this.editor.read(cx).completion_menu_state().open {
                            this.stop(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(Editor::new(&self.editor).appearance(false).bordered(false).h(relative(1.)).text_size(u(13.5))),
            )
            .children(prompt)
            .into_any_element()
    }

    /// The prompt box over the rows the editor keeps free for it. Placed while drawing, so it
    /// follows the text when the editor scrolls; kept in view when its line is not.
    fn render_prompt(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(p) = &self.prompt else { return div().into_any_element() };
        let gap = p.gap.get();
        let mut el = self.render_prompt_box(p, window, cx);
        let (editor, weak) = (self.editor.clone(), cx.entity().downgrade());
        canvas(
            move |bounds, window, cx| {
                let place = |s: &EditorState| {
                    let line_h = s.line_height().unwrap_or(px(20.));
                    let row = s.row_bounds(gap.line);
                    let hidden_above = s.visible_row_range().is_some_and(|r| gap.line < r.start);
                    (line_h, row, hidden_above, s.input_bounds().left() + s.line_number_width())
                };
                let (line_h, row, hidden_above, left) = place(editor.read(cx));
                let left = left.max(bounds.left()) + px(4.);
                let width = (bounds.right() - left - px(16.)).min(PROMPT_W).max(px(200.));
                let size = el.layout_as_root(size(width.into(), AvailableSpace::MinContent), window, cx);
                let rows = ((size.height + PROMPT_GAP * 2.) / line_h).ceil() as usize;
                if rows != gap.rows {
                    window.defer(cx, move |_, cx| {
                        weak.update(cx, |this, cx| this.set_prompt_rows(rows, cx)).ok();
                    });
                }
                let free = line_h * gap.rows as f32;
                let top = match row {
                    Some(r) if gap.above => r.top() - free,
                    Some(r) => r.bottom(),
                    None if hidden_above => bounds.top(),
                    None => bounds.bottom(),
                };
                let top = (top + (free - size.height) / 2.).min(bounds.bottom() - size.height - PROMPT_GAP).max(bounds.top() + PROMPT_GAP);
                el.prepaint_at(point(left, top), window, cx);
                el
            },
            |_, mut el, window, cx| el.paint(window, cx),
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

    fn render_prompt_box(&self, p: &AiPrompt, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let running = p.running();
        let empty = p.input.read(cx).value().trim().is_empty();
        let focused = p.input.read(cx).focus_handle(cx).is_focused(window);
        let hint = if p.edit { "How should this query change?" } else { "Describe the query you need" };
        let mode = |id: &'static str, label: &'static str, on: bool, edit: bool| {
            Button::new(id).xsmall().ghost().label(label).selected(on).disabled(running).on_click(cx.listener(move |this, _, window, cx| this.set_prompt_edit(edit, window, cx)))
        };
        let modes = p.target.is_some().then(|| h_flex().flex_none().ml(u(-4.)).gap_0p5().child(mode("prompt-edit", "Change query", p.edit, true)).child(mode("prompt-new", "New query", !p.edit, false)));
        let input = h_flex()
            .h(u(34.))
            .pl(u(10.))
            .pr(u(6.))
            .gap_1p5()
            .items_center()
            .child(Icon::new(DIcon::Sparkles).small().text_color(theme.primary))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h(u(22.))
                    .overflow_hidden()
                    // the editor's own placeholder can't change with the mode
                    .when(empty, |el| {
                        el.child(div().absolute().top_0().left(u(8.)).h_full().flex().items_center().text_size(u(13.5)).text_color(theme.muted_foreground.opacity(0.7)).child(hint))
                    })
                    .child(Editor::new(&p.input).xsmall().appearance(false).bordered(false).p_0().w_full().h(u(22.)).font_family(theme.font_family.clone()).text_size(u(13.5))),
            )
            .child(data_ui::icon_button("prompt-close", DIcon::X, "Close (Esc)").xsmall().on_click(cx.listener(|this, _, window, cx| this.close_prompt(window, cx))));
        let footer = h_flex().min_h(u(28.)).pl(u(10.)).pr(u(6.)).py(u(3.)).gap_2().items_center().border_t_1().border_color(theme.border).text_size(u(12.)).text_color(theme.muted_foreground);
        let footer = match &p.state {
            PromptState::Idle => footer.children(modes).child(div().flex_1().min_w_0().truncate().child("↵ send · @ table · esc close")),
            PromptState::Running { status, .. } => footer
                .child(Spinner::new().xsmall().color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().truncate().child(format!("{}…", status.trim_end_matches(['…', '.']))))
                .child(Button::new("prompt-stop").xsmall().ghost().label("Stop").tooltip("Stop (Esc)").on_click(cx.listener(|this, _, _, cx| this.cancel_prompt(cx)))),
            PromptState::Message { text, error: true } => footer.child(div().id("prompt-error").flex_1().min_w_0().max_h(u(120.)).overflow_y_scroll().text_color(theme.red_light).child(text.clone())),
            PromptState::Message { text, error: false } => footer.child(
                div()
                    .id("prompt-answer")
                    .flex_1()
                    .min_w_0()
                    .max_h(u(160.))
                    .overflow_y_scroll()
                    .text_size(u(13.))
                    .text_color(theme.foreground)
                    .child(TextView::markdown("prompt-text", text.clone()).style(data_ui::md_style(cx)).selectable(true)),
            ),
        };
        v_flex()
            .id("ai-prompt")
            .occlude()
            .w_full()
            .rounded(u(6.))
            .border_1()
            .border_color(if focused { theme.primary.opacity(0.55) } else { theme.border })
            .bg(theme.popover)
            .cursor_default()
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                let menu = this.prompt.as_ref().is_some_and(|p| p.input.read(cx).completion_menu_state().open);
                if !menu {
                    this.escape_prompt(window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                if let Some(input) = this.prompt.as_ref().map(|p| p.input.clone()) {
                    crate::data_sql::tab_accepts_completion(&input, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(input)
            .child(footer)
            .into_any_element()
    }

    // ---- history ---------------------------------------------------------------------------

    fn render_history(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let scope = |id: &'static str, label: &'static str, tip: &'static str, s: HistoryScope| {
            Button::new(id).xsmall().ghost().label(label).tooltip(tip).selected(self.scope == s).on_click(cx.listener(move |this, _, _, cx| this.set_scope(s, cx)))
        };
        let now = now_secs();
        let saved = self.saved_queries(cx);
        let executed = |h: &HistoryItem| {
            let failed = !h.error.is_empty();
            let what = if failed { h.error.lines().next().unwrap_or("").to_string() } else { h.summary.clone() };
            let meta = [what, ago(h.at, now)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            // an executed query that is saved too shows its name
            let saved = saved.iter().find(|(q, _)| same_query(q, &self.conn_id, &h.sql)).map(|(q, _)| (q.id.clone(), q.name.clone()));
            HistoryRow { saved, sql: h.sql.clone(), meta, failed }
        };
        let search = self.search.read(cx).value();
        let found = |name: &str, sql: &str| matches_search(&search, name, sql);
        // newest first
        let items: Vec<HistoryRow> = match self.scope {
            _ if self.show_saved => saved
                .iter()
                .filter(|(q, _)| found(&q.name, &q.sql))
                .map(|(q, conn)| HistoryRow { saved: Some((q.id.clone(), q.name.clone())), sql: q.sql.clone(), meta: conn.clone(), failed: false })
                .collect(),
            HistoryScope::Console => self.history.iter().rev().map(executed).filter(|r| found(r.saved.as_ref().map_or("", |s| &s.1), &r.sql)).collect(),
            HistoryScope::Connection => self.conn_history.iter().map(executed).collect(),
        };
        let empty_text = if !search.trim().is_empty() {
            "No queries match."
        } else if self.show_saved {
            "Queries you save (⌘S) are kept here. Click one to put it in the editor."
        } else {
            "Queries you run are kept here. Click one to put it back."
        };
        let busy = self.running.is_some();
        let weak = cx.entity().downgrade();
        let empty = items.is_empty();
        let rows: Vec<AnyElement> = items
            .into_iter()
            .enumerate()
            .map(|(i, HistoryRow { saved, sql, meta, failed })| {
                let hover = theme.list_hover;
                let (put, run, menu_sql) = (sql.clone(), sql.clone(), sql.clone());
                let (saved_id, name) = saved.unzip();
                let weak = weak.clone();
                let group = SharedString::from(format!("hist-{i}"));
                v_flex()
                    .id(("hist", i))
                    .group(group.clone())
                    .relative()
                    .w_full()
                    .px(u(12.))
                    .py(u(7.))
                    .gap(u(2.))
                    .border_b_1()
                    .border_color(theme.border.opacity(0.6))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .children(name.map(|n| div().w_full().pb(u(1.)).truncate().text_size(u(14.)).font_weight(FontWeight::MEDIUM).child(n)))
                    .child(div().w_full().line_clamp(2).text_ellipsis().font_family(theme.mono_font_family.clone()).text_size(u(12.)).opacity(0.7).child(data_sql::one_line_sql(self.driver, &sql, cx)))
                    .when(!meta.is_empty(), |el| {
                        el.child(div().w_full().truncate().text_size(u(11.5)).text_color(if failed { theme.red_light } else { theme.muted_foreground }).child(meta))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.put_back(&put, window, cx)))
                    .when(!busy, |el| {
                        el.child(
                            div().absolute().top(u(4.)).right(u(6.)).rounded(u(4.)).bg(theme.popover).invisible().group_hover(group, |s| s.visible()).child(
                                data_ui::icon_button(("hist-run", i), DIcon::Play, "Put back and run").xsmall().on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.put_back(&run, window, cx);
                                    this.run_sql(run.clone(), false, window, cx);
                                })),
                            ),
                        )
                    })
                    .context_menu(move |menu, _, cx| history_menu(menu, weak.clone(), saved_id.clone(), menu_sql.clone(), cx))
                    .into_any_element()
            })
            .collect();
        v_flex()
            .relative()
            .w(layout::size_of(Pane::History, window, cx))
            .min_w(Pane::History.min())
            .h_full()
            .when(!self.show_saved, |el| {
                el.child(
                    h_flex()
                        .h(u(34.))
                        .flex_none()
                        .px(u(6.))
                        .gap_0p5()
                        .items_center()
                        .child(scope("hist-console", "This console", "Queries executed in this console", HistoryScope::Console))
                        .child(scope("hist-conn", "All", "Queries executed on this connection", HistoryScope::Connection))
                        .child(div().flex_1())
                        .when(!empty, |el| el.child(data_ui::icon_button("hist-clear", DIcon::Trash, "Clear history…").xsmall().on_click(cx.listener(|this, _, window, cx| this.clear_history(window, cx))))),
                )
            })
            .child(
                h_flex().h(u(34.)).flex_none().px(u(6.)).items_center().border_b_1().border_color(theme.border).child(
                    Input::new(&self.search).small().appearance(false).cleanable(true).prefix(Icon::new(DIcon::Search).size(u(13.)).text_color(theme.muted_foreground)),
                ),
            )
            .child(
                v_flex()
                    .id("hist-list")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.history_scroll)
                    .when(empty, |el| el.child(div().p(u(12.)).text_size(u(12.5)).child(data_ui::muted(empty_text, cx))))
                    .children(rows),
            )
            .child(layout::divider(Pane::History))
            .into_any_element()
    }

    // ---- results ---------------------------------------------------------------------------

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let running = self.running.is_some();
        let centered = |el: Div| div().size_full().flex().items_center().justify_center().child(el);
        let Some(out) = &self.output else {
            return if running {
                centered(h_flex().gap_2().items_center().child(Spinner::new().small().color(theme.muted_foreground)).child(data_ui::muted("Running…", cx))).into_any_element()
            } else {
                centered(data_ui::muted("Results show here. ⌘↵ runs the statement at the cursor.", cx)).into_any_element()
            };
        };
        let body = if let Some((error, sql)) = out.shown_error() {
            self.render_error(error, sql, out, cx)
        } else {
            match out.entries.get(out.active) {
                Some(ResultEntry { grid: Some(grid), .. }) => div().size_full().child(grid.clone()).into_any_element(),
                Some(e) => h_flex()
                    .p_3()
                    .gap_1p5()
                    .items_center()
                    .text_size(u(13.5))
                    .text_color(theme.green)
                    .child(Icon::new(DIcon::Check).small())
                    .child(result_summary(&e.result))
                    .into_any_element(),
                None => div().into_any_element(),
            }
        };
        v_flex()
            .size_full()
            .children(self.render_results_header(out, cx))
            // the old rows stay, dimmed, until the new ones are there
            .child(div().flex_1().min_h_0().w_full().when(running, |el| el.opacity(0.45)).child(body))
            .into_any_element()
    }

    /// Result tabs (more than one statement ran), the summary and what to do with the rows.
    fn render_results_header(&self, out: &Output, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let entry = out.entries.get(out.active)?;
        let rows = entry.grid.is_some();
        let tabs = (out.entries.len() > 1).then(|| {
            h_flex().id("result-tabs").flex_shrink_1().min_w_0().overflow_x_scroll().gap_0p5().children(out.entries.iter().enumerate().map(|(i, e)| {
                Button::new(("result", i))
                    .small()
                    .ghost()
                    .flex_none()
                    .when(!e.result.error.is_empty(), |b| b.icon(Icon::new(DIcon::Alert).text_color(theme.red_light)))
                    .label(format!("{} {}", i + 1, e.label))
                    .selected(i == out.active)
                    .on_click(cx.listener(move |this, _, _, cx| this.show_result(i, cx)))
            }))
        });
        let summary = if entry.result.error.is_empty() { result_summary(&entry.result) } else { String::new() };
        let weak = cx.entity().downgrade();
        let pager = (rows && entry.pageable)
            .then(|| {
                let weak = weak.clone();
                data_ui::result_pager(&entry.result, self.page_size, self.running.is_some(), cx, move |offset, size, window, cx| {
                    weak.update(cx, |this, cx| this.show_page(offset, size, window, cx)).ok();
                })
            })
            .flatten();
        let cut = rows && entry.result.has_more && pager.is_none();
        let header = h_flex()
            .h(u(38.))
            .flex_none()
            .px_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .children(tabs)
            .child(div().flex_none().px_1().text_size(u(13.)).text_color(theme.muted_foreground).child(summary))
            .when(cut, |el| el.child(div().flex_none().text_size(u(13.)).text_color(theme.yellow).child(format!("first {} rows", data_ui::fmt_count(entry.result.rows.len() as i64)))))
            .children(pager)
            .when(entry.pageable && count_query(self.driver, &entry.result).is_some(), |el| {
                el.child(data_ui::count_button(self.running.is_some()).on_click(cx.listener(|this, _, window, cx| this.count_rows(window, cx))))
            })
            .when(self.running.is_some(), |el| el.child(Spinner::new().small().color(theme.muted_foreground)))
            .child(div().flex_1());
        let header = if rows {
            header
                .child(
                    data_ui::icon_button("value-panel", DIcon::PanelBottom, "Value panel (Space)")
                        .selected(layout::visible(Pane::Value, cx))
                        .on_click(|_, _, cx| layout::toggle(Pane::Value, cx)),
                )
                .child(
                    Button::new("open-tab")
                        .small()
                        .ghost()
                        .icon(Icon::new(DIcon::External))
                        .label("Open in tab")
                        .on_click(cx.listener(|this, _, _, cx| this.open_result(cx))),
                )
                .child(Button::new("copy-as").small().ghost().icon(Icon::new(DIcon::Copy)).label("Copy as").dropdown_menu(move |menu, _, _| {
                    let mut menu = menu;
                    for (label, f) in [("TSV", CopyFormat::Tsv), ("CSV", CopyFormat::Csv), ("JSON", CopyFormat::Json), ("Markdown", CopyFormat::Markdown)] {
                        let weak = weak.clone();
                        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                            weak.update(cx, |this, cx| this.copy_result(f, window, cx)).ok();
                        }));
                    }
                    menu
                }))
                .child(
                    Button::new("export")
                        .small()
                        .ghost()
                        .icon(Icon::new(DIcon::Download))
                        .label("Export")
                        .on_click(cx.listener(|this, _, window, cx| this.export_result(window, cx))),
                )
        } else {
            header
        };
        Some(header.into_any_element())
    }

    fn render_error(&self, error: &str, sql: &str, out: &Output, cx: &mut Context<Self>) -> AnyElement {
        if out.canceled {
            return div().p_3().child(data_ui::muted(error.to_string(), cx)).into_any_element();
        }
        let busy = self.running.is_some();
        let (sql, message) = (sql.to_string(), error.to_string());
        let button = if out.entries.is_empty() && is_password_error(error) {
            Some(Button::new("connect").small().icon(Icon::new(DIcon::Play)).label("Connect…").disabled(busy).on_click(cx.listener(move |this, _, window, cx| this.connect_and_retry(sql.clone(), window, cx))))
        } else if error.starts_with("connection is read-only") {
            None
        } else {
            Some(
                Button::new("fix")
                    .small()
                    .icon(Icon::new(DIcon::Wand))
                    .label("Fix with AI")
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, window, cx| this.fix(sql.clone(), message.clone(), window, cx))),
            )
        };
        v_flex()
            .id("result-error")
            .size_full()
            .overflow_y_scroll()
            .p_2()
            .gap_2()
            .child(data_ui::error_box(error.to_string(), cx))
            .children(button.map(|b| h_flex().child(b)))
            .into_any_element()
    }
}

/// Errors that need a password, not a SQL fix ("connection … needs a password"). Raised before
/// any statement is sent; "Connect…" then runs the SQL again.
/// A query in the history list.
struct HistoryRow {
    /// (id, name) when it is a saved query.
    saved: Option<(String, String)>,
    sql: String,
    meta: String,
    failed: bool,
}

/// Right-click menu of a query in the history list. An executed query gets a name by saving it.
fn history_menu(menu: PopupMenu, view: WeakEntity<ConsoleView>, saved_id: Option<String>, sql: String, cx: &App) -> PopupMenu {
    let label = if saved_id.is_some() { "Rename…" } else { "Name…" };
    let new_query = {
        let sql = sql.clone();
        move |cx: &App| view.read_with(cx, |this, _| this.new_saved(String::new(), sql.clone())).ok()
    };
    let rename = {
        let (id, new_query) = (saved_id.clone(), new_query.clone());
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| match &id {
            Some(id) => saved_queries::rename(id, window, cx),
            None => {
                if let Some(q) = new_query(cx) {
                    saved_queries::save_new(q, None, window, cx);
                }
            }
        }
    };
    let ai_name = {
        let id = saved_id.clone().unwrap_or_default();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            if let Some(q) = new_query(cx) {
                saved_queries::ai_name(SavedQuery { id: id.clone(), ..q }, window, cx);
            }
        }
    };
    let copy = sql.clone();
    shell_menu::menu(menu)
        .item(shell_menu::item(label).icon(Icon::new(Lucide("pencil"))).on_click(rename))
        .when(state::settings(cx).ai_enabled, |m| m.item(shell_menu::item("Name with AI").icon(Icon::new(Lucide("sparkles"))).on_click(ai_name)))
        .item(shell_menu::item("Copy SQL").icon(Icon::new(Lucide("clipboard-copy"))).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))))
        .when_some(saved_id.clone(), |m, id| {
            m.separator().item(shell_menu::item("Delete saved query…").icon(Icon::new(Lucide("trash"))).danger().on_click(move |_, window, cx| saved_queries::delete(&id, window, cx)))
        })
}

fn is_password_error(msg: &str) -> bool {
    msg.contains("needs a password") || msg.contains("password of") && msg.contains("is not saved")
}
