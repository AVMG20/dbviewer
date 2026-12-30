//! Console model: the saved document (editor text + executed queries), where statements go in
//! the editor, and small SQL text helpers. OWNER: data agent.
use std::ops::Range;

use dbviewer_core::{Driver, QueryResult, StatementRange, sqltext};
use gpui::{Entity, SharedString};
use serde::{Deserialize, Serialize};

use crate::grid::DataGrid;

/// Executed queries kept per console.
const MAX_HISTORY: usize = 200;

/// One result of a run (a statement can return rows, a row count or an error).
pub struct ResultEntry {
    /// "SELECT users", for the result tabs.
    pub label: SharedString,
    pub result: QueryResult,
    pub grid: Option<Entity<DataGrid>>,
    /// The schema it ran in: a `USE` in the script (or the picker since) changes the console's.
    pub schema: String,
    /// The other rows can be fetched by running the statement again (see `can_page`).
    pub pageable: bool,
    /// The grid's event subscription: dropped together with the result.
    pub _sub: Option<gpui::Subscription>,
}

/// An executed query of a console.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HistoryItem {
    pub sql: String,
    /// Unix seconds of the last run (0 = unknown).
    pub at: i64,
    /// "124 rows · 38 ms"
    pub summary: String,
    pub error: String,
}

// ---- persistence ---------------------------------------------------------------------------

/// A console tab as saved in ui_state (`rs:console:<conn>:<tab id>`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConsoleDoc {
    pub title: String,
    pub schema: String,
    /// The editor's text.
    pub sql: String,
    /// Executed queries, oldest first.
    pub history: Vec<HistoryItem>,
    /// Ids of the saved queries put into this console, the last one at the end.
    pub linked: Vec<String>,
}

pub fn console_key(conn_id: &str, id: &str) -> String {
    format!("rs:console:{conn_id}:{id}")
}

/// Key of the chat-style thread older versions saved for a console tab.
pub fn thread_key(conn_id: &str, id: &str) -> String {
    format!("rs:thread:{conn_id}:{id}")
}

/// Opens a chat-style thread as a console: the SQL that ran becomes its history, the last SQL
/// goes into the editor.
pub fn doc_from_thread(thread: &serde_json::Value) -> ConsoleDoc {
    let text = |v: &serde_json::Value, key: &str| v.get(key).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let mut doc = ConsoleDoc { title: text(thread, "title"), schema: text(thread, "schema"), ..Default::default() };
    let at = text(thread, "updatedAt").parse().unwrap_or(0);
    for b in thread.get("blocks").and_then(|b| b.as_array()).into_iter().flatten() {
        let sql = text(b, "sql");
        if sql.is_empty() {
            continue;
        }
        let (ran, summary, error) = match b.get("type").and_then(|t| t.as_str()) {
            Some("sql") => (true, text(b, "summary"), text(b, "error")),
            Some("ai") => (b.get("run_summary").is_some_and(|v| v.is_string()) || b.get("run_error").is_some(), text(b, "run_summary"), text(b, "run_error")),
            _ => continue,
        };
        doc.sql = sql.clone();
        if ran {
            push_history(&mut doc.history, HistoryItem { sql, at, summary, error });
        }
    }
    doc
}

/// Adds an executed query as the newest one; running the same SQL again moves it up.
pub fn push_history(history: &mut Vec<HistoryItem>, mut item: HistoryItem) {
    item.sql = item.sql.trim().trim_end_matches(';').trim_end().to_string();
    history.retain(|h| h.sql != item.sql);
    history.push(item);
    if history.len() > MAX_HISTORY {
        history.drain(..history.len() - MAX_HISTORY);
    }
}

/// Whether a query matches the search above the history: every word is in its name or SQL.
pub fn matches_search(search: &str, name: &str, sql: &str) -> bool {
    let (name, sql) = (name.to_lowercase(), sql.to_lowercase());
    search.to_lowercase().split_whitespace().all(|w| name.contains(w) || sql.contains(w))
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Unix seconds of a "2026-11-17T10:02:49Z" timestamp (0 = not one).
pub fn parse_utc(s: &str) -> i64 {
    let n: Vec<i64> = s.trim_end_matches('Z').split(['-', 'T', ':']).filter_map(|p| p.parse().ok()).collect();
    let [y, m, d, h, min, sec] = n[..] else { return 0 };
    // days since the epoch (proleptic Gregorian, years starting in March)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    days * 86_400 + h * 3600 + min * 60 + sec
}

/// "just now", "5m ago", "3h ago", "2d ago" ("" = unknown time).
pub fn ago(at: i64, now: i64) -> String {
    if at <= 0 {
        return String::new();
    }
    match (now - at).max(0) {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

// ---- statements in the editor --------------------------------------------------------------

/// `sql` closed with a `;` (on its own line after a trailing line comment, which would hide it).
pub fn with_semicolon(driver: Driver, sql: &str) -> String {
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let n = sqltext::split_statements(driver, sql).len();
    let closed = format!("{sql};");
    if sqltext::split_statements(driver, &format!("{closed} select 1")).len() > n { closed } else { format!("{sql}\n;") }
}

/// The statement ⌘\ changes: the one the cursor is in or directly behind, on the same line.
/// `None` on a blank line outside a statement.
pub fn statement_near(driver: Driver, doc: &str, cursor: usize) -> Option<StatementRange> {
    let stmts = sqltext::split_statements(driver, doc);
    if let Some(s) = stmts.iter().find(|s| s.start <= cursor && cursor <= s.end) {
        return Some(s.clone());
    }
    let same_line = |a: usize, b: usize| !doc[a.min(b)..a.max(b)].contains('\n');
    let before = stmts.iter().rev().find(|s| s.end <= cursor).filter(|s| same_line(s.end, cursor));
    before.or_else(|| stmts.iter().find(|s| s.start >= cursor).filter(|s| same_line(cursor, s.start))).cloned()
}

/// Range of `sql` (a whole statement or a script) in `doc`; the last one when it is there more
/// than once.
pub fn find_statement(driver: Driver, doc: &str, sql: &str) -> Option<Range<usize>> {
    let sql = sql.trim().trim_end_matches(';').trim_end();
    if sqltext::split_statements(driver, sql).len() > 1 {
        return doc.rfind(sql).map(|i| i..i + sql.len());
    }
    sqltext::split_statements(driver, doc).iter().rev().find(|s| s.sql == sql).map(|s| s.start..s.end)
}

/// An edit that puts `sql` into `doc` as a statement of its own.
#[derive(Debug, PartialEq)]
pub struct Insertion {
    pub range: Range<usize>,
    pub text: String,
    /// Caret after the edit: the end of the new statement.
    pub caret: usize,
}

/// Puts `sql` on the blank line `at` is on, else after the statement `at` is in, with a blank
/// line around it and the statement before it closed.
pub fn insert_statement(driver: Driver, doc: &str, at: usize, sql: &str) -> Insertion {
    let mut at = at.min(doc.len());
    while !doc.is_char_boundary(at) {
        at -= 1;
    }
    let line_start = |p: usize| doc[..p].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = |p: usize| doc[p..].find('\n').map(|i| p + i).unwrap_or(doc.len());
    let stmts = sqltext::split_statements(driver, doc);
    let prev = stmts.iter().rev().find(|s| s.start <= at);
    let blank = doc[line_start(at)..line_end(at)].trim().is_empty() && !prev.is_some_and(|s| at < s.end);
    // the text from `from` to `to` is replaced
    let (from, to) = if blank {
        (line_start(at), line_end(at))
    } else {
        // behind the statement, its `;` and what else is on that line, but before a next statement
        let end = prev.map(|s| s.end).unwrap_or(at);
        let next = stmts.iter().find(|s| s.start >= end).map(|s| s.start).unwrap_or(doc.len());
        let semi = doc[end..next].find(';').map(|i| end + i + 1);
        let p = if next < line_end(end) { semi.unwrap_or(end) } else { line_end(semi.unwrap_or(end)) };
        (p, p)
    };
    let mut range = from..to;
    let mut text = String::new();
    if let Some(s) = prev.filter(|s| !doc[s.end..from].contains(';')) {
        range.start = s.end;
        text = format!(";{}", &doc[s.end..from]);
    }
    let before = format!("{}{text}", &doc[..range.start]);
    if !before.trim().is_empty() {
        let newlines = before.len() - before.trim_end_matches('\n').len();
        text.push_str(&"\n".repeat(2usize.saturating_sub(newlines)));
    }
    let body = with_semicolon(driver, sql);
    let caret = range.start + text.len() + body.trim_end_matches(';').trim_end().len();
    text.push_str(&body);
    let rest = &doc[to..];
    if !rest.trim().is_empty() {
        let newlines = rest.len() - rest.trim_start_matches('\n').len();
        text.push_str(&"\n".repeat(2usize.saturating_sub(newlines)));
    }
    Insertion { range, text, caret }
}

// ---- results -------------------------------------------------------------------------------

/// Rows per result page: the default and what the page size menu offers.
pub const RESULT_PAGE: u32 = 1000;
pub const RESULT_PAGES: [u32; 6] = [100, 250, 500, 1000, 5000, 10_000];

/// Which results of a run can be paged. Paging runs the statement again, so it must only read,
/// and nothing after it in the same run may have changed what it reads (a write, USE, SET).
pub fn can_page(driver: Driver, statements: &[&str]) -> Vec<bool> {
    let mut reads = true;
    let mut out: Vec<bool> = statements
        .iter()
        .rev()
        .map(|s| {
            reads = reads && sqltext::reads_only(driver, s);
            reads
        })
        .collect();
    out.reverse();
    out
}

/// "1,001–2,000", on the last page "2,001–2,345 of 2,345".
pub fn page_range(r: &QueryResult) -> String {
    use crate::data_ui::fmt_count;
    if r.rows.is_empty() {
        return "no more rows".into();
    }
    let range = format!("{}–{}", fmt_count(r.offset + 1), fmt_count(r.offset + r.rows.len() as i64));
    if r.total >= 0 { format!("{range} of {}", fmt_count(r.total)) } else { range }
}

/// The query that counts all rows of a result (`None` = they are known or can't be counted).
pub fn count_query(driver: Driver, r: &QueryResult) -> Option<String> {
    if !r.has_result_set || r.total >= 0 || !r.error.is_empty() {
        return None;
    }
    let columns: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    dbviewer_core::sqlparam::count_result(driver, &r.statement, &columns)
}

/// The number a count query returned.
pub fn counted(r: &QueryResult) -> Option<i64> {
    match r.rows.first()?.first()? {
        dbviewer_core::Value::Int { v } => Some(*v),
        _ => None,
    }
}

/// "124 rows · 38 ms" / "3 rows affected" / error.
pub fn result_summary(r: &QueryResult) -> String {
    if !r.error.is_empty() {
        return r.error.clone();
    }
    let ms = crate::data_ui::fmt_ms(r.duration_ms);
    if r.has_result_set {
        let more = if r.has_more { "+" } else { "" };
        format!("{}{} · {}", crate::data_ui::plural(r.rows.len() as i64, "row", "rows"), more, ms)
    } else if r.rows_affected >= 0 {
        format!("{} affected · {}", crate::data_ui::plural(r.rows_affected, "row", "rows"), ms)
    } else {
        format!("Done · {ms}")
    }
}

/// Console title from an AI prompt: the first few words.
pub fn title_from(prompt: &str) -> SharedString {
    let words: Vec<&str> = prompt.split_whitespace().filter(|w| !w.starts_with('/')).take(6).collect();
    let mut t = words.join(" ").trim_end_matches(['?', '.', '!', ',']).to_string();
    if t.chars().count() > 40 {
        t = t.chars().take(39).collect::<String>() + "…";
    }
    if let Some(first) = t.get(0..1) {
        t = first.to_uppercase() + &t[1..];
    }
    t.into()
}

/// `@table` mentions in a prompt.
pub fn mentions(prompt: &str) -> Vec<String> {
    let mut out = Vec::new();
    for w in prompt.split_whitespace() {
        if let Some(t) = w.strip_prefix('@') {
            let t: String = t.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.' || *c == '$').collect();
            let t = t.trim_end_matches('.').to_string();
            if !t.is_empty() && !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out
}

/// Top-level keyword positions of a SQL text (outside quotes, comments and parentheses).
fn top_level_words(sql: &str) -> Vec<(usize, String)> {
    let b = sql.as_bytes();
    let mut out = Vec::new();
    let (mut i, mut depth) = (0usize, 0i32);
    while i < b.len() {
        let c = b[i];
        match c {
            b'\'' | b'"' | b'`' => {
                let q = c;
                i += 1;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i += 1;
            }
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ if c.is_ascii_alphabetic() && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')) => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                if depth == 0 {
                    out.push((start, sql[start..i].to_ascii_lowercase()));
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// A plain single-table `SELECT … FROM t [WHERE …] [ORDER BY …] [LIMIT …]`: (table, schema,
/// where, order by). None for joins, aggregates, subqueries in FROM, unions, CTEs, ...
pub fn simple_select(sql: &str) -> Option<(String, String, String, String)> {
    let sql = sql.trim().trim_end_matches(';').trim();
    if sql.contains(';') {
        return None;
    }
    let words = top_level_words(sql);
    if words.first().map(|w| w.1.as_str()) != Some("select") {
        return None;
    }
    const BAD: [&str; 10] = ["join", "group", "having", "union", "intersect", "except", "distinct", "window", "into", "for"];
    if words.iter().any(|(_, w)| BAD.contains(&w.as_str())) {
        return None;
    }
    let pos = |kw: &str| words.iter().find(|(_, w)| w == kw).map(|(p, _)| *p);
    let from = pos("from")?;
    // Only `SELECT *` (or `t.*`): a table tab shows every column, so a column list or
    // expressions stay a result.
    // after the SELECT keyword, which a leading comment can move away from byte 0
    let cols = sql.get(words[0].0 + 6..from).unwrap_or("").trim();
    if !(cols == "*" || (cols.ends_with(".*") && !cols.contains([',', ' ', '(']))) {
        return None;
    }
    let after_from = from + 4;
    let w = pos("where");
    let o = words.iter().position(|(_, w)| w == "order").filter(|i| words.get(i + 1).is_some_and(|n| n.1 == "by")).map(|i| (words[i].0, words[i + 1].0 + 2));
    let l = pos("limit").or(pos("offset")).or(pos("fetch"));
    let ends: Vec<usize> = [w, o.map(|x| x.0), l].into_iter().flatten().collect();
    let from_end = ends.iter().copied().filter(|e| *e > after_from).min().unwrap_or(sql.len());
    let from_part = sql[after_from..from_end].trim();
    if from_part.is_empty() || from_part.contains([',', '(']) {
        return None;
    }
    // `schema.table [AS] alias` — an alias is fine as long as it isn't used (no dots in clauses).
    let mut it = from_part.split_whitespace();
    let name = it.next()?.to_string();
    let rest: Vec<&str> = it.collect();
    if rest.len() > 2 || (rest.len() == 2 && !rest[0].eq_ignore_ascii_case("as")) {
        return None;
    }
    let unq = |s: &str| s.trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']').to_string();
    let (schema, table) = match name.rsplit_once('.') {
        Some((s, t)) => (unq(s), unq(t)),
        None => (String::new(), unq(&name)),
    };
    let clause_end = |start: usize| ends.iter().copied().filter(|e| *e > start).min().unwrap_or(sql.len());
    let where_clause = w.map(|p| sql[p + 5..clause_end(p)].trim().to_string()).unwrap_or_default();
    let order_by = o.map(|(p, body)| sql[body..clause_end(p)].trim().to_string()).unwrap_or_default();
    if !rest.is_empty() {
        let alias = rest.last().unwrap().to_lowercase();
        let used = format!("{alias}.");
        if where_clause.to_lowercase().contains(&used) || order_by.to_lowercase().contains(&used) {
            return None;
        }
    }
    Some((table, schema, where_clause, order_by))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    const PG: Driver = Driver::Postgres;

    /// The document after inserting, with `|` at the caret.
    fn inserted(doc: &str, sql: &str) -> String {
        let at = doc.find('|').unwrap();
        let doc = doc.replace('|', "");
        let ins = insert_statement(PG, &doc, at, sql);
        let mut out = doc.clone();
        out.replace_range(ins.range, &ins.text);
        // it must be a statement of its own
        assert!(find_statement(PG, &out, sql).is_some(), "{out}");
        assert_eq!(sqltext::split_statements(PG, &out).len(), sqltext::split_statements(PG, &doc).len() + 1, "{out}");
        out.insert(ins.caret, '|');
        out
    }

    #[test]
    fn search_matches_every_word() {
        let hit = |search| matches_search(search, "Orders by Coupon", "SELECT * FROM sales_order");
        assert!(hit("") && hit("  ") && hit("coupon") && hit("SALES coupon") && hit("from sales"));
        assert!(!hit("coupon invoice"));
    }

    #[test]
    fn paging_results() {
        let my = |s: &[&str]| can_page(Driver::Mysql, s);
        assert_eq!(my(&[r"select * from t where sku like 'a\_b%'"]), [true]);
        assert_eq!(my(&["select * from t for update"]), [false]);
        assert_eq!(my(&["set @x = 1", "select @x"]), [false, true]);
        assert_eq!(my(&["select * from t", "use other", "select * from t"]), [false, false, true]);
        let page = |offset, n, total| page_range(&QueryResult { offset, total, rows: vec![vec![]; n], ..Default::default() });
        assert_eq!(page(1000, 1000, -1), "1,001–2,000");
        assert_eq!(page(2000, 345, 2345), "2,001–2,345 of 2,345");
        assert_eq!(page(2000, 0, -1), "no more rows");
    }

    #[test]
    fn inserting_statements() {
        assert_eq!(inserted("|", "select 1"), "select 1|;");
        assert_eq!(inserted("select 1|", "select 2;"), "select 1;\n\nselect 2|;");
        assert_eq!(inserted("select 1;|", "select 2"), "select 1;\n\nselect 2|;");
        assert_eq!(inserted("sel|ect 1;\nselect 3;", "select 2"), "select 1;\n\nselect 2|;\n\nselect 3;");
        assert_eq!(inserted("select 1\n\n|\n\nselect", "select 2"), "select 1\n\n|\n\nselect".replace('|', "") + ";\n\nselect 2|;");
        assert_eq!(inserted("select 1;\n\n|\n\nselect 3", "select 2"), "select 1;\n\nselect 2|;\n\nselect 3");
        assert_eq!(inserted("select 1;\n|", "select 2"), "select 1;\n\nselect 2|;");
        assert_eq!(inserted("select 1; -- one|", "select 2"), "select 1; -- one\n\nselect 2|;");
        assert_eq!(inserted("select 1| -- one", "select 2"), "select 1; -- one\n\nselect 2|;");
        assert_eq!(inserted("selec|t 1; select 3", "select 2"), "select 1;\n\nselect 2|;\n\n select 3");
        assert_eq!(inserted("-- notes|", "select 2"), "-- notes\n\nselect 2|;");
        assert_eq!(inserted("select 'é'|", "select 2"), "select 'é';\n\nselect 2|;");
    }

    #[test]
    fn semicolons() {
        assert_eq!(with_semicolon(PG, " select 1 ; "), "select 1;");
        assert_eq!(with_semicolon(PG, "select 1 -- all"), "select 1 -- all\n;");
    }

    #[test]
    fn statement_at_the_cursor() {
        let doc = "select 1;\n\nselect 2\nfrom t; -- c\n";
        let near = |c: usize| statement_near(PG, doc, c).map(|s| s.sql);
        assert_eq!(near(0).unwrap(), "select 1");
        assert_eq!(near(9).unwrap(), "select 1");
        assert_eq!(near(10), None);
        assert_eq!(near(13).unwrap(), "select 2\nfrom t");
        assert_eq!(near(doc.len() - 1).unwrap(), "select 2\nfrom t");
        assert_eq!(near(doc.len()), None);
        assert_eq!(statement_near(PG, "", 0).map(|s| s.sql), None);
    }

    #[test]
    fn old_threads_open_as_consoles() {
        let thread = serde_json::json!({"title": "t", "schema": "s", "updatedAt": "100", "blocks": [
            {"type": "prompt", "text": "hi"},
            {"type": "sql", "sql": "select 1", "summary": "1 row"},
            {"type": "ai", "sql": "select 2", "run_summary": "2 rows"},
            {"type": "sql", "sql": "select 1", "error": "boom"},
            {"type": "ai", "sql": "select 3"},
            {"type": "fromTheFuture", "x": 1},
        ]});
        let doc = doc_from_thread(&thread);
        assert_eq!((doc.title.as_str(), doc.schema.as_str(), doc.sql.as_str()), ("t", "s", "select 3"));
        let ran: Vec<_> = doc.history.iter().map(|h| (h.sql.as_str(), h.summary.as_str(), h.error.as_str(), h.at)).collect();
        assert_eq!(ran, vec![("select 2", "2 rows", "", 100), ("select 1", "", "boom", 100)]);
    }

    #[test]
    fn times() {
        assert_eq!(parse_utc("1970-01-01T00:00:00Z"), 0);
        assert_eq!(parse_utc("2024-02-29T12:30:05Z"), 1_709_209_805);
        assert_eq!(parse_utc("nope"), 0);
        assert_eq!(ago(100, 130), "just now");
        assert_eq!(ago(100, 100 + 7200), "2h ago");
        assert_eq!(ago(0, 100), "");
    }

    #[test]
    fn simple_selects() {
        let s = |q: &str| simple_select(q);
        assert_eq!(s("SELECT * FROM users").unwrap(), ("users".into(), "".into(), "".into(), "".into()));
        assert_eq!(
            s("select * from public.\"users\" where id > 3 and name like '%a(' order by id desc limit 10;").unwrap(),
            ("users".into(), "public".into(), "id > 3 and name like '%a('".into(), "id desc".into())
        );
        assert!(s("select id, name from users").is_none());
        assert!(s("select count(*) from users").is_none());
        assert!(s("select * from a join b on a.id = b.id").is_none());
        assert!(s("select status, count(*) from o group by status").is_none());
        assert!(s("select * from (select 1) x").is_none());
        assert!(s("with x as (select 1) select * from x").is_none());
        assert!(s("select * from a, b").is_none());
        // a leading comment moves SELECT away from byte 0 (and must not panic on UTF-8)
        assert_eq!(s("-- x\nselect * from t").unwrap().0, "t");
        assert_eq!(s("--ab中\nSELECT * FROM t").unwrap().0, "t");
        // keywords inside block comments are not clauses
        assert_eq!(s("SELECT * FROM users WHERE active = 1 /* order by created_at */").unwrap().3, "");
    }

    #[test]
    fn mentions_and_titles() {
        assert_eq!(mentions("count @orders by @users."), vec!["orders", "users"]);
        assert_eq!(title_from("how many orders were placed last week?").to_string(), "How many orders were placed last");
    }
}
