//! Named parameters in console SQL (`:name`), and the SELECTs that count the rows of a query or
//! what an UPDATE or DELETE would touch.
use crate::model::Driver;
use crate::sqltok::{self, Kind, Token};

/// `:name` tokens. Not `::type`, `a[1:n]`, `label:LOOP`, or `@var`.
fn named(d: Driver, sql: &str, t: &Token) -> bool {
    if t.kind != Kind::Param || !t.text.starts_with(':') {
        return false;
    }
    match sql[..t.start].chars().next_back() {
        Some('[') => d != Driver::Postgres,
        Some(c) => !(c.is_alphanumeric() || matches!(c, '_' | '$' | ']' | ')' | '"' | '`' | '\'' | ':')),
        None => true,
    }
}

/// The names of the `:name` parameters of `sql`, in order, without the colon.
pub fn param_names(d: Driver, sql: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in sqltok::tokenize(d, sql).tokens.iter().filter(|t| named(d, sql, t)) {
        let name = &t.text[1..];
        if !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Replaces every `:name` with the literal of its value. `IN (:ids)` takes a comma separated list.
pub fn fill_params(d: Driver, sql: &str, value: impl Fn(&str) -> String) -> String {
    let toks = sqltok::tokenize(d, sql).tokens;
    let mut out = String::with_capacity(sql.len());
    let mut pos = 0;
    for (i, t) in toks.iter().enumerate().filter(|(_, t)| named(d, sql, t)) {
        let back = |n: usize| i.checked_sub(n).map(|i| &toks[i]);
        let punct = |t: Option<&Token>, p: &str| t.is_some_and(|t| t.kind == Kind::Punct && t.text == p);
        let v = value(&t.text[1..]);
        let list = punct(back(1), "(") && back(2).is_some_and(|t| t.is("in")) && punct(toks.get(i + 1), ")");
        let limit = back(1).is_some_and(|t| t.is("limit") || t.is("offset")) || (punct(back(1), ",") && back(3).is_some_and(|t| t.is("limit")));
        out.push_str(&sql[pos..t.start]);
        if list {
            out.push_str(&v.split(',').map(|v| literal(d, v.trim(), false)).collect::<Vec<_>>().join(", "));
        } else {
            out.push_str(&literal(d, &v, limit));
        }
        pos = t.end;
    }
    out.push_str(&sql[pos..]);
    out
}

/// Text is what works everywhere: servers convert `'5'` for a number column, while `5` against a
/// text column makes MySQL compare as numbers (`'5abc' = 5`). Except a MySQL LIMIT, which must be
/// a number, and SQLite, where `'5'` is never equal to the result of an expression.
fn literal(d: Driver, v: &str, limit: bool) -> String {
    let number = match d {
        Driver::Mysql => limit && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()),
        Driver::Sqlite => plain_number(v),
        Driver::Postgres => false,
    };
    if number { v.to_string() } else { crate::query::quote_string(d, v) }
}

/// A number that reads back as the same text, so a text column still matches it.
fn plain_number(v: &str) -> bool {
    v.parse::<i64>().is_ok_and(|n| n.to_string() == v)
        || v.parse::<f64>().is_ok_and(|n| n.to_string() == v && v.contains('.') && v.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-')))
}

/// A SELECT that counts the rows of a query whose result has these `columns`. `None` when it is
/// not one that can be a subquery (SHOW, EXPLAIN, PRAGMA, …).
pub fn count_result(d: Driver, sql: &str, columns: &[String]) -> Option<String> {
    let stmts = sqltok::split(d, sql);
    let [stmt] = stmts.as_slice() else { return None };
    if !matches!(sqltok::classify(d, &stmt.tokens).main.as_str(), "select" | "values" | "table") {
        return None;
    }
    // MySQL wants different column names in a subquery, a result can have twice the same
    let mut seen = std::collections::HashSet::new();
    let twice = columns.iter().any(|c| !seen.insert(c.to_lowercase()));
    let names = (d == Driver::Mysql && twice).then(|| format!(" ({})", (1..=columns.len()).map(|i| format!("c{i}")).collect::<Vec<_>>().join(", ")));
    Some(format!("SELECT COUNT(*) FROM ({}\n) AS n{}", &sql[stmt.start..stmt.end], names.unwrap_or_default()))
}

/// A SELECT that counts the rows a single-table UPDATE or DELETE matches. `None` when that can't
/// be told from the text: joins, CTEs, user variables, several statements.
pub fn count_matching(d: Driver, sql: &str) -> Option<String> {
    let mut stmts = sqltok::split(d, sql);
    if stmts.len() != 1 {
        return None;
    }
    let toks = stmts.remove(0).tokens;
    // the value of a variable belongs to the console's session, the count runs outside it
    if toks.iter().any(|t| t.kind == Kind::Param) {
        return None;
    }
    let mut depth = 0;
    let mut top: Vec<&Token> = Vec::new();
    for t in &toks {
        match t.text.as_str() {
            ")" if t.kind == Kind::Punct => depth -= 1,
            "(" if t.kind == Kind::Punct => depth += 1,
            _ if depth == 0 => top.push(t),
            _ => {}
        }
    }
    let mut i = 1;
    while d == Driver::Mysql && top.get(i).is_some_and(|t| t.is("low_priority") || t.is("quick") || t.is("ignore")) {
        i += 1;
    }
    let find = |from: usize, words: &[&str]| (from..top.len()).find(|&k| words.iter().any(|w| top[k].is(w)));
    const TAIL: &[&str] = &["where", "order", "limit"];
    let (target, after) = if top[0].is("delete") && top.get(i)?.is("from") {
        let start = i + 1;
        (start..find(start, TAIL).or_else(|| find(start, &["returning"])).unwrap_or(top.len()), start)
    } else if top[0].is("update") && !top.get(i)?.is("or") {
        let set = find(i, &["set"])?;
        (i..set, set)
    } else {
        return None;
    };
    let end = find(after, &["returning"]).map_or(toks.last()?.end, |k| top[k].start);
    let tail = find(after, TAIL);
    // more than one table: the rows of the join are not the rows that change
    let several = |r: std::ops::Range<usize>| top[r].iter().any(|t| t.is("join") || t.is("straight_join") || t.is("using") || t.is("from") || t.text == ",");
    let assigned = after..tail.unwrap_or(top.len());
    if target.is_empty() || several(target.clone()) || top[assigned].iter().any(|t| t.is("from")) {
        return None;
    }
    let table = &sql[top[target.start].start..top[target.end - 1].end];
    let tail = tail.map_or("", |k| sql[top[k].start..end].trim_end());
    Some(format!("SELECT COUNT(*) FROM (SELECT 1 FROM {table} {tail}\n) AS n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Driver::*;

    #[test]
    fn finds_named_parameters() {
        assert_eq!(param_names(Mysql, "select * from t where a = :code and b in (:ids) or c=:code"), ["code", "ids"]);
        for (d, sql) in [
            (Postgres, "select a::text, b[1:n], c[lo:hi], d[:hi], '12:30', \":x\" -- :no"),
            (Mysql, "set @a := 1; select ':x', `:y`, @b /* :z */"),
            (Mysql, "again:LOOP"),
            (Postgres, "do $$ begin x := :y; end $$"),
        ] {
            assert_eq!(param_names(d, sql), Vec::<String>::new(), "{sql}");
        }
    }

    #[test]
    fn fills_parameters_as_literals() {
        let fill = |d, sql: &str, v: &str| fill_params(d, sql, |_| v.to_string());
        assert_eq!(fill(Mysql, "a = :v", "x' or '1'='1\\"), "a = 'x'' or ''1''=''1\\\\'");
        assert_eq!(fill(Mysql, "a = :v limit :v", "5"), "a = '5' limit 5");
        assert_eq!(fill(Mysql, "limit 10, :v", "5"), "limit 10, 5");
        assert_eq!(fill(Mysql, "limit :v", "5; drop table t"), "limit '5; drop table t'");
        assert_eq!(fill(Postgres, "a = :v::int", "5"), "a = '5'::int");
        assert_eq!(fill(Mysql, "a in (:v) and b", "1, x ,'"), "a in ('1', 'x', '''') and b");
        assert_eq!(fill(Sqlite, "a = :v", "5"), "a = 5");
        assert_eq!(fill(Sqlite, "a = :v", "-1.5"), "a = -1.5");
        for text in ["007", "1e5", "", "1.50", "NaN", "inf", "5 "] {
            assert_eq!(fill(Sqlite, ":v", text), format!("'{text}'"));
        }
        // a value that looks like a parameter stays a value
        assert_eq!(fill_params(Mysql, ":a :b", |n| if n == "a" { ":b".into() } else { "é".into() }), "':b' 'é'");
    }

    #[test]
    fn counts_the_rows_of_a_query() {
        let count = |d, sql: &str, cols: &[&str]| count_result(d, sql, &cols.iter().map(|c| c.to_string()).collect::<Vec<_>>());
        assert_eq!(count(Mysql, "select a from t; -- x", &["a"]).unwrap(), "SELECT COUNT(*) FROM (select a from t\n) AS n");
        assert_eq!(count(Mysql, "with x as (select 1) select * from x", &["1"]).unwrap(), "SELECT COUNT(*) FROM (with x as (select 1) select * from x\n) AS n");
        assert_eq!(count(Mysql, "select a.id, b.ID from a, b", &["id", "ID"]).unwrap(), "SELECT COUNT(*) FROM (select a.id, b.ID from a, b\n) AS n (c1, c2)");
        assert!(count(Sqlite, "select a.id, b.id from a, b", &["id", "id"]).unwrap().ends_with(") AS n"));
        for sql in ["show tables", "explain select 1", "select 1; select 2", "delete from t returning 1", ""] {
            assert_eq!(count(Mysql, sql, &[]), None, "{sql}");
        }
    }

    #[test]
    fn counts_matching_rows() {
        let count = |d, sql: &str| count_matching(d, sql).map(|s| s.replace("SELECT COUNT(*) FROM (SELECT 1 FROM ", "").replace("\n) AS n", ""));
        for (d, sql, want) in [
            (Mysql, "UPDATE t SET a = 1, b = (select 1 from x where 1) WHERE id > 5;", "t WHERE id > 5"),
            (Mysql, "update low_priority `a b`.t x set x.a = 1 where b = 2 order by c limit 3", "`a b`.t x where b = 2 order by c limit 3"),
            (Mysql, "delete from t", "t "),
            (Mysql, "delete from t where a in (select b from c join d using (e)) -- x", "t where a in (select b from c join d using (e))"),
            (Postgres, "update only t set a = 1 where b returning *", "only t where b"),
            (Postgres, "delete from t returning id", "t "),
            (Sqlite, "delete from t where a = 'from'", "t where a = 'from'"),
        ] {
            assert_eq!(count(d, sql).as_deref(), Some(want), "{sql}");
        }
        for (d, sql) in [
            (Mysql, "update a join b on a.id = b.id set a.x = 1 where b.y"),
            (Mysql, "update a, b set a.x = 1"),
            (Mysql, "delete a from a join b on a.id = b.id"),
            (Mysql, "delete from a using a join b on a.id = b.id"),
            (Mysql, "update t set a = 1 where b = @x"),
            (Mysql, "update t set a = 1; delete from t"),
            (Postgres, "update t set a = u.b from u where t.id = u.id"),
            (Postgres, "delete from t using u where t.id = u.id"),
            (Postgres, "with x as (select 1) delete from t"),
            (Sqlite, "update or ignore t set a = 1"),
            (Mysql, "insert into t values (1)"),
            (Mysql, "drop table t"),
            (Mysql, "delete"),
            (Mysql, "update t"),
        ] {
            assert_eq!(count(d, sql), None, "{sql}");
        }
    }
}
