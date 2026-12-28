//! The columns a SQL view's definition answers (`create_view "name", sql_definition: "SELECT …"`): each item of the
//! select list, by its alias or its own name, with the type its source column has. PostgreSQL's dump writes a column that
//! keeps its name as `visits.user_id`, with no `AS`.

use indexmap::IndexMap;

use crate::ident::Symbol;
use crate::schema::{ColumnType, Table};

/// A column's name, and its type and `array:` where the definition says.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ViewColumn {
    pub name: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Kind {
    /// The type, and whether it is an array's element's.
    Known(ColumnType, bool),
    /// `NULL` alone, which takes the type of what it stands beside.
    Null,
    Unknown,
}

impl Kind {
    pub(super) fn known(self) -> Option<(ColumnType, bool)> {
        match self {
            Kind::Known(ty, array) => Some((ty, array)),
            Kind::Null | Kind::Unknown => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    /// A keyword or a bare identifier.
    Word(String),
    /// A quoted identifier, which is no keyword.
    Quoted(String),
    /// A string literal.
    Text(String),
    Open,
    Close,
    Comma,
    Dot,
    /// PostgreSQL's `::`.
    Cast,
    Op(String),
}

impl Token {
    fn is(&self, keyword: &str) -> bool {
        matches!(self, Token::Word(w) if w.eq_ignore_ascii_case(keyword))
    }

    fn name(&self) -> Option<&str> {
        match self {
            Token::Word(w) | Token::Quoted(w) => Some(w),
            _ => None,
        }
    }
}

type Source = (String, Vec<ViewColumn>);
type Known<'a> = dyn Fn(&str) -> Option<Vec<ViewColumn>> + 'a;

pub(super) fn of(sql: &str, tables: &IndexMap<Symbol, Table>) -> Vec<ViewColumn> {
    let known = |name: &str| {
        tables.get(&Symbol::from(name)).map(|table| {
            table
                .columns
                .iter()
                .map(|c| ViewColumn { name: c.name.as_str().to_string(), kind: Kind::Known(c.col_type.clone(), c.array) })
                .collect()
        })
    };
    let mut seen = crate::det::HashSet::default();
    let mut columns = query(&tokens(sql), &known).unwrap_or_default();
    columns.retain(|c| seen.insert(c.name.clone()));
    columns
}

fn tokens(sql: &str) -> Vec<Token> {
    let chars: Vec<char> = sql.chars().collect();
    // A comment in a comment is PostgreSQL's; MySQL, whose dump quotes with backticks, ends both at the first `*/`.
    let nests = !quotes_with_backticks(&chars);
    let mut out = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        at += 1;
        match c {
            _ if c.is_whitespace() || c == ';' => {}
            '(' => out.push(Token::Open),
            ')' => out.push(Token::Close),
            ',' => out.push(Token::Comma),
            '.' => out.push(Token::Dot),
            ':' if chars.get(at) == Some(&':') => {
                at += 1;
                out.push(Token::Cast);
            }
            '-' if chars.get(at) == Some(&'-') => {
                while at < chars.len() && chars[at] != '\n' {
                    at += 1;
                }
            }
            '/' if chars.get(at) == Some(&'*') => {
                at = comment_end(&chars, at + 1, nests);
            }
            '\'' | '"' | '`' => {
                let mut text = String::new();
                while at < chars.len() {
                    if chars[at] == c {
                        // Doubled, the quote is one of the text's own.
                        if chars.get(at + 1) != Some(&c) {
                            break;
                        }
                        at += 1;
                    }
                    text.push(chars[at]);
                    at += 1;
                }
                at += 1;
                out.push(if c == '\'' { Token::Text(text) } else { Token::Quoted(text) });
            }
            // PostgreSQL's `$$…$$` and `$tag$…$tag$`.
            '$' if dollar_tag(&chars, at - 1).is_some() => {
                let tag = dollar_tag(&chars, at - 1).unwrap_or_default();
                let start = at - 1 + tag.len();
                let end = (start..chars.len()).find(|i| chars[*i..].starts_with(&tag)).unwrap_or(chars.len());
                out.push(Token::Text(chars[start..end].iter().collect()));
                at = end + tag.len();
            }
            _ if c.is_ascii_digit() => {
                let start = at - 1;
                // `1.5`, `1e-3`
                while at < chars.len()
                    && (chars[at].is_alphanumeric()
                        // `1.` as well.
                        || (chars[at] == '.' && !chars[start..at].contains(&'.'))
                        || (matches!(chars[at], '+' | '-') && matches!(chars[at - 1], 'e' | 'E') && chars.get(at + 1).is_some_and(char::is_ascii_digit)))
                {
                    at += 1;
                }
                out.push(Token::Word(chars[start..at].iter().collect()));
            }
            _ if c.is_alphanumeric() || c == '_' => {
                let start = at - 1;
                while at < chars.len() && (chars[at].is_alphanumeric() || matches!(chars[at], '_' | '$')) {
                    at += 1;
                }
                out.push(Token::Word(chars[start..at].iter().collect()));
            }
            // `[` and `]` alone: a type's `text[]` ends where the next operator may start.
            '[' | ']' => out.push(Token::Op(c.to_string())),
            _ => {
                let start = at - 1;
                while at < chars.len() && "<>=!|&~@#%^+*/?".contains(chars[at]) && c != '*' {
                    at += 1;
                }
                out.push(Token::Op(chars[start..at].iter().collect()));
            }
        }
    }
    out
}

/// Whether a backtick stands outside every text and quoted name.
fn quotes_with_backticks(chars: &[char]) -> bool {
    let mut open = None;
    chars.iter().any(|c| match open {
        Some(quote) => {
            if *c == quote {
                open = None;
            }
            false
        }
        None => {
            if matches!(c, '\'' | '"') {
                open = Some(*c);
            }
            *c == '`'
        }
    })
}

/// Past the comment whose text starts at `from`. Where the levels do not close, the first `*/` ends it.
fn comment_end(chars: &[char], from: usize, nests: bool) -> usize {
    let pair = |at: usize, text: &str| chars[at..].iter().take(2).copied().eq(text.chars());
    let (mut depth, mut at, mut first) = (1usize, from, None);
    while at < chars.len() {
        if nests && pair(at, "/*") {
            depth += 1;
            at += 2;
        } else if pair(at, "*/") {
            depth -= 1;
            at += 2;
            first = first.or(Some(at));
            if depth == 0 {
                return at;
            }
        } else {
            at += 1;
        }
    }
    first.unwrap_or(chars.len())
}

/// The dollar quote that opens at `at`, `$` to `$`.
fn dollar_tag(chars: &[char], at: usize) -> Option<Vec<char>> {
    let end = (at + 1..chars.len()).find(|i| !(chars[*i].is_alphanumeric() || chars[*i] == '_'))?;
    (chars[end] == '$' && !chars.get(at + 1).is_some_and(char::is_ascii_digit)).then(|| chars[at..=end].to_vec())
}

/// Where the parenthesis opened at `at` closes, or None where none opens there.
fn closing(tokens: &[Token], at: usize) -> Option<usize> {
    if tokens.get(at) != Some(&Token::Open) {
        return None;
    }
    let mut depth = 0usize;
    tokens.iter().enumerate().skip(at).find_map(|(i, t)| {
        match t {
            Token::Open => depth += 1,
            Token::Close => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(i)
    })
}

/// The first of `keywords` outside every parenthesis, or the end.
fn until(tokens: &[Token], from: usize, keywords: &[&str]) -> usize {
    let mut at = from;
    while at < tokens.len() {
        if tokens[at] == Token::Open {
            let Some(close) = closing(tokens, at) else { return tokens.len() };
            at = close;
        } else if keywords.iter().any(|k| tokens[at].is(k)) && !matches!(at.checked_sub(1).map(|b| &tokens[b]), Some(Token::Dot)) {
            return at;
        }
        at += 1;
    }
    tokens.len()
}

fn split(tokens: &[Token]) -> Vec<&[Token]> {
    let (mut out, mut start, mut at) = (Vec::new(), 0, 0);
    while at < tokens.len() {
        match tokens[at] {
            Token::Open => at = closing(tokens, at).unwrap_or(tokens.len()),
            Token::Comma => {
                out.push(&tokens[start..at]);
                start = at + 1;
            }
            _ => {}
        }
        at += 1;
    }
    out.push(tokens.get(start..).unwrap_or_default());
    out
}

/// A query's columns. A set operation's have its first query's names, and the type its queries agree on.
fn query(tokens: &[Token], known: &Known<'_>) -> Option<Vec<ViewColumn>> {
    let after_with = tokens.first().is_some_and(|t| t.is("WITH"));
    let operator = until(tokens, 0, SET_OPERATORS);
    if after_with || operator == tokens.len() {
        return one_query(tokens, known);
    }
    let mut columns = one_query(&tokens[..operator], known)?;
    let mut at = operator;
    while at < tokens.len() {
        at += 1;
        if tokens.get(at).is_some_and(|t| t.is("ALL") || t.is("DISTINCT")) {
            at += 1;
        }
        let end = until(tokens, at, SET_OPERATORS);
        let other = one_query(&tokens[at..end], known).unwrap_or_default();
        for (n, column) in columns.iter_mut().enumerate() {
            column.kind = common([column.kind.clone(), other.get(n).map_or(Kind::Unknown, |c| c.kind.clone())]);
        }
        at = end;
    }
    Some(columns)
}

const SET_OPERATORS: &[&str] = &["UNION", "INTERSECT", "EXCEPT"];

/// The type a value has that may be any of these: unknown where one is, or where two differ and are not both numbers or
/// both text.
fn common(kinds: impl IntoIterator<Item = Kind>) -> Kind {
    let element = |a: ColumnType, b: ColumnType| {
        let integer = |t: &ColumnType| matches!(t, ColumnType::Integer | ColumnType::BigInt | ColumnType::Reference { .. });
        let number = |t: &ColumnType| integer(t) || matches!(t, ColumnType::Float);
        let text = |t: &ColumnType| matches!(t, ColumnType::String { .. } | ColumnType::Text);
        match () {
            _ if a == b => Some(a),
            _ if integer(&a) && integer(&b) => Some(ColumnType::BigInt),
            _ if number(&a) && number(&b) => Some(ColumnType::Float),
            _ if text(&a) && text(&b) => Some(ColumnType::Text),
            _ => None,
        }
    };
    kinds
        .into_iter()
        .reduce(|a, b| match (a, b) {
            (Kind::Null, other) | (other, Kind::Null) => other,
            (Kind::Known(a, array), Kind::Known(b, other)) if array == other => element(a, b).map_or(Kind::Unknown, |ty| Kind::Known(ty, array)),
            _ => Kind::Unknown,
        })
        .unwrap_or(Kind::Unknown)
}

fn one_query(tokens: &[Token], known: &Known<'_>) -> Option<Vec<ViewColumn>> {
    let first = tokens.first()?;
    if *first == Token::Open {
        return query(&tokens[1..closing(tokens, 0)?], known);
    }
    if first.is("WITH") {
        let mut named: Vec<Source> = Vec::new();
        let mut at = if tokens.get(1)?.is("RECURSIVE") { 2 } else { 1 };
        loop {
            let name = tokens.get(at)?.name()?.to_string();
            at += 1;
            let mut renamed: Vec<&[Token]> = Vec::new();
            if tokens.get(at) == Some(&Token::Open) {
                let close = closing(tokens, at)?;
                renamed = split(&tokens[at + 1..close]);
                at = close + 1;
            }
            // `AS [NOT] [MATERIALIZED]`
            while *tokens.get(at)? != Token::Open {
                at += 1;
            }
            let close = closing(tokens, at)?;
            let mut columns = {
                let with = |n: &str| named.iter().rev().find(|(of, _)| of == n).map(|(_, c)| c.clone()).or_else(|| known(n));
                query(&tokens[at + 1..close], &with).unwrap_or_default()
            };
            rename(&mut columns, &renamed);
            named.push((name, columns));
            at = close + 1;
            if tokens.get(at) != Some(&Token::Comma) {
                break;
            }
            at += 1;
        }
        let with = |n: &str| named.iter().rev().find(|(of, _)| of == n).map(|(_, c)| c.clone()).or_else(|| known(n));
        return query(tokens.get(at..)?, &with);
    }
    if !first.is("SELECT") {
        return None;
    }
    let mut at = 1;
    if tokens.get(at).is_some_and(|t| t.is("ALL") || t.is("DISTINCT")) {
        at += 1;
        if tokens.get(at).is_some_and(|t| t.is("ON")) {
            at = closing(tokens, at + 1)? + 1;
        }
    }
    const AFTER_LIST: &[&str] = &["FROM", "WHERE", "GROUP", "HAVING", "WINDOW", "ORDER", "LIMIT", "OFFSET", "FETCH", "UNION", "INTERSECT", "EXCEPT"];
    let list_end = until(tokens, at, AFTER_LIST);
    let mut from: Vec<Source> = Vec::new();
    let mut merged: Vec<String> = Vec::new();
    if tokens.get(list_end).is_some_and(|t| t.is("FROM")) {
        let clause = &tokens[list_end + 1..until(tokens, list_end + 1, &AFTER_LIST[1..])];
        sources(clause, known, &mut from, &mut merged);
    }
    Some(split(&tokens[at..list_end]).into_iter().flat_map(|item| select_item(item, &from, &merged, known)).collect())
}

fn rename(columns: &mut Vec<ViewColumn>, names: &[&[Token]]) {
    for (at, name) in names.iter().enumerate() {
        let Some(name) = name.first().and_then(Token::name) else { continue };
        match columns.get_mut(at) {
            Some(column) => column.name = name.to_string(),
            None => columns.push(ViewColumn { name: name.to_string(), kind: Kind::Unknown }),
        }
    }
}

/// The tables a `FROM` reads, by the name each goes by in the query, and the columns `USING` makes one of.
fn sources(tokens: &[Token], known: &Known<'_>, out: &mut Vec<Source>, merged: &mut Vec<String>) {
    const AFTER_SOURCE: &[&str] = &["JOIN", "INNER", "LEFT", "RIGHT", "FULL", "CROSS", "NATURAL", "ON", "USING", "STRAIGHT_JOIN", "TABLESAMPLE", "FORCE", "USE", "IGNORE"];
    let mut at = 0;
    while at < tokens.len() {
        if tokens[at].is("LATERAL") || tokens[at].is("ONLY") {
            at += 1;
            continue;
        }
        let (own_name, mut columns) = if tokens[at] == Token::Open {
            let Some(close) = closing(tokens, at) else { return };
            let inner = &tokens[at + 1..close];
            at = close + 1;
            match query(inner, known) {
                Some(columns) => (None, columns),
                // A joined group, `(loans LEFT JOIN books ON (…))`.
                None => {
                    let (mut group, mut shared) = (Vec::new(), Vec::new());
                    sources(inner, known, &mut group, &mut shared);
                    if tokens.get(at).is_some_and(|t| t.is("AS") || (t.name().is_some() && !AFTER_SOURCE.iter().any(|k| t.is(k)))) {
                        // Under an alias the group is one source, of the columns its `*` has.
                        (None, star(&group, None, &shared))
                    } else {
                        out.extend(group);
                        merged.splice(0..0, shared);
                        at = next_source(tokens, at, merged);
                        continue;
                    }
                }
            }
        } else {
            let Some(mut name) = tokens[at].name() else { return };
            at += 1;
            // `public.visits` is `visits`.
            while tokens.get(at) == Some(&Token::Dot) {
                let Some(last) = tokens.get(at + 1).and_then(Token::name) else { return };
                name = last;
                at += 2;
            }
            if tokens.get(at) == Some(&Token::Open) {
                // A function's rows, `generate_series(…)`.
                at = closing(tokens, at).map_or(tokens.len(), |close| close + 1);
                (Some(name.to_string()), Vec::new())
            } else {
                (Some(name.to_string()), known(name).unwrap_or_default())
            }
        };
        if tokens.get(at).is_some_and(|t| t.is("AS")) {
            at += 1;
        }
        let mut alias = None;
        if let Some(name) = tokens.get(at).filter(|t| !AFTER_SOURCE.iter().any(|k| t.is(k))).and_then(Token::name) {
            alias = Some(name.to_string());
            at += 1;
            if tokens.get(at) == Some(&Token::Open)
                && let Some(close) = closing(tokens, at)
            {
                rename(&mut columns, &split(&tokens[at + 1..close]));
                at = close + 1;
            }
        }
        out.push((alias.or(own_name).unwrap_or_default(), columns));
        at = next_source(tokens, at, merged);
    }
}

/// Past the next `JOIN` or comma, reading a `USING (…)` on the way.
fn next_source(tokens: &[Token], mut at: usize, merged: &mut Vec<String>) -> usize {
    while at < tokens.len() {
        match &tokens[at] {
            t if t.is("USING") => {
                if let Some(close) = closing(tokens, at + 1) {
                    // In front: the outer join's come before the columns of the join on its left.
                    merged.splice(0..0, split(&tokens[at + 2..close]).into_iter().filter_map(|n| Some(n.first()?.name()?.to_string())));
                }
            }
            Token::Open => at = closing(tokens, at).unwrap_or(tokens.len()),
            Token::Comma => {
                merged.insert(0, NEXT_ITEM.to_string());
                return at + 1;
            }
            t if t.is("JOIN") || t.is("STRAIGHT_JOIN") => return at + 1,
            _ => {}
        }
        at += 1;
    }
    at
}

/// Among the merged columns, a comma of the `FROM`.
const NEXT_ITEM: &str = "";

/// `*`, or `of.*`.
fn star(from: &[Source], of: Option<&str>, merged: &[String]) -> Vec<ViewColumn> {
    let columns = from.iter().filter(|(name, _)| of.is_none_or(|of| of == name)).flat_map(|(_, columns)| columns.clone());
    if of.is_some() || merged.iter().all(|m| m == NEXT_ITEM) {
        return columns.collect();
    }
    if merged.iter().any(|m| m == NEXT_ITEM) {
        // Each item of the `FROM` has its merged columns first in its own part: the order is not followed, so no type is.
        return columns.map(|c| ViewColumn { kind: Kind::Unknown, ..c }).collect();
    }
    // `*` over `JOIN … USING (id)` has one `id`, first.
    let (mut first, rest): (Vec<_>, Vec<_>) = columns.partition(|c| merged.contains(&c.name));
    let mut seen = crate::det::HashSet::default();
    first.retain(|c| seen.insert(c.name.clone()));
    first.sort_by_key(|c| merged.iter().position(|m| *m == c.name));
    first.into_iter().chain(rest).collect()
}

fn select_item(item: &[Token], from: &[Source], merged: &[String], known: &Known<'_>) -> Vec<ViewColumn> {
    if let [before @ .., Token::Op(op)] = item
        && op == "*"
    {
        let of = match before {
            [] => None,
            [.., table, Token::Dot] => table.name(),
            _ => return Vec::new(),
        };
        return star(from, of, merged);
    }
    let (value, name) = match item {
        [value @ .., before, alias] if before.is("AS") => (value, alias.name()),
        // `count(*)` goes by the function's name, and a column by its own.
        _ => (item, column_ref(item).map(|(_, column)| column).or_else(|| match item {
            [function, Token::Open, ..] if closing(item, 1) == Some(item.len() - 1) => function.name(),
            _ => None,
        })),
    };
    let Some(name) = name else { return Vec::new() };
    vec![ViewColumn { name: name.to_string(), kind: kind_of(value, from, known) }]
}

/// `column`, `table.column` or `schema.table.column`, whole.
fn column_ref(value: &[Token]) -> Option<(Option<&str>, &str)> {
    match value {
        [column] => Some((None, column.name()?)),
        [.., table, Token::Dot, column] if value.iter().all(|t| *t == Token::Dot || t.name().is_some()) => Some((Some(table.name()?), column.name()?)),
        _ => None,
    }
}

fn kind_of(value: &[Token], from: &[Source], known: &Known<'_>) -> Kind {
    if value.first() == Some(&Token::Open) && closing(value, 0) == Some(value.len() - 1) {
        let inner = &value[1..value.len() - 1];
        // A subquery's one value, or the value parenthesized. What it reads of the outer query is not followed.
        return match query(inner, known) {
            Some(columns) => columns.first().map_or(Kind::Unknown, |c| c.kind.clone()),
            None => kind_of(inner, from, known),
        };
    }
    if matches!(value, [null] if null.is("NULL")) {
        return Kind::Null;
    }
    if let [Token::Word(number)] = value
        && number.starts_with(|c: char| c.is_ascii_digit())
    {
        return match (number.parse::<i64>(), number.parse::<f64>()) {
            (Ok(_), _) => Kind::Known(ColumnType::BigInt, false),
            (_, Ok(_)) => Kind::Known(ColumnType::Float, false),
            _ => Kind::Unknown,
        };
    }
    if let Some((table, column)) = column_ref(value) {
        let found = |columns: &[ViewColumn]| columns.iter().find(|c| c.name == column).map(|c| c.kind.clone());
        return from.iter().filter(|(name, _)| table.is_none_or(|t| t == name)).find_map(|(_, columns)| found(columns)).unwrap_or(Kind::Unknown);
    }
    if let [function, Token::Open, ..] = value
        && closing(value, 1) == Some(value.len() - 1)
    {
        let mut args = split(&value[2..value.len() - 1]).into_iter();
        if ["MAX", "MIN", "NULLIF"].iter().any(|k| function.is(k)) {
            return args.next().map_or(Kind::Unknown, |arg| kind_of(arg, from, known));
        }
        if ["COALESCE", "GREATEST", "LEAST"].iter().any(|k| function.is(k)) {
            return common(args.map(|arg| kind_of(arg, from, known)));
        }
    }
    computed(value).map_or(Kind::Unknown, |(ty, array)| Kind::Known(ty, array))
}

/// What an expression's own shape says: a comparison, a cast or a count.
fn computed(value: &[Token]) -> Option<(ColumnType, bool)> {
    let outside = {
        let (mut out, mut at) = (Vec::new(), 0);
        while at < value.len() {
            out.push(at);
            at = if value[at] == Token::Open { closing(value, at)? + 1 } else { at + 1 };
        }
        out
    };
    let compares = |t: &Token| {
        matches!(t, Token::Op(op) if matches!(op.as_str(), "<" | ">" | "=" | "<=" | ">=" | "<>" | "!=")) || ["AND", "OR", "NOT", "IS", "IN", "LIKE", "ILIKE", "BETWEEN", "EXISTS"].iter().any(|k| t.is(k))
    };
    if value.first().is_some_and(|t| t.is("CASE")) {
        return None;
    }
    if outside.iter().any(|at| compares(&value[*at])) {
        return Some((ColumnType::Boolean, false));
    }
    // `1::bigint + 0.5` is not the cast's.
    let bracket = |op: &str| matches!(op, "[" | "]");
    if outside.iter().any(|at| matches!(&value[*at], Token::Op(op) if !bracket(op))) {
        return None;
    }
    if let Some(cast) = outside.iter().rev().find(|at| value[**at] == Token::Cast) {
        return cast_type(&value[cast + 1..]);
    }
    match value {
        [function, Token::Open, ..] if function.is("COUNT") && closing(value, 1) == Some(value.len() - 1) => Some((ColumnType::BigInt, false)),
        _ => None,
    }
}

fn cast_type(words: &[Token]) -> Option<(ColumnType, bool)> {
    let array = words.iter().any(|t| *t == Token::Op("[".to_string()));
    let named = words.iter().map_while(|t| match t {
        Token::Word(w) => Some(w.to_ascii_lowercase()),
        _ => None,
    });
    let ty = match named.collect::<Vec<_>>().join(" ").as_str() {
        "bigint" | "int8" => ColumnType::BigInt,
        "integer" | "int" | "int4" | "smallint" | "int2" => ColumnType::Integer,
        "double precision" | "real" | "float8" | "float4" => ColumnType::Float,
        "text" => ColumnType::Text,
        "character varying" | "varchar" => ColumnType::String { limit: None },
        "boolean" | "bool" => ColumnType::Boolean,
        "date" => ColumnType::Date,
        "timestamp" | "timestamptz" | "timestamp without time zone" | "timestamp with time zone" => ColumnType::DateTime,
        "json" => ColumnType::Json,
        "jsonb" => ColumnType::Jsonb,
        // (an array of them has no reader, as in schema.rb and structure.sql)
        "hstore" if !array => ColumnType::Hstore,
        "uuid" => ColumnType::Uuid,
        _ => return None,
    };
    Some((ty, array))
}

/// Where each `WITH`, at any depth, names a query of its own. Not any name after a comma: `SELECT 1 AS a, now() AS t` has one.
fn with_names(tokens: &[Token]) -> Vec<usize> {
    let mut out = Vec::new();
    for start in (0..tokens.len()).filter(|at| tokens[*at].is("WITH")) {
        let mut at = if tokens.get(start + 1).is_some_and(|t| t.is("RECURSIVE")) { start + 2 } else { start + 1 };
        while tokens.get(at).and_then(Token::name).is_some() {
            let name = at;
            at = closing(tokens, at + 1).map_or(at + 1, |close| close + 1);
            if !tokens.get(at).is_some_and(|t| t.is("AS")) {
                break;
            }
            at += 1;
            while tokens.get(at).is_some_and(|t| t.is("NOT") || t.is("MATERIALIZED")) {
                at += 1;
            }
            let Some(close) = closing(tokens, at) else { break };
            out.push(name);
            at = close + 1;
            if tokens.get(at) != Some(&Token::Comma) {
                break;
            }
            at += 1;
        }
    }
    out
}

/// The query for SQLite, where every word of it is one SQLite reads as the database that wrote it does; None for any other,
/// which is then reported. A list of what is taken, not of what is not: what one engine means otherwise has no end.
/// A cast that only names a literal's own kind (`'web'::text`, `(0)::bigint`) is left out.
pub(crate) fn sqlite_definition(sql: &str, tables: &IndexMap<Symbol, Table>) -> Option<String> {
    // Not LOWER or UPPER: SQLite's change ASCII letters alone. Not SUM, which overflows there and grows to a numeric elsewhere.
    const FUNCTIONS: &[&str] = &["COUNT", "MAX", "MIN", "COALESCE", "NULLIF", "LENGTH", "ABS"];
    // Not ORDER BY, LIMIT or OFFSET: where a NULL or a letter sorts is each engine's own. Not INTERSECT, which binds
    // tighter than UNION elsewhere, nor RIGHT and FULL, which an older SQLite lacks.
    const KEYWORDS: &[&str] = &[
        "SELECT", "DISTINCT", "ALL", "FROM", "JOIN", "INNER", "LEFT", "OUTER", "CROSS", "ON", "USING", "WHERE", "GROUP", "BY", "HAVING", "AS", "AND", "OR",
        "NOT", "IN", "IS", "NULL", "TRUE", "FALSE", "BETWEEN", "EXISTS", "CASE", "WHEN", "THEN", "ELSE", "END", "UNION", "EXCEPT", "WITH", "RECURSIVE",
        "MATERIALIZED",
    ];
    // These take no parenthesis of their own: `END (`, `NULL (`.
    const NEVER_CALLED: &[&str] = &["NULL", "TRUE", "FALSE", "END", "INNER", "LEFT", "OUTER", "CROSS", "GROUP", "RECURSIVE"];
    // Words of a clause or a join left out above, which stand where a source's alias would.
    const REFUSED: &[&str] = &[
        "ORDER", "LIMIT", "OFFSET", "FETCH", "WINDOW", "FOR", "INTERSECT", "RIGHT", "FULL", "NATURAL", "LATERAL", "ONLY", "TABLESAMPLE", "FORCE", "USE",
        "IGNORE", "STRAIGHT_JOIN", "PROCEDURE", "INTO", "QUALIFY", "PARTITION",
    ];
    let tokens = tokens(sql);
    let on = |list: &[&str], w: &str| list.iter().any(|k| w.eq_ignore_ascii_case(k));
    if tokens.iter().enumerate().any(|(at, t)| matches!(t, Token::Word(w) if on(REFUSED, w)) && !matches!(at.checked_sub(1).map(|b| &tokens[b]), Some(Token::Dot))) {
        return None;
    }
    let keyword = |t: &Token| matches!(t, Token::Word(w) if on(KEYWORDS, w));
    let before = |at: usize| at.checked_sub(1).map(|b| &tokens[b]);
    let declared = with_names(&tokens);
    let with_name = |at: usize| declared.contains(&at);
    let lower = |t: &Token| t.name().map(str::to_ascii_lowercase);
    // What a row's source goes by, and those with every column.
    let mut sources: crate::det::HashSet<String> = tables.keys().map(|t| t.as_str().to_ascii_lowercase()).collect();
    let mut names: crate::det::HashSet<String> = tables.values().flat_map(|t| t.columns.iter()).map(|c| c.name.as_str().to_ascii_lowercase()).collect();
    for (at, token) in tokens.iter().enumerate() {
        if with_name(at) {
            sources.extend(lower(token));
            if let Some(close) = closing(&tokens, at + 1) {
                names.extend(tokens[at + 2..close].iter().filter_map(lower));
            }
        }
    }
    for (at, token) in tokens.iter().enumerate() {
        if keyword(token) || matches!(token, Token::Word(w) if w.starts_with(|c: char| c.is_ascii_digit())) {
            continue;
        }
        match before(at) {
            Some(b) if b.is("AS") => {
                sources.extend(lower(token));
                names.extend(lower(token));
            }
            // `FROM shops s`, `FROM (…) t`
            Some(b) if *b == Token::Close || (!keyword(b) && lower(b).is_some_and(|b| sources.contains(&b))) => sources.extend(lower(token)),
            _ => {}
        }
    }
    // `1 + 2 || '3'`: SQLite joins the texts first, where PostgreSQL adds first.
    let arithmetic = |at: usize| match &tokens[at] {
        Token::Op(op) if op == "+" || op == "-" => true,
        // Not `count(*)`, `t.*` or `SELECT *`.
        Token::Op(op) if op == "*" => before(at).is_some_and(|b| match b {
            Token::Close | Token::Text(_) | Token::Quoted(_) => true,
            Token::Word(_) => !keyword(b),
            _ => false,
        }),
        _ => false,
    };
    if tokens.iter().any(|t| *t == Token::Op("||".to_string())) && (0..tokens.len()).any(arithmetic) {
        return None;
    }
    let usings = tokens.iter().filter(|t| t.is("USING")).count();
    if usings > 1 {
        // SQLite's `*` has the merged columns in another order.
        return None;
    }
    let mut kept: Vec<Token> = Vec::new();
    let mut at = 0;
    while at < tokens.len() {
        let token = &tokens[at];
        let next = tokens.get(at + 1);
        let after_dot = before(at) == Some(&Token::Dot);
        match token {
            Token::Cast => {
                let whole = |t: &Token| match t {
                    Token::Word(w) => w.parse::<i64>().ok(),
                    _ => None,
                };
                let words = tokens[at + 1..].iter().take_while(|t| matches!(t, Token::Word(w) if ["character", "varying", "text", "bigint", "integer", "smallint"].contains(&w.as_str()))).count();
                let named: Vec<&str> = tokens[at + 1..at + 1 + words].iter().filter_map(Token::name).collect();
                let names_its_kind = match kept.as_slice() {
                    [.., Token::Text(_)] => matches!(named[..], ["text"] | ["character", "varying"]),
                    [.., Token::Open, n, Token::Close] | [.., n] if let Some(n) = whole(n) => match named[..] {
                        ["bigint"] => true,
                        ["integer"] => i32::try_from(n).is_ok(),
                        ["smallint"] => i16::try_from(n).is_ok(),
                        _ => false,
                    },
                    _ => false,
                };
                // `varying(3)` cuts the text, and `text[]` is an array.
                if !names_its_kind || matches!(tokens.get(at + 1 + words), Some(Token::Open)) || tokens.get(at + 1 + words) == Some(&Token::Op("[".to_string())) {
                    return None;
                }
                at += words;
            }
            Token::Word(w) if !after_dot && w.starts_with(|c: char| c.is_ascii_digit()) => {
                // A whole number past 64 bits is a rounded one there.
                let number = if w.chars().all(|c| c.is_ascii_digit()) { w.parse::<i64>().is_ok() } else { w.parse::<f64>().is_ok() };
                if !number || next == Some(&Token::Open) {
                    return None;
                }
                kept.push(token.clone());
            }
            Token::Word(w) if !after_dot && next != Some(&Token::Dot) && on(KEYWORDS, w) => {
                let taken = match next {
                    Some(Token::Open) => !on(NEVER_CALLED, w),
                    // `DISTINCT ON`, `EXCEPT ALL`
                    Some(n) if n.is("ON") => !token.is("DISTINCT"),
                    Some(n) if n.is("ALL") => !token.is("EXCEPT"),
                    _ => true,
                };
                // `IS UNKNOWN` and `IS DISTINCT FROM`
                let tested = !token.is("IS") || {
                    let of = next.filter(|n| n.is("NOT")).map_or(next, |_| tokens.get(at + 2));
                    of.is_some_and(|t| t.is("NULL") || t.is("TRUE") || t.is("FALSE"))
                };
                // `UNION DISTINCT`
                let distinct = !token.is("DISTINCT") || before(at).is_some_and(|b| b.is("SELECT") || *b == Token::Open);
                if !taken || !tested || !distinct {
                    return None;
                }
                kept.push(token.clone());
            }
            Token::Word(_) | Token::Quoted(_) => {
                let known = |set: &crate::det::HashSet<String>| lower(token).is_some_and(|n| set.contains(&n));
                let read = match next {
                    // `E'web'`, `DATE '2025-01-02'`
                    Some(Token::Text(_)) => false,
                    Some(Token::Open) => with_name(at) || (!after_dot && matches!(token, Token::Word(w) if on(FUNCTIONS, w))),
                    // Not a schema's or a database's name before the table's.
                    Some(Token::Dot) => !after_dot && known(&sources),
                    _ if after_dot => known(&names),
                    _ => known(&names) || known(&sources),
                };
                if !read {
                    return None;
                }
                kept.push(token.clone());
            }
            Token::Op(op) if !matches!(op.as_str(), "=" | "<>" | "!=" | "<" | ">" | "<=" | ">=" | "+" | "-" | "*" | "||") => return None,
            // `(SELECT …) UNION (SELECT …)`: SQLite takes no parenthesis around either.
            Token::Open if next.is_some_and(|t| t.is("SELECT") || t.is("WITH") || *t == Token::Open) => {
                let set = |t: Option<&Token>| t.is_some_and(|t| t.is("UNION") || t.is("EXCEPT"));
                let close = closing(&tokens, at)?;
                if at == 0 || set(before(at)) || set(tokens.get(close + 1)) || (before(at).is_some_and(|b| b.is("ALL")) && set(at.checked_sub(2).map(|b| &tokens[b]))) {
                    return None;
                }
                kept.push(token.clone());
            }
            // `WHERE 'true'`: a text alone is no condition there.
            Token::Text(_) if {
                let opens = tokens[..at].iter().rev().take_while(|t| **t == Token::Open).count();
                let asked = before(at - opens).is_some_and(|b| ["WHERE", "ON", "HAVING", "AND", "OR", "NOT", "WHEN"].iter().any(|k| b.is(k)));
                let closes = tokens[at + 1..].iter().take_while(|t| **t == Token::Close).count();
                let within = tokens[..at].iter().rposition(|t| t.is("BETWEEN")).is_some_and(|b| !tokens[b..at].iter().any(|t| t.is("WHERE")) && before(at).is_some_and(|t| t.is("AND")));
                asked && !within && !matches!(tokens.get(at + 1 + closes), Some(Token::Op(_) | Token::Cast)) && !tokens.get(at + 1 + closes).is_some_and(|t| ["IS", "IN", "BETWEEN", "NOT"].iter().any(|k| t.is(k)))
            } =>
            {
                return None;
            }
            _ => kept.push(token.clone()),
        }
        at += 1;
    }
    let text = |t: &Token| match t {
        Token::Word(w) | Token::Op(w) => w.clone(),
        Token::Quoted(w) => format!("\"{}\"", w.replace('"', "\"\"")),
        Token::Text(w) => format!("'{}'", w.replace('\'', "''")),
        Token::Open => "(".to_string(),
        Token::Close => ")".to_string(),
        Token::Comma => ",".to_string(),
        Token::Dot => ".".to_string(),
        Token::Cast => "::".to_string(),
    };
    let mut out = String::new();
    for (at, token) in kept.iter().enumerate() {
        let tight = |t: &Token| matches!(t, Token::Dot);
        if at > 0 && !tight(token) && !tight(&kept[at - 1]) && !matches!(token, Token::Comma | Token::Close) && kept[at - 1] != Token::Open {
            out.push(' ');
        }
        out.push_str(&text(token));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables() -> IndexMap<Symbol, Table> {
        let schema = crate::ingest::ingest_schema(
            br#"ActiveRecord::Schema.define do
  create_table "visits" do |t|
    t.bigint "user_id"
    t.boolean "short"
    t.datetime "created_at"
    t.string "tags", array: true
  end
  create_table "shops" do |t|
    t.string "name"
    t.integer "tier"
    t.datetime "created_at"
  end
end
"#,
            "db/schema.rb",
        )
        .expect("the schema ingests");
        schema.tables
    }

    fn read(sql: &str) -> Vec<(String, Option<ColumnType>)> {
        of(sql, &tables()).into_iter().map(|c| (c.name, c.kind.known().map(|(ty, _)| ty))).collect()
    }

    fn want(columns: &[(&str, Option<ColumnType>)]) -> Vec<(String, Option<ColumnType>)> {
        columns.iter().map(|(n, t)| (n.to_string(), t.clone())).collect()
    }

    const STR: ColumnType = ColumnType::String { limit: None };

    #[test]
    fn a_column_that_keeps_its_name_is_one() {
        assert_eq!(
            read("SELECT visits.id AS visit_id,\n visits.user_id,\n shops.tier,\n shops.created_at\n FROM (visits\n LEFT JOIN shops ON ((visits.id = shops.id)))\n WHERE (visits.short = true) ORDER BY visits.id;"),
            want(&[
                ("visit_id", Some(ColumnType::BigInt)),
                ("user_id", Some(ColumnType::BigInt)),
                ("tier", Some(ColumnType::Integer)),
                ("created_at", Some(ColumnType::DateTime)),
            ])
        );
        assert_eq!(read("select `s`.`name` AS `title`, `s`.`tier` from `shops` `s`, visits v"), want(&[("title", Some(STR)), ("tier", Some(ColumnType::Integer))]));
        assert_eq!(read("SELECT DISTINCT ON (s.tier) s.name, v.* FROM public.shops AS s JOIN visits v USING (id)").len(), 6);
    }

    #[test]
    fn an_hstore_cast_is_one_and_an_array_of_them_is_not() {
        assert_eq!(
            read("SELECT (s.name)::hstore AS one, array_agg(s.name)::hstore[] AS many FROM shops s"),
            want(&[("one", Some(ColumnType::Hstore)), ("many", None)])
        );
    }

    #[test]
    fn a_value_has_the_type_its_text_says() {
        assert_eq!(
            read(
                "SELECT count(*) AS visits_count, max(v.created_at) AS last_at, COALESCE(s.tier, (0)::bigint) AS tier, (0)::bigint AS zero, \
                 (v.user_id = s.id) AS own, s.name IS NOT NULL AS named, (SELECT x.name FROM shops x LIMIT 1) AS other, v.user_id - s.id AS gap, \
                 'a, b'::text AS words, EXTRACT(epoch FROM v.created_at) AS seconds, count(*), CASE WHEN v.short THEN 1 ELSE 0 END AS flag \
                 FROM visits v JOIN shops s ON v.id = s.id GROUP BY 1"
            ),
            want(&[
                ("visits_count", Some(ColumnType::BigInt)),
                ("last_at", Some(ColumnType::DateTime)),
                ("tier", Some(ColumnType::BigInt)),
                ("zero", Some(ColumnType::BigInt)),
                ("own", Some(ColumnType::Boolean)),
                ("named", Some(ColumnType::Boolean)),
                ("other", Some(STR)),
                ("gap", None),
                ("words", Some(ColumnType::Text)),
                ("seconds", None),
                ("count", Some(ColumnType::BigInt)),
                ("flag", None),
            ])
        );
    }

    /// Mastodon's `user_ips` and `instances`.
    #[test]
    fn a_subquery_a_with_and_a_union_name_the_columns() {
        assert_eq!(
            read("SELECT user_id, max(used_at) AS used_at FROM ( SELECT visits.user_id, visits.created_at AS used_at FROM visits UNION ALL SELECT shops.id, shops.created_at FROM shops) t0 GROUP BY user_id;"),
            want(&[("user_id", Some(ColumnType::BigInt)), ("used_at", Some(ColumnType::DateTime))])
        );
        assert_eq!(
            read(
                "WITH counts(title, total) AS ( SELECT shops.name, count(*) AS n FROM shops GROUP BY shops.name ), more AS MATERIALIZED (SELECT counts.total FROM counts) \
                 SELECT counts.title, counts.total, more.total AS again FROM counts, more UNION SELECT shops.name, 1, 2 FROM shops"
            ),
            want(&[("title", Some(STR)), ("total", Some(ColumnType::BigInt)), ("again", Some(ColumnType::BigInt))])
        );
    }

    #[test]
    fn a_value_of_two_types_has_the_one_that_holds_both() {
        assert_eq!(
            read("SELECT tier, name, 1 AS n, COALESCE(tier, 1.5) AS c, COALESCE(tier, name) AS d FROM shops UNION ALL SELECT 1.5, name, user_id, 1, name FROM shops, visits UNION SELECT 1, name, 2, 3, name FROM shops"),
            want(&[("tier", Some(ColumnType::Float)), ("name", Some(STR)), ("n", Some(ColumnType::BigInt)), ("c", Some(ColumnType::Float)), ("d", None)])
        );
        assert_eq!(
            read("WITH j(id, name) AS (SELECT * FROM (SELECT s.name, s.id FROM shops s) a JOIN (SELECT v.id FROM visits v) b USING (id)) SELECT j.id, j.name FROM j"),
            want(&[("id", Some(ColumnType::BigInt)), ("name", Some(STR))])
        );
        assert_eq!(read("SELECT $$ FROM shops $$ AS note, $x$a$$b$x$ AS other, visits.user_id FROM visits").len(), 3);
        assert_eq!(sqlite_definition("SELECT 1e-3 AS rate, 1. AS one, $$it's$$ AS note", &tables()).as_deref(), Some("SELECT 1e-3 AS rate, 1. AS one, 'it''s' AS note"));
    }

    #[test]
    fn a_null_takes_the_type_beside_it() {
        assert_eq!(
            read("SELECT s.tier, COALESCE(s.tier, NULL) AS c, NULL AS n, s.tier AS t, NULL AS none FROM shops s UNION ALL SELECT NULL, 1, s.name, foo(1), NULL FROM shops s"),
            want(&[("tier", Some(ColumnType::Integer)), ("c", Some(ColumnType::BigInt)), ("n", Some(STR)), ("t", None), ("none", None)])
        );
        let arrays = common([Kind::Known(ColumnType::Integer, true), Kind::Known(ColumnType::BigInt, true)]);
        assert_eq!(arrays, Kind::Known(ColumnType::BigInt, true));
        assert_eq!(common([Kind::Known(ColumnType::Integer, true), Kind::Known(ColumnType::Integer, false)]), Kind::Unknown);
    }

    #[test]
    fn using_merges_in_its_own_query_alone() {
        let label = |sql: &str| read(sql).into_iter().next();
        assert_eq!(
            label("WITH c(label, id) AS (SELECT * FROM (SELECT shops.name, shops.id FROM shops JOIN visits USING (id)) t) SELECT c.label FROM c"),
            Some(("label".to_string(), Some(STR)))
        );
        assert_eq!(read("SELECT * FROM (visits JOIN shops USING (id)) v").iter().filter(|(n, _)| n == "id").count(), 1);
        assert_eq!(read("SELECT visits.id AS visit_id /* a /* b */ , x AS y, z AS w */ FROM visits").len(), 1);
        assert_eq!(read("SELECT visits.id AS a /* one /* two */, visits.user_id FROM visits").len(), 2);
        assert!(sqlite_definition("WITH \"counts\"(title, n) AS (SELECT name, count(*) FROM shops GROUP BY name) SELECT \"counts\".* FROM \"counts\"", &tables()).is_some());
    }

    #[test]
    fn a_joined_group_under_an_alias_is_one_source() {
        let id = ("id".to_string(), Some(ColumnType::BigInt));
        assert_eq!(read("SELECT v.user_id AS uid FROM (visits JOIN shops USING (id)) v"), want(&[("uid", Some(ColumnType::BigInt))]));
        let all = read("SELECT v.* FROM (visits JOIN shops USING (id)) AS v");
        assert_eq!(all.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["id", "user_id", "short", "created_at", "tags", "name", "tier"]);
        assert_eq!(all.first(), Some(&id));
        assert_eq!(read("SELECT shops.tier FROM (visits JOIN shops USING (id)) WHERE shops.id = 1"), want(&[("tier", Some(ColumnType::Integer))]));
    }

    /// PostgreSQL's order: the outer join's columns, then those of the join on its left.
    #[test]
    fn a_later_using_comes_first() {
        let names: Vec<String> = read("SELECT * FROM (SELECT 1 AS x, 2 AS a, 3 AS y) a JOIN (SELECT 1 AS x, 2 AS b) b USING (x) JOIN (SELECT 3 AS y, 4 AS c) c USING (y)").into_iter().map(|c| c.0).collect();
        assert_eq!(names, ["y", "x", "a", "b", "c"]);
    }

    #[test]
    fn a_mysql_comment_ends_at_its_first_close() {
        let columns = read("SELECT visits.id AS a /* one /* two */, `visits`.`user_id` AS b FROM visits WHERE note = '*/'");
        assert_eq!(columns.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        // PostgreSQL's nests, with a backtick in a text.
        let columns = read("SELECT visits.id AS a /* x /* y */ z */, '`' AS b FROM visits");
        assert_eq!(columns.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn an_order_or_a_sum_not_followed_gives_no_type() {
        let columns = read("SELECT * FROM (SELECT 1 AS x) a JOIN (SELECT 1 AS x) b USING (x), (SELECT 'c' AS y) c JOIN (SELECT 'd' AS y) d USING (y)");
        assert!(columns.iter().all(|c| c.1.is_none()), "{columns:?}");
        assert_eq!(read("SELECT 1::bigint + 0.5 AS amount, '{}'::text[] AS none"), want(&[("amount", None), ("none", Some(ColumnType::Text))]));
    }

    #[test]
    fn an_array_stays_one_and_a_text_unread_gives_none() {
        let tables = IndexMap::default();
        assert!(of("VALUES (1, 2)", &tables).is_empty());
        assert!(of("SELECT (", &tables).is_empty());
        assert!(of("", &tables).is_empty());
        assert_eq!(of("SELECT t.a, t.b AS c FROM missing t", &tables).iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["a", "c"]);
    }

    #[test]
    fn sqlite_takes_a_query_it_reads_alike() {
        let tables = tables();
        let same = |sql: &str| sqlite_definition(sql, &tables);
        assert_eq!(
            same("SELECT visits.id AS visit_id,\n visits.\"short\"\n FROM (visits\n JOIN shops ON ((visits.id = shops.id)))\n WHERE ((shops.name)<>'it''s'::text) AND tier >= (0)::bigint;").as_deref(),
            Some("SELECT visits.id AS visit_id, visits.\"short\" FROM (visits JOIN shops ON ((visits.id = shops.id))) WHERE ((shops.name) <> 'it''s') AND tier >= (0)")
        );
        assert_eq!(
            same("WITH counts(title, n) AS (SELECT s.name, count(*) FROM shops s GROUP BY s.name) SELECT counts.*, 1.5 AS rate FROM counts").as_deref(),
            Some("WITH counts (title, n) AS (SELECT s.name, count (*) FROM shops s GROUP BY s.name) SELECT counts.*, 1.5 AS rate FROM counts")
        );
        for taken in [
            "SELECT t.n FROM (WITH c(n) AS (SELECT id FROM shops) SELECT c.n FROM c) t",
            "SELECT id FROM shops WHERE 'a' = name AND name BETWEEN 'a' AND 'b'",
            "SELECT count(DISTINCT tier) AS n FROM shops",
            "SELECT count(*) AS n, name || 'x' AS m FROM shops GROUP BY name",
        ] {
            assert!(same(taken).is_some(), "{taken}");
        }
        for other in [
            "SELECT id::text FROM shops",
            "SELECT DISTINCT ON (tier) name FROM shops",
            "SELECT name FROM shops WHERE name ILIKE 'a%'",
            "SELECT EXTRACT(epoch FROM created_at) AS s FROM shops",
            "SELECT now() AS at",
            "SELECT name FROM shops WHERE tier = ANY (ARRAY[1, 2])",
            "SELECT 7 / 2 AS half",
            "SELECT data ->> 'a' AS a FROM shops",
            "SELECT '{}'::text[] AS none",
            "SELECT 1.5::integer AS n",
            "SELECT 70000::smallint AS n",
            "SELECT 'web'::character varying(3) AS kind",
            "SELECT \"now\"() AS at",
            "SELECT pg_catalog.lower('A') AS a",
            "SELECT E'web' AS note",
            "SELECT e.name, E'web' AS note FROM shops e",
            "SELECT short IS UNKNOWN AS value FROM visits",
            "SELECT short IS NOT UNKNOWN AS value FROM visits",
            "SELECT tier IS DISTINCT FROM id AS value FROM shops",
            "SELECT visits.id AS visit_id FROM visits OFFSET 1",
            "SELECT visits.id AS visit_id FROM public.visits",
            "SELECT visits.id AS visit_id FROM visits LIMIT 1",
            "SELECT visits.id AS visit_id FROM visits FOR UPDATE",
            "SELECT visits.id AS visit_id FROM visits RIGHT JOIN shops ON true",
            "SELECT public.visits.id AS visit_id FROM visits",
            "SELECT id FROM shops ORDER BY tier LIMIT 1",
            "SELECT id FROM shops UNION SELECT id FROM visits INTERSECT SELECT tier FROM shops",
            "(SELECT id FROM shops) UNION (SELECT id FROM visits)",
            "SELECT id FROM shops EXCEPT ALL SELECT id FROM visits",
            "SELECT 0x1F AS n",
            "SELECT id FROM shops WHERE 1 + 2 || '3' = '33'",
            "SELECT 2 * tier || name AS n FROM shops",
            "SELECT 4 / tier || name AS n FROM shops",
            "SELECT 4 % tier || name AS n FROM shops",
            "SELECT 9223372036854775808 AS n",
            "SELECT 1 AS n UNION DISTINCT SELECT 2 AS n",
            "SELECT sum(tier) AS n FROM shops",
            "WITH c AS (SELECT 1 AS x) SELECT 1 AS a, now() AS t FROM c",
            "SELECT id FROM visits WHERE 'true'",
            "SELECT id FROM visits WHERE (short AND ('true'))",
            "SELECT \"missing\" AS n FROM shops",
            "SELECT lower(name) AS n FROM shops",
            "SELECT * FROM shops JOIN visits USING (id) JOIN shops t USING (tier)",
        ] {
            assert_eq!(same(other), None, "{other}");
        }
    }
}
