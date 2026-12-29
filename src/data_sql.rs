//! SQL editing helpers shared by the table filter bar and the console: schema-aware
//! completion (columns, tables, keywords, `@table` mentions) and editor constructors.
//! OWNER: data agent.
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use dbviewer_core::{Driver, SchemaIndex, sqltext};
use gpui::*;
use gpui_component::ActiveTheme as _;
use gpui_component::input::{
    CompletionProvider, EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter, Rope, RopeExt as _,
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit, Range as LspRange,
    TextEdit,
};

/// What the completion knows about the schema. Shared and updated in place.
#[derive(Default)]
pub struct SqlContext {
    pub driver: Driver,
    pub index: Option<SchemaIndex>,
    /// Columns of the table being filtered (offered first, without a table prefix).
    pub focus_table: Option<String>,
    /// Offer SQL completions (false = only `@table` mentions, e.g. the console's AI prompt).
    pub sql: bool,
    /// Offer `@table` mentions.
    pub mentions: bool,
    /// (connection, schema) of the latest `load_index` request.
    pub index_for: Option<(String, String)>,
}

pub type SharedSqlContext = Rc<RefCell<SqlContext>>;

pub fn new_context(driver: Driver, sql: bool, mentions: bool) -> SharedSqlContext {
    Rc::new(RefCell::new(SqlContext { driver, sql, mentions, ..Default::default() }))
}

pub struct SqlCompletion {
    pub ctx: SharedSqlContext,
}

/// The text completion inserts for a table or column name: bare when that is valid SQL,
/// quoted for the dialect otherwise (spaces, uppercase on Postgres, keywords like `order`).
fn insert_ident(driver: Driver, name: &str) -> String {
    let plain = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !(driver == Driver::Postgres && name.chars().any(|c| c.is_ascii_uppercase()))
        && !sqltext::keywords(driver).iter().any(|k| k.eq_ignore_ascii_case(name));
    if plain { name.to_string() } else { sqltext::quote_ident(driver, name) }
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Byte offset where the identifier (optionally `table.` qualified or `@`-prefixed) before
/// `offset` starts.
fn word_start(text: &str, offset: usize) -> usize {
    let before = &text[..offset];
    let mut start = offset;
    for (i, c) in before.char_indices().rev() {
        if is_ident(c) || c == '.' || c == '@' {
            start = i;
            if c == '@' {
                break;
            }
        } else {
            break;
        }
    }
    start
}

fn item(label: String, kind: CompletionItemKind, detail: Option<String>, new_text: String, range: LspRange) -> CompletionItem {
    CompletionItem {
        label,
        kind: Some(kind),
        detail,
        text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text })),
        ..Default::default()
    }
}

impl SqlCompletion {
    fn items(&self, text: &str, offset: usize) -> Vec<CompletionItem> {
        let offset = offset.min(text.len());
        if !text.is_char_boundary(offset) {
            return vec![];
        }
        let start = word_start(text, offset);
        let word = &text[start..offset];
        if word.is_empty() {
            return vec![];
        }
        let rope = Rope::from(text);
        let range = LspRange { start: rope.offset_to_position(start), end: rope.offset_to_position(offset) };
        let ctx = self.ctx.borrow();
        let mut out = Vec::new();
        let tables = ctx.index.as_ref().map(|i| i.tables.as_slice()).unwrap_or(&[]);

        if let Some(q) = word.strip_prefix('@') {
            if !ctx.mentions {
                return vec![];
            }
            let q = q.to_lowercase();
            let mut hits: Vec<_> = tables.iter().filter(|t| t.name.to_lowercase().contains(&q)).collect();
            hits.sort_by_key(|t| (!t.name.to_lowercase().starts_with(&q), t.name.len()));
            for t in hits.into_iter().take(40) {
                out.push(item(
                    format!("@{}", t.name),
                    CompletionItemKind::CLASS,
                    Some(format!("{} columns", t.columns.len())),
                    format!("@{} ", t.name),
                    range,
                ));
            }
            return out;
        }
        if !ctx.sql {
            return vec![];
        }
        let lower = word.to_lowercase();
        if let Some((tq, cq)) = lower.split_once('.') {
            // table.column
            if let Some(t) = tables.iter().find(|t| t.name.to_lowercase() == tq) {
                let prefix = &word[..word.find('.').unwrap_or(0) + 1];
                for (c, ty) in t.columns.iter().zip(t.types.iter().chain(std::iter::repeat(&String::new()))) {
                    if c.to_lowercase().starts_with(cq) {
                        out.push(item(c.clone(), CompletionItemKind::FIELD, Some(ty.clone()), format!("{prefix}{}", insert_ident(ctx.driver, c)), range));
                    }
                }
            }
            return out;
        }
        let mut seen = std::collections::HashSet::new();
        // Columns of the focus table first.
        if let Some(ft) = &ctx.focus_table {
            if let Some(t) = tables.iter().find(|t| &t.name == ft) {
                for (c, ty) in t.columns.iter().zip(t.types.iter().chain(std::iter::repeat(&String::new()))) {
                    if c.to_lowercase().starts_with(&lower) && seen.insert(c.clone()) {
                        out.push(item(c.clone(), CompletionItemKind::FIELD, Some(ty.clone()), insert_ident(ctx.driver, c), range));
                    }
                }
            }
        }
        // Tables.
        for t in tables {
            if t.name.to_lowercase().starts_with(&lower) && seen.insert(t.name.clone()) {
                out.push(item(t.name.clone(), CompletionItemKind::CLASS, Some("table".into()), insert_ident(ctx.driver, &t.name), range));
            }
        }
        // Columns of tables mentioned in the text (or all, when the index is small).
        let text_lower = text.to_lowercase();
        let all = tables.len() <= 30;
        for t in tables {
            if Some(&t.name) == ctx.focus_table.as_ref() {
                continue;
            }
            if !all && !text_lower.contains(&t.name.to_lowercase()) {
                continue;
            }
            for (c, ty) in t.columns.iter().zip(t.types.iter().chain(std::iter::repeat(&String::new()))) {
                if c.to_lowercase().starts_with(&lower) && seen.insert(c.clone()) {
                    out.push(item(c.clone(), CompletionItemKind::FIELD, Some(format!("{} · {}", t.name, ty)), insert_ident(ctx.driver, c), range));
                }
            }
            if out.len() > 80 {
                break;
            }
        }
        // Keywords.
        if word.len() >= 2 {
            for kw in sqltext::keywords(ctx.driver) {
                if kw.to_lowercase().starts_with(&lower) && !kw.eq_ignore_ascii_case(word) {
                    let insert = if word.chars().all(|c| c.is_lowercase() || !c.is_alphabetic()) { kw.to_lowercase() } else { kw.to_string() };
                    out.push(item(kw.to_string(), CompletionItemKind::KEYWORD, None, insert, range));
                }
            }
        }
        out.truncate(60);
        // Nothing to offer when the only hit is exactly what's typed.
        if out.len() == 1 && out[0].label.eq_ignore_ascii_case(word) {
            out.clear();
        }
        out
    }
}

impl CompletionProvider for SqlCompletion {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let s = text.to_string();
        Task::ready(Ok(CompletionResponse::Array(self.items(&s, offset))))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        !new_text.is_empty() && new_text.chars().count() <= 2 && new_text.chars().all(|c| is_ident(c) || c == '.' || c == '@')
    }
}

/// Colors a WHERE condition or ORDER BY list. The editor's own SQL grammar only knows whole
/// statements and leaves such a fragment uncolored.
struct FragmentHighlighter {
    ctx: SharedSqlContext,
    text: String,
}

/// The theme's syntax name for a part: the color the console gives it.
fn syntax_name(part: sqltext::SqlPart) -> &'static str {
    use sqltext::SqlPart as P;
    match part {
        P::Keyword => "keyword",
        P::Modifier => "attribute",
        P::Boolean => "boolean",
        P::Type => "type",
        P::Function => "function",
        P::Str => "string",
        P::Number => "number",
        P::Operator => "operator",
        P::Bracket => "punctuation.bracket",
        P::Delimiter => "punctuation.delimiter",
        P::Comment => "comment",
    }
}

/// The start of `sql` on one line (whitespace collapsed) with its colored parts, for lists.
fn one_line(driver: Driver, sql: &str) -> (String, Vec<(Range<usize>, sqltext::SqlPart)>) {
    /// More than a list row shows; the lists are drawn on every keystroke.
    const MAX: usize = 400;
    let sql = sql.trim();
    let sql = sql.char_indices().nth(MAX).map_or(sql, |(i, _)| &sql[..i]);
    // colored before collapsing: a `--` comment ends at its line break
    let mut parts = sqltext::statement_parts(driver, sql);
    let mut out = String::with_capacity(sql.len());
    // the length of `out` at every byte of `sql`
    let mut at = vec![0; sql.len() + 1];
    for (i, c) in sql.char_indices() {
        at[i] = out.len();
        if !c.is_whitespace() {
            out.push(c);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    at[sql.len()] = out.len();
    for (r, _) in &mut parts {
        *r = at[r.start]..at[r.end];
    }
    (out, parts)
}

/// `sql` on one line in the editor's colors, for lists.
pub fn one_line_sql(driver: Driver, sql: &str, cx: &App) -> StyledText {
    let theme = &cx.theme().highlight_theme;
    let (text, parts) = one_line(driver, sql);
    let styles: Vec<_> = parts.into_iter().filter(|(r, _)| !r.is_empty()).filter_map(|(r, part)| Some((r, theme.style(syntax_name(part))?))).collect();
    StyledText::new(text).with_highlights(styles)
}

impl InputHighlighter for FragmentHighlighter {
    fn language(&self) -> SharedString {
        "sql".into()
    }

    fn update(&mut self, _edit: Option<InputEdit>, text: &Rope, _folding: bool, _window: &mut Window, _cx: &mut Context<EditorState>) {
        self.text = text.to_string();
    }

    fn styles(&self, range: &Range<usize>, resolver: &dyn HighlightStyleResolver) -> Vec<(Range<usize>, HighlightStyle)> {
        let mut out = Vec::new();
        let mut pos = range.start;
        for (r, part) in sqltext::fragment_parts(self.ctx.borrow().driver, &self.text) {
            let (start, end) = (r.start.max(pos), r.end.min(range.end));
            if start >= end {
                continue;
            }
            if start > pos {
                out.push((pos..start, HighlightStyle::default()));
            }
            out.push((start..end, resolver.style(syntax_name(part)).unwrap_or_default()));
            pos = end;
        }
        if pos < range.end {
            out.push((pos..range.end, HighlightStyle::default()));
        }
        out
    }

    fn fold_ranges(&self, _text: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

/// A single-line SQL input (WHERE / ORDER BY): highlighted, Enter submits, completion.
pub fn line_editor(placeholder: &str, ctx: &SharedSqlContext, window: &mut Window, cx: &mut App) -> Entity<EditorState> {
    let placeholder = placeholder.to_string();
    let ctx = ctx.clone();
    cx.new(|cx| {
        let mut st = EditorState::new(window, cx)
            .language("sql")
            .line_number(false)
            .folding(false)
            .soft_wrap(false)
            .indent_guides(false)
            .submit_on_enter(true)
            .active_line_only_when_focused(true)
            .scroll_beyond_last_line(None)
            .searchable(false)
            .placeholder(placeholder);
        let hl_ctx = ctx.clone();
        st.set_highlighter_factory(
            Rc::new(move |_| Some(Box::new(FragmentHighlighter { ctx: hl_ctx.clone(), text: String::new() }) as Box<dyn InputHighlighter>)),
            cx,
        );
        st.lsp_mut().completion_provider = Some(Rc::new(SqlCompletion { ctx }));
        st
    })
}

/// Tab accepts the open completion (like ↵), as in code editors. Call from a wrapper's
/// `capture_action::<IndentInline>` (Tab's action); returns true (and stops it) when it did.
pub fn tab_accepts_completion(editor: &Entity<EditorState>, window: &mut Window, cx: &mut App) -> bool {
    if !editor.read(cx).completion_menu_state().open {
        return false;
    }
    let action = gpui_component::input::Enter { secondary: false, shift: false };
    let done = editor.update(cx, |s, cx| s.route_overlay_action(Box::new(action), window, cx));
    if done {
        cx.stop_propagation();
    }
    done
}

/// Loads the schema index into a context (background). A result for another connection or
/// schema than the context's latest request (fast navigation) is dropped.
pub fn load_index(ctx: &SharedSqlContext, conn_id: String, schema: String, cx: &mut App) {
    let ctx = ctx.clone();
    let key = (conn_id.clone(), schema.clone());
    ctx.borrow_mut().index_for = Some(key.clone());
    let task = crate::state::run(cx, move |core| core.schema_index(&conn_id, &schema, false));
    cx.spawn(async move |_| {
        if let Ok(index) = task.await {
            let mut c = ctx.borrow_mut();
            if c.index_for.as_ref() == Some(&key) {
                c.index = Some(index);
            }
        }
    })
    .detach();
}

/// Whether a WHERE-input text reads like prose rather than a SQL condition.
pub fn where_is_prose(text: &str, columns: &[String]) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    if t.ends_with('?') {
        return true;
    }
    if t.contains(['=', '<', '>', '(', ')', '\'', '"', '`', '%']) {
        return false;
    }
    let lower = t.to_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    const OPS: [&str; 12] = ["like", "ilike", "in", "is", "between", "regexp", "rlike", "not", "null", "exists", "and", "or"];
    let has_col = words.iter().any(|w| columns.iter().any(|c| c.eq_ignore_ascii_case(w.trim_matches(|c: char| !is_ident(c)))));
    let has_op = words.iter().any(|w| OPS.contains(w));
    if words.len() == 1 {
        return !has_col;
    }
    if has_col && has_op {
        return false;
    }
    words.len() >= 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn one_line_keeps_the_colors_in_place() {
        use sqltext::SqlPart::*;
        let colored = |s: &str| {
            let (text, parts) = one_line(Driver::Mysql, s);
            let parts = parts.into_iter().map(|(r, p)| (text[r].to_string(), p)).collect::<Vec<_>>();
            (text, parts)
        };
        let (text, parts) = colored("  SELECT -- é  all\n\n    'a  b'\nFROM t ");
        assert_eq!(text, "SELECT -- é all 'a b' FROM t");
        assert_eq!(parts, [("SELECT".into(), Keyword), ("-- é all".into(), Comment), ("'a b'".into(), Str), ("FROM".into(), Keyword)]);
        // cut off inside a string of multi-byte characters
        assert_eq!(colored(&format!("SELECT '{}'", "é".repeat(500))).1.len(), 2);
    }

    #[test]
    fn word_starts() {
        assert_eq!(word_start("select us", 9), 7);
        assert_eq!(word_start("a.b", 3), 0);
        assert_eq!(word_start("hi @ord", 7), 3);
    }

    #[test]
    fn prose_detection() {
        let cols = vec!["id".to_string(), "status".to_string(), "active".to_string()];
        assert!(!where_is_prose("id = 4", &cols));
        assert!(!where_is_prose("status in ('a')", &cols));
        assert!(!where_is_prose("active", &cols));
        assert!(!where_is_prose("status is not null", &cols));
        assert!(where_is_prose("orders from last week", &cols));
        assert!(where_is_prose("customers in amsterdam", &cols));
        assert!(where_is_prose("recent", &cols));
    }
}
