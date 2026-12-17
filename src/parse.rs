//! A small SQL scanner. It never rewrites SQL; it only answers two questions,
//! and answers "no" whenever it is unsure:
//!
//! - is this text exactly one statement?
//! - is it a plain `SELECT` from a single table, so that each result row can
//!   stand for one table row?

use crate::config::Engine;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    /// Unquoted word, as written.
    Word(String),
    /// Quoted identifier, unescaped.
    Ident(String),
    /// String literal (content not kept).
    Str,
    Punct(char),
}

impl Tok {
    fn is(&self, word: &str) -> bool {
        matches!(self, Tok::Word(w) if w.eq_ignore_ascii_case(word))
    }
}

/// Tokens with their parenthesis depth, or why the text cannot be scanned.
pub fn scan(sql: &str, engine: Engine) -> Result<Vec<(Tok, usize)>, &'static str> {
    let s: Vec<char> = sql.chars().collect();
    let at = |i: usize| s.get(i).copied().unwrap_or('\0');
    let mysql = engine == Engine::Mysql;
    let lite = engine == Engine::Sqlite;
    let word_start = |c: char| c.is_alphabetic() || c == '_' || !c.is_ascii();
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if c.is_whitespace() {
            i += 1;
        } else if (c == '-' && at(i + 1) == '-' && (!mysql || at(i + 2) <= ' '))
            || (mysql && c == '#')
        {
            while i < s.len() && s[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && at(i + 1) == '*' {
            if mysql && matches!(at(i + 2), '!' | '+' | 'M') {
                return Err("it contains an executable comment");
            }
            let mut level = 1;
            i += 2;
            while level > 0 {
                if i >= s.len() {
                    return Err("it has an unterminated comment");
                }
                if s[i] == '*' && at(i + 1) == '/' {
                    level -= 1;
                    i += 2;
                } else if !mysql && !lite && s[i] == '/' && at(i + 1) == '*' {
                    level += 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else if lite && c == '[' {
            // [identifier]: no escapes, ends at the first ].
            let Some(len) = s[i + 1..].iter().position(|&x| x == ']') else {
                return Err("it has an unterminated quote");
            };
            out.push((Tok::Ident(s[i + 1..i + 1 + len].iter().collect()), depth));
            i += len + 2;
        } else if c == '\'' || c == '"' || ((mysql || lite) && c == '`') {
            let is_string = c == '\'' || (mysql && c == '"');
            // PostgreSQL honours backslashes only in E'...' strings.
            let escapes = is_string
                && (mysql
                    || (!lite
                        && i > 0
                        && matches!(s[i - 1], 'e' | 'E')
                        && matches!(out.last(), Some((Tok::Word(w), _)) if w.len() == 1)));
            let mut text = String::new();
            i += 1;
            loop {
                if i >= s.len() {
                    return Err("it has an unterminated quote");
                }
                if escapes && s[i] == '\\' {
                    i += 2;
                } else if s[i] == c && at(i + 1) == c {
                    text.push(c);
                    i += 2;
                } else if s[i] == c {
                    i += 1;
                    break;
                } else {
                    text.push(s[i]);
                    i += 1;
                }
            }
            out.push((
                if is_string {
                    Tok::Str
                } else {
                    Tok::Ident(text)
                },
                depth,
            ));
        } else if !mysql && !lite && c == '$' && (at(i + 1) == '$' || word_start(at(i + 1))) {
            // Dollar quoting: $tag$ ... $tag$
            let mut j = i + 1;
            while word_start(at(j)) || at(j).is_ascii_digit() {
                j += 1;
            }
            if at(j) != '$' || j >= s.len() {
                return Err("it contains an unexpected $");
            }
            let tag = &s[i..=j];
            let Some(end) = (j + 1..s.len()).find(|&k| s[k..].starts_with(tag)) else {
                return Err("it has an unterminated quote");
            };
            i = end + tag.len();
            out.push((Tok::Str, depth));
        } else if word_start(c) || c.is_ascii_digit() {
            let from = i;
            while word_start(at(i)) && i < s.len() || at(i).is_ascii_digit() || at(i) == '$' {
                i += 1;
            }
            out.push((Tok::Word(s[from..i].iter().collect()), depth));
        } else {
            if c == ')' {
                depth = depth.saturating_sub(1);
            }
            out.push((Tok::Punct(c), depth));
            if c == '(' {
                depth += 1;
            }
            i += 1;
        }
    }
    Ok(out)
}

/// The tokens of the only statement, or why there is not exactly one.
fn single(sql: &str, engine: Engine) -> Result<Vec<(Tok, usize)>, &'static str> {
    let mut toks = scan(sql, engine)?;
    while matches!(toks.last(), Some((Tok::Punct(';'), _))) {
        toks.pop();
    }
    if toks.is_empty() {
        return Err("it is empty");
    }
    if toks.iter().any(|(t, _)| *t == Tok::Punct(';')) {
        return Err("it has more than one statement");
    }
    Ok(toks)
}

pub fn single_statement(sql: &str, engine: Engine) -> Result<(), &'static str> {
    single(sql, engine).map(|_| ())
}

/// For a plain `SELECT` from one table: the table's name as written after FROM.
/// Otherwise the reason it is not one.
pub fn single_table_select(sql: &str, engine: Engine) -> Result<String, &'static str> {
    let toks = single(sql, engine)?;
    if !toks[0].0.is("SELECT") {
        return Err("it is not a SELECT");
    }
    for (t, _) in &toks[1..] {
        let Tok::Word(w) = t else { continue };
        match w.to_ascii_uppercase().as_str() {
            "SELECT" | "WITH" | "LATERAL" | "TABLE" | "VALUES" => {
                return Err("it contains a subquery");
            }
            "JOIN" | "STRAIGHT_JOIN" => return Err("it joins tables"),
            "UNION" | "INTERSECT" | "EXCEPT" => return Err("it combines several queries"),
            "GROUP" | "HAVING" | "DISTINCT" | "DISTINCTROW" => {
                return Err("it groups or de-duplicates rows");
            }
            "INTO" => return Err("it writes its result somewhere"),
            _ => {}
        }
    }
    let from: Vec<usize> = (0..toks.len())
        .filter(|&i| toks[i].1 == 0 && toks[i].0.is("FROM"))
        .collect();
    let [from] = from[..] else {
        return Err("it does not read from one table");
    };
    let mut name = None;
    let mut expect_name = true;
    for (t, _) in &toks[from + 1..] {
        match t {
            Tok::Word(w) if !expect_name && is_clause(w) => break,
            Tok::Punct(',') => return Err("it reads from more than one table"),
            Tok::Punct('(') => return Err("it reads from a function or subquery"),
            Tok::Punct('.') => expect_name = true,
            Tok::Word(w) | Tok::Ident(w) if expect_name => {
                let folded = matches!(t, Tok::Word(_)) && engine == Engine::Postgres;
                name = Some(if folded { w.to_lowercase() } else { w.clone() });
                // `ONLY tbl` (PostgreSQL): the name follows.
                expect_name = folded && w.eq_ignore_ascii_case("only");
            }
            // An alias, or PostgreSQL's `tbl *`.
            _ => {}
        }
    }
    name.ok_or("it does not read from one table")
}

fn is_clause(w: &str) -> bool {
    [
        "WHERE", "ORDER", "LIMIT", "OFFSET", "FETCH", "FOR", "WINDOW", "LOCK",
    ]
    .iter()
    .any(|k| w.eq_ignore_ascii_case(k))
}

/// True when a statement that returned nothing is still a query, so an empty
/// result should read "no rows" instead of "0 rows affected".
pub fn is_query(sql: &str, engine: Engine) -> bool {
    single(sql, engine).is_ok_and(|t| {
        [
            "SELECT", "SHOW", "WITH", "EXPLAIN", "VALUES", "TABLE", "DESCRIBE", "DESC", "PRAGMA",
        ]
        .iter()
        .any(|k| t[0].0.is(k))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Engine::{Mysql, Postgres, Sqlite};

    #[test]
    fn reads_sqlite_quoting() {
        for (sql, name) in [
            (
                r#"SELECT * FROM "main"."Order Items" LIMIT 5"#,
                "Order Items",
            ),
            ("SELECT * FROM [odd name] WHERE a = 'x;y'", "odd name"),
            ("SELECT * FROM `t` WHERE a = 'it''s' -- c , d", "t"),
            // No backslash escapes, no dollar quoting, no nested comments.
            (r"SELECT * FROM t WHERE a = 'c:\'", "t"),
            ("SELECT * /* a /* b */ FROM t", "t"),
        ] {
            assert_eq!(single_table_select(sql, Sqlite), Ok(name.into()), "{sql}");
        }
        assert!(single_statement(r"SELECT '\'; DELETE FROM a; --'", Sqlite).is_err());
        assert!(single_statement("SELECT [a;b] FROM t", Sqlite).is_ok());
        assert!(single_statement("SELECT [a FROM t", Sqlite).is_err());
        assert!(single_table_select("SELECT * FROM a JOIN b", Sqlite).is_err());
        assert!(is_query("PRAGMA table_info(t)", Sqlite));
    }

    #[test]
    fn accepts_plain_selects() {
        for (sql, name) in [
            ("SELECT * FROM orders", "orders"),
            (
                "select id, total from Orders where total > 5 order by id;",
                "orders",
            ),
            (
                r#"SELECT * FROM "public"."Orders" ORDER BY "id" LIMIT 50"#,
                "Orders",
            ),
            (
                "SELECT o.id FROM public.orders AS o WHERE note = 'a, b; JOIN'",
                "orders",
            ),
            (
                "SELECT extract(year from placed_at), id FROM orders",
                "orders",
            ),
            (
                "SELECT id FROM ONLY orders -- , customers\n LIMIT 1",
                "orders",
            ),
            ("SELECT id /* a /* nested */ ; */ FROM orders", "orders"),
            (
                "SELECT id FROM orders WHERE note = $q$ ; union $q$",
                "orders",
            ),
            (r"SELECT id FROM orders WHERE note = E'it\'s; ok'", "orders"),
        ] {
            assert_eq!(single_table_select(sql, Postgres), Ok(name.into()), "{sql}");
        }
        assert_eq!(
            single_table_select("SELECT * FROM `app`.`we``ird` WHERE a = \"x;y\" # c", Mysql),
            Ok("we`ird".into())
        );
        assert_eq!(
            single_table_select(r"SELECT * FROM t WHERE a = 'it\'s; union'", Mysql),
            Ok("t".into())
        );
    }

    #[test]
    fn refuses_everything_else() {
        for sql in [
            "",
            "SELECT 1",
            "UPDATE orders SET a = 1",
            "SELECT * FROM a, b",
            "SELECT * FROM a x, b y",
            "SELECT * FROM a JOIN b ON true",
            "SELECT * FROM (SELECT * FROM a) x",
            "SELECT * FROM a WHERE id IN (SELECT id FROM b)",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "SELECT id FROM a UNION SELECT id FROM b",
            "SELECT DISTINCT id FROM a",
            "SELECT id FROM a GROUP BY id",
            "SELECT * INTO b FROM a",
            "SELECT * FROM generate_series(1, 3)",
            "SELECT * FROM a; DELETE FROM a",
            "SELECT * FROM a WHERE x = 'unterminated",
            "SELECT * FROM a /* open",
        ] {
            assert!(single_table_select(sql, Postgres).is_err(), "{sql}");
        }
        assert!(single_table_select("SELECT * FROM a /*! , b */", Mysql).is_err());
        // A backslash does not escape a quote in a plain PostgreSQL string.
        assert!(single_statement(r"SELECT '\'; DELETE FROM a; --'", Postgres).is_err());
        assert!(single_statement(r"SELECT '\'; DELETE FROM a; --'", Mysql).is_ok());
    }

    #[test]
    fn knows_queries() {
        assert!(is_query("select * from t", Postgres));
        assert!(is_query("SHOW TABLES", Mysql));
        assert!(!is_query("DELETE FROM t", Postgres));
    }
}
