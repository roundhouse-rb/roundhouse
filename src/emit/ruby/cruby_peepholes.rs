//! CRuby-only AST peepholes, loop fusions, constant-regexp prefilters,
//! per-request pure class-method memoization, and zero-Time DB timestamp
//! ISO-8601/JSON lowerings.
//!
//! Runs ONLY on the CRuby target (`cruby == true`); Spinel and strict targets
//! keep their shared IR untouched.

use crate::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{BoolOpKind, Expr, ExprNode, InterpPart, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;
use crate::ColumnType;
use crate::ty::Ty;

/// Collect `(ModelClassId -> Set<synthetic_datetime_col>)` for every model
/// whose datetime/time columns use the synthesized `@<col>_raw` reader (no
/// hand-written override on the model class).
pub(super) fn collect_model_datetime_columns(app: &App) -> HashMap<ClassId, HashSet<Symbol>> {
    let mut out: HashMap<ClassId, HashSet<Symbol>> = HashMap::default();
    for model in &app.models {
        let Some(table) = app.schema.tables.get(&model.table.0) else { continue };
        let user_methods: HashSet<&str> = model
            .methods()
            .filter(|m| m.receiver == MethodReceiver::Instance)
            .map(|m| m.name.as_str())
            .collect();
        let mut cols = HashSet::default();
        for col in &table.columns {
            if matches!(col.col_type, ColumnType::DateTime | ColumnType::Time)
                && !user_methods.contains(col.name.as_str())
            {
                cols.insert(col.name.clone());
            }
        }
        if !cols.is_empty() {
            out.insert(model.name.clone(), cols);
        }
    }
    out
}

/// Apply all CRuby peepholes to a slice of lowered classes (models, controllers,
/// or library classes).
pub(super) fn apply(
    lcs: &mut [LibraryClass],
    app: &App,
    model_dt_cols: &HashMap<ClassId, HashSet<Symbol>>,
    is_models: bool,
) {
    let model_names: HashSet<&str> = app.models.iter().map(|m| m.name.0.as_str()).collect();
    let global_norm_methods = collect_global_strip_downcase_methods(app, lcs);
    let data_defines = collect_global_data_defines(app, lcs);
    let declared_consts = collect_declared_consts(app, lcs);
    let mut tmp_counter: usize = 0;

    for lc in lcs.iter_mut() {
        let regex_consts = collect_regex_constants(lc);
        let norm_methods = collect_strip_downcase_class_methods(lc);
        let own_dt_cols = model_dt_cols.get(&lc.name);
        let is_ar_model = is_models || model_names.contains(lc.name.0.as_str());
        let current_class = lc.name.0.as_str().to_string();

        // Run pure-scan class-method memoization BEFORE peepholes so purity
        // analysis sees the idiomatic Enumerable chain (`compact.flat_map` etc.)
        // before loop fusions introduce local `while`/`concat` temporaries;
        // `rewrite_peepholes` then optimizes the memoized body inside the wrapper.
        if !is_ar_model && !lc.is_module {
            memoize_pure_scan_class_methods(lc);
        }

        for method in lc.methods_mut() {
            let uses_last_match = expr_reads_last_match(&method.body, &regex_consts);
            let outer_locals = collect_method_outer_locals(method);
            let ctx = PeepholeCtx {
                current_class: &current_class,
                regex_consts: &regex_consts,
                norm_methods: &norm_methods,
                global_norm_methods: &global_norm_methods,
                data_defines: &data_defines,
                declared_consts: &declared_consts,
                outer_locals: &outer_locals,
                model_dt_cols,
                own_dt_cols: if method.receiver == MethodReceiver::Instance { own_dt_cols } else { None },
                uses_last_match,
            };
            rewrite_peepholes(&mut method.body, &ctx, false, false, &mut tmp_counter);
        }
    }
}

struct PeepholeCtx<'a> {
    current_class: &'a str,
    regex_consts: &'a HashMap<String, RegexPrefilter>,
    norm_methods: &'a HashSet<String>,
    global_norm_methods: &'a HashSet<(String, String)>,
    data_defines: &'a HashMap<String, DataDefineInfo>,
    declared_consts: &'a HashSet<String>,
    outer_locals: &'a HashSet<String>,
    model_dt_cols: &'a HashMap<ClassId, HashSet<Symbol>>,
    own_dt_cols: Option<&'a HashSet<Symbol>>,
    uses_last_match: bool,
}

#[derive(Clone)]
struct DataDefineInfo {
    full_name: String,
    members: Vec<String>,
    has_custom_init: bool,
    has_custom_to_h: bool,
}

/// A resolved constant regexp pattern and its regex option flags.
#[derive(Clone)]
struct ResolvedRegex {
    source: String,
    case_insensitive: bool,
    extended: bool,
}

/// Required literal prefilter extracted from a `ResolvedRegex`.
#[derive(Clone)]
struct RegexPrefilter {
    exact: Option<String>,
    ci_pattern: Option<String>,
}

fn collect_regex_constants(lc: &LibraryClass) -> HashMap<String, RegexPrefilter> {
    let mut resolved: HashMap<String, ResolvedRegex> = HashMap::default();
    let mut str_consts: HashMap<String, String> = HashMap::default();
    let cls_prefix = format!("{}::", lc.name.0.as_str());
    for (name, val) in lc.constants() {
        if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*val.node
            && method.as_str() == "freeze"
            && args.is_empty()
            && let ExprNode::Lit { value: Literal::Str { value } } = &*unwrap_freeze(r).node
        {
            str_consts.insert(name.as_str().to_string(), value.clone());
        } else if let Some(rr) = resolve_regex_expr(val, &resolved, &str_consts, &cls_prefix) {
            resolved.insert(name.as_str().to_string(), rr);
        }
    }
    let mut out = HashMap::default();
    for (name, rr) in &resolved {
        if let Some(pf) = extract_prefilter(rr) {
            out.insert(name.clone(), pf.clone());
            out.insert(format!("{cls_prefix}{name}"), pf);
        }
    }
    out
}

fn unwrap_freeze(mut e: &Expr) -> &Expr {
    while let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node {
        if method.as_str() == "freeze" && args.is_empty() {
            e = r;
        } else {
            break;
        }
    }
    e
}

fn resolve_regex_expr(
    e: &Expr,
    known: &HashMap<String, ResolvedRegex>,
    str_consts: &HashMap<String, String>,
    cls_prefix: &str,
) -> Option<ResolvedRegex> {
    let e = unwrap_freeze(e);
    match &*e.node {
        ExprNode::Lit { value: Literal::Regex { pattern, flags } } => Some(ResolvedRegex {
            source: pattern.clone(),
            case_insensitive: flags.contains('i'),
            extended: flags.contains('x'),
        }),
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "new"
                && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Regexp")
                && !args.is_empty()
                && args.len() <= 2 =>
        {
            let source = resolve_regex_source_str(&args[0], known, str_consts, cls_prefix)?;
            let flags_int = if args.len() == 2 {
                match &*args[1].node {
                    ExprNode::Lit { value: Literal::Int { value } } => *value,
                    _ => return None,
                }
            } else {
                0
            };
            Some(ResolvedRegex {
                source,
                case_insensitive: (flags_int & 1) != 0,
                extended: (flags_int & 2) != 0,
            })
        }
        _ => None,
    }
}

fn resolve_regex_source_str(
    e: &Expr,
    known: &HashMap<String, ResolvedRegex>,
    str_consts: &HashMap<String, String>,
    cls_prefix: &str,
) -> Option<String> {
    let e = unwrap_freeze(e);
    match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        ExprNode::StringInterp { parts } => {
            let mut out = String::new();
            for p in parts {
                match p {
                    InterpPart::Text { value } => out.push_str(value),
                    InterpPart::Expr { expr } => {
                        let part = resolve_regex_source_part(expr, known, str_consts, cls_prefix)?;
                        out.push_str(&part);
                    }
                }
            }
            Some(out)
        }
        _ => resolve_regex_source_part(e, known, str_consts, cls_prefix),
    }
}

fn resolve_regex_source_part(
    e: &Expr,
    known: &HashMap<String, ResolvedRegex>,
    str_consts: &HashMap<String, String>,
    cls_prefix: &str,
) -> Option<String> {
    if let ExprNode::Const { path } = &*e.node {
        let joined = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        let stripped = joined.strip_prefix(cls_prefix).unwrap_or(&joined);
        if let Some(s) = str_consts.get(stripped) {
            return Some(s.clone());
        }
    }
    if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node
        && method.as_str() == "source"
        && args.is_empty()
        && let ExprNode::Const { path } = &*r.node
    {
        let joined = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        let stripped = joined.strip_prefix(cls_prefix).unwrap_or(&joined);
        if let Some(rr) = known.get(stripped) {
            return Some(rr.source.clone());
        }
    }
    None
}

/// Extract conservative required literal substrings from top-level concatenated
/// segments of a regex pattern (never crossing top-level `|`, groups `(...)`,
/// char classes `[...]`, or zero-possible quantifiers `?`, `*`, `{0,...}`).
fn extract_prefilter(rr: &ResolvedRegex) -> Option<RegexPrefilter> {
    let bytes = rr.source.as_bytes();
    let n = bytes.len();
    // Bail out on top-level alternation `|`.
    let mut i = 0;
    let mut depth = 0usize;
    let mut in_class = false;
    while i < n {
        let b = bytes[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if rr.extended && !in_class && b == b'#' {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if in_class {
            if b == b'[' && i + 1 < n && matches!(bytes[i + 1], b':' | b'=' | b'.') {
                let delim = bytes[i + 1];
                i += 2;
                while i + 1 < n && !(bytes[i] == delim && bytes[i + 1] == b']') {
                    i += 1;
                }
                i = (i + 2).min(n);
                continue;
            }
            if b == b'[' {
                // Nested character class (e.g. `[[a-z]&&[^c]]`): decline extraction.
                return None;
            }
            if b == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'[' => {
                in_class = true;
                // Leading `]` (or `^]`) inside a character class is literal, not the closing bracket.
                if i + 1 < n && bytes[i + 1] == b'^' {
                    i += 1;
                }
                if i + 1 < n && bytes[i + 1] == b']' {
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'|' if depth == 0 => return None,
            _ => {}
        }
        i += 1;
    }

    // Collect required top-level literal runs.
    let mut runs: Vec<String> = Vec::new();
    let mut cur = String::new();
    i = 0;
    while i < n {
        let b = bytes[i];
        if rr.extended && matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
            continue;
        }
        if rr.extended && b == b'#' {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'[' {
            if !cur.is_empty() {
                runs.push(std::mem::take(&mut cur));
            }
            i += 1;
            if i < n && bytes[i] == b'^' {
                i += 1;
            }
            if i < n && bytes[i] == b']' {
                i += 1;
            }
            while i < n {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == b'[' && i + 1 < n && matches!(bytes[i + 1], b':' | b'=' | b'.') {
                    let delim = bytes[i + 1];
                    i += 2;
                    while i + 1 < n && !(bytes[i] == delim && bytes[i + 1] == b']') {
                        i += 1;
                    }
                    i = (i + 2).min(n);
                } else if bytes[i] == b']' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            i = skip_quantifier(bytes, i);
            continue;
        }
        if b == b'(' {
            // Decline prefilter extraction for inline option modifiers (`(?i)`,
            // `(?-i)`, `(?m:...)`) or any `(?...)` construct not explicitly handled.
            if i + 2 < n
                && bytes[i + 1] == b'?'
                && !matches!(bytes[i + 2], b':' | b'<' | b'=' | b'!' | b'>')
            {
                return None;
            }
            if !cur.is_empty() {
                runs.push(std::mem::take(&mut cur));
            }
            let mut d = 1usize;
            let mut cls = false;
            i += 1;
            while i < n && d > 0 {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if rr.extended && !cls && bytes[i] == b'#' {
                    while i < n && bytes[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                if cls {
                    if bytes[i] == b'[' && i + 1 < n && matches!(bytes[i + 1], b':' | b'=' | b'.') {
                        return None;
                    }
                    if bytes[i] == b']' {
                        cls = false;
                    }
                } else {
                    match bytes[i] {
                        b'[' => cls = true,
                        b'(' => d += 1,
                        b')' => d -= 1,
                        _ => {}
                    }
                }
                i += 1;
            }
            let q_i = if rr.extended { skip_extended_ws_and_comments(bytes, i) } else { i };
            i = skip_quantifier(bytes, q_i);
            continue;
        }
        if matches!(b, b'.' | b'^' | b'$' | b'*' | b'+' | b'?' | b'{' | b'}' | b')') {
            if !cur.is_empty() {
                runs.push(std::mem::take(&mut cur));
            }
            i += 1;
            continue;
        }
        // Single literal atom (escaped punctuation or plain ASCII byte).
        let (ch, next_i) = if b == b'\\' {
            if i + 1 >= n {
                break;
            }
            let esc = bytes[i + 1];
            if matches!(esc, b'.' | b'/' | b':' | b'-' | b'_' | b'@' | b'#' | b'!' | b'?' | b'+' | b'*' | b'(' | b')' | b'[' | b']') {
                (esc as char, i + 2)
            } else if matches!(esc, b'x' | b'u' | b'c' | b'C' | b'M' | b'p' | b'P' | b'k' | b'g' | b'0'..=b'9') {
                // Multi-byte escape with operands (e.g. `\x61`, `\u{61}`, `\p{Word}`,
                // `\k<name>`, octal): decline extraction rather than reading its
                // operand bytes as literal text.
                return None;
            } else {
                if !cur.is_empty() {
                    runs.push(std::mem::take(&mut cur));
                }
                i += 2;
                let q_i = if rr.extended { skip_extended_ws_and_comments(bytes, i) } else { i };
                i = skip_quantifier(bytes, q_i);
                continue;
            }
        } else if b.is_ascii() {
            (b as char, i + 1)
        } else {
            if !cur.is_empty() {
                runs.push(std::mem::take(&mut cur));
            }
            i += 1;
            continue;
        };

        // Check if this single atom is made optional by `?`, `*`, `{0,...}`, or `{,n}`.
        // In extended (`/x`) mode, whitespace and `# ...\n` comments between the atom
        // and its quantifier are ignored by Onigmo (`RX = /foo ?/x` makes the 2nd `o` optional).
        let q_i = if rr.extended { skip_extended_ws_and_comments(bytes, next_i) } else { next_i };
        let optional = q_i < n
            && (bytes[q_i] == b'?'
                || bytes[q_i] == b'*'
                || (bytes[q_i] == b'{'
                    && q_i + 1 < n
                    && (bytes[q_i + 1] == b'0' || bytes[q_i + 1] == b',')));
        if optional {
            if !cur.is_empty() {
                runs.push(std::mem::take(&mut cur));
            }
            i = skip_quantifier(bytes, q_i);
        } else {
            cur.push(ch);
            let after_q = skip_quantifier(bytes, q_i);
            if after_q != q_i {
                runs.push(std::mem::take(&mut cur));
                i = after_q;
            } else {
                i = next_i;
            }
        }
    }
    if !cur.is_empty() {
        runs.push(cur);
    }

    // Pick best case-invariant substring (no ASCII letters, length >= 2, e.g. `"://"`)
    // and best longer literal substring (length >= 4, e.g. `"github.com/"` or `"/pull/"`).
    let mut best_exact: Option<String> = None;
    let mut best_ci: Option<String> = None;

    for run in &runs {
        if !rr.case_insensitive {
            if run.len() >= 3 && best_exact.as_ref().is_none_or(|b| run.len() > b.len()) {
                best_exact = Some(run.clone());
            }
        } else {
            // Extract longest case-invariant (non-alphabetic) sub-slice inside `run` (e.g. "://").
            let mut non_alpha = String::new();
            for ch in run.chars() {
                if !ch.is_ascii_alphabetic() {
                    non_alpha.push(ch);
                } else {
                    if non_alpha.len() >= 2 && best_exact.as_ref().is_none_or(|b| non_alpha.len() > b.len()) {
                        best_exact = Some(non_alpha.clone());
                    }
                    non_alpha.clear();
                }
            }
            if non_alpha.len() >= 2 && best_exact.as_ref().is_none_or(|b| non_alpha.len() > b.len()) {
                best_exact = Some(non_alpha);
            }
            if run.len() >= 4 && best_ci.as_ref().is_none_or(|b| run.len() > b.len()) {
                best_ci = Some(run.clone());
            }
        }
    }

    if best_exact.is_none() && best_ci.is_none() {
        return None;
    }
    let ci_pattern = best_ci.map(|s| escape_regex_literal(&s));
    Some(RegexPrefilter { exact: best_exact, ci_pattern })
}

fn skip_quantifier(bytes: &[u8], mut i: usize) -> usize {
    let n = bytes.len();
    if i < n && matches!(bytes[i], b'?' | b'*' | b'+') {
        i += 1;
        if i < n && matches!(bytes[i], b'?' | b'+') {
            i += 1;
        }
    } else if i < n && bytes[i] == b'{' {
        let mut j = i + 1;
        while j < n && (bytes[j].is_ascii_digit() || bytes[j] == b',') {
            j += 1;
        }
        if j < n && bytes[j] == b'}' {
            i = j + 1;
            if i < n && matches!(bytes[i], b'?' | b'+') {
                i += 1;
            }
        }
    }
    i
}

fn escape_regex_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        if matches!(ch, '.' | '/' | '\\' | '+' | '*' | '?' | '^' | '$' | '(' | ')' | '[' | ']' | '{' | '}' | '|') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Detect trivial class methods like `def self.normalize_tag(tag); return "" unless tag.is_a?(String); tag.strip.downcase; end`
/// whose behavior on String inputs is identically `x.strip.downcase`.
fn collect_strip_downcase_class_methods(lc: &LibraryClass) -> HashSet<String> {
    let mut out = HashSet::default();
    for m in lc.methods() {
        if m.receiver != MethodReceiver::Class || m.params.len() != 1 || m.block_param.is_some() {
            continue;
        }
        let param = m.params[0].name.as_str();
        if is_strip_downcase_method_body(&m.body, param) {
            out.insert(m.name.as_str().to_string());
        }
    }
    out
}

fn is_strip_downcase_expr(e: &Expr, var: &str) -> bool {
    let ExprNode::Send { recv: Some(r1), method: m1, args: a1, block: None, .. } = &*e.node else {
        return false;
    };
    if m1.as_str() != "downcase" || !a1.is_empty() {
        return false;
    }
    let ExprNode::Send { recv: Some(r2), method: m2, args: a2, block: None, .. } = &*r1.node else {
        return false;
    };
    if m2.as_str() != "strip" || !a2.is_empty() {
        return false;
    }
    match &*r2.node {
        ExprNode::Var { name, .. } => name.as_str() == var,
        ExprNode::Send { recv: Some(r3), method: m3, args: a3, block: None, .. }
            if m3.as_str() == "to_s" && a3.is_empty() =>
        {
            matches!(&*r3.node, ExprNode::Var { name, .. } if name.as_str() == var)
        }
        _ => false,
    }
}

fn is_strip_downcase_method_body(body: &Expr, param: &str) -> bool {
    if is_strip_downcase_expr(body, param) {
        return true;
    }
    if let ExprNode::Seq { exprs } = &*body.node
        && exprs.len() == 2
        && is_strip_downcase_expr(&exprs[1], param)
    {
        // Guard form: `return "" unless param.is_a?(String)` -> lowered to
        // `if param.is_a?(String); nil; else; return ""; end`
        if let ExprNode::If { cond, then_branch, else_branch } = &*exprs[0].node
            && matches!(&*then_branch.node, ExprNode::Lit { value: Literal::Nil })
            && matches!(
                &*else_branch.node,
                ExprNode::Return { value }
                    if matches!(&*value.node, ExprNode::Lit { value: Literal::Str { value } } if value.is_empty())
            )
            && let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*cond.node
            && method.as_str() == "is_a?"
            && args.len() == 1
            && matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == param)
            && matches!(&*args[0].node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "String"))
        {
            return true;
        }
    }
    false
}

fn skip_extended_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    let n = bytes.len();
    while i < n {
        if matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        } else if bytes[i] == b'#' {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
        } else {
            break;
        }
    }
    i
}

fn expr_reads_last_match(e: &Expr, regex_consts: &HashMap<String, RegexPrefilter>) -> bool {
    // Form A (`to_enum(:scan, CONST).map { Regexp.last_match[0] }`) and Form C
    // (`to_enum(:scan, CONST).map { Regexp.last_match }`) are rewritten to
    // `ActiveSupport._rh_scan_prefiltered(<str>, CONST, ..., true | :match)`, so
    // their own block's `Regexp.last_match` is consumed by the rewrite itself and
    // must not disable prefiltering for itself (still inspect `<str>` and sibling exprs).
    if let ExprNode::Send { recv: Some(map_recv), method: map_m, args: map_args, block: Some(map_blk), .. } =
        &*e.node
        && map_m.as_str() == "map"
        && map_args.is_empty()
        && let ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } = &*map_blk.node
        && params.is_empty()
        && rest_param.is_none()
        && extra_params.is_empty()
        && block_param.is_none()
        && (is_last_match_zero(body) || is_last_match_obj(body))
        && let ExprNode::Send { recv: Some(src), method: te_m, args: te_args, block: None, .. } = &*map_recv.node
        && te_m.as_str() == "to_enum"
        && te_args.len() == 2
        && matches!(&*te_args[0].node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "scan")
        && lookup_regex_const(&te_args[1], regex_consts).is_some()
    {
        return expr_reads_last_match(src, regex_consts);
    }
    if let Some(init_expr) = match_sub_rules_reduce(e) {
        return expr_reads_last_match(init_expr, regex_consts);
    }
    match &*e.node {
        ExprNode::Send { recv: Some(r), method, .. }
            if method.as_str() == "last_match"
                && matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "Regexp")) =>
        {
            return true;
        }
        ExprNode::Var { name, .. }
            if matches!(name.as_str(), "$~" | "$&" | "$`" | "$'" | "$+" | "$1" | "$2" | "$3" | "$4" | "$5") =>
        {
            return true;
        }
        _ => {}
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found |= expr_reads_last_match(c, regex_consts));
    found
}

fn block_has_include_prefilter(body: &Expr) -> bool {
    let ExprNode::Seq { exprs } = &*body.node else { return false };
    exprs.iter().any(|st| {
        let mut found = false;
        fn walk(e: &Expr, found: &mut bool) {
            if let ExprNode::Send { method, .. } = &*e.node
                && method.as_str() == "include?"
            {
                *found = true;
                return;
            }
            e.node.for_each_child(&mut |c| walk(c, found));
        }
        walk(st, &mut found);
        found
    })
}

/// Collect `(ClassName, MethodName)` across all models and library classes in
/// the app for trivial `strip.downcase` single-argument normalizer class methods.
fn collect_global_strip_downcase_methods(
    app: &App,
    lcs: &[LibraryClass],
) -> HashSet<(String, String)> {
    let mut out = HashSet::default();
    let mut scan_method = |cls: &str, m: &MethodDef| {
        if m.receiver != MethodReceiver::Class || m.params.len() != 1 || m.block_param.is_some() {
            return;
        }
        let param = m.params[0].name.as_str();
        if is_strip_downcase_method_body(&m.body, param) {
            out.insert((cls.to_string(), m.name.as_str().to_string()));
        }
    };
    for model in &app.models {
        let cls = model.name.0.as_str();
        for m in model.methods() {
            scan_method(cls, m);
        }
    }
    for lc in app.library_classes.iter().chain(lcs.iter()) {
        let cls = lc.name.0.as_str();
        for m in lc.methods() {
            scan_method(cls, m);
        }
    }
    out
}

/// Extract ordered member names from `Data.define(:a, :b, ...)`.
fn extract_data_define_members(val: &Expr) -> Option<(Vec<String>, bool)> {
    let cur = unwrap_freeze(val);
    let ExprNode::Send { recv: Some(r), method, args, block, .. } = &*cur.node else {
        return None;
    };
    if method.as_str() != "define" || args.is_empty() {
        return None;
    }
    let is_data = matches!(
        &*r.node,
        ExprNode::Const { path } if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["Data"])
    );
    if !is_data {
        return None;
    }
    let mut members = Vec::with_capacity(args.len());
    let mut seen = HashSet::default();
    for arg in args {
        let ExprNode::Lit { value: Literal::Sym { value } } = &*arg.node else {
            return None;
        };
        let s = value.as_str().to_string();
        if !seen.insert(s.clone()) {
            return None;
        }
        members.push(s);
    }
    Some((members, block.is_some()))
}

/// Collect all `Data.define(:m1, :m2, ...)` value classes declared anywhere in
/// the app, recording whether the lifted DataFactory class defines custom
/// `initialize` / `new` or `to_h`.
fn collect_global_data_defines(
    app: &App,
    lcs: &[LibraryClass],
) -> HashMap<String, DataDefineInfo> {
    if app.library_classes.iter().chain(lcs.iter()).any(|lc| lc.name.0.as_str() == "Data") {
        return HashMap::default();
    }
    let mut custom_init: HashSet<String> = HashSet::default();
    let mut custom_to_h: HashSet<String> = HashSet::default();
    for lc in app.library_classes.iter().chain(lcs.iter()) {
        let name = lc.name.0.as_str();
        let has_mixins = lc.includes().next().is_some()
            || lc.has_calls()
            || !lc.conditional_definitions.is_empty();
        if has_mixins {
            custom_init.insert(name.to_string());
            custom_to_h.insert(name.to_string());
        }
        for m in lc.methods() {
            let mn = m.name.as_str();
            if (m.receiver == MethodReceiver::Instance && mn == "initialize")
                || (m.receiver == MethodReceiver::Class && mn == "new")
            {
                custom_init.insert(name.to_string());
            }
            if m.receiver == MethodReceiver::Instance && mn == "to_h" {
                custom_to_h.insert(name.to_string());
            }
        }
    }

    let mut out: HashMap<String, DataDefineInfo> = HashMap::default();
    let mut record = |owner: &str, cname: &str, val: &Expr| {
        if let Some((members, inline_block)) = extract_data_define_members(val) {
            let full_name = if owner.is_empty() {
                cname.to_string()
            } else {
                format!("{owner}::{cname}")
            };
            let info = DataDefineInfo {
                has_custom_init: inline_block || custom_init.contains(&full_name),
                has_custom_to_h: inline_block || custom_to_h.contains(&full_name),
                full_name: full_name.clone(),
                members,
            };
            out.insert(full_name, info);
        }
    };

    for lc in app.library_classes.iter().chain(lcs.iter()) {
        let owner = lc.name.0.as_str();
        for (cname, val) in lc.constants() {
            record(owner, cname.as_str(), val);
        }
    }
    for model in &app.models {
        let owner = model.name.0.as_str();
        for item in &model.body {
            if let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item
                && let ExprNode::Assign { target: LValue::Const { path }, value } = &*expr.node
                && path.len() == 1
            {
                record(owner, path[0].as_str(), value);
            }
        }
    }
    out
}

fn rewrite_peepholes(
    e: &mut Expr,
    ctx: &PeepholeCtx<'_>,
    inside_prefiltered_block: bool,
    discarded_result: bool,
    tmp_counter: &mut usize,
) {
    let next_prefiltered = match &*e.node {
        ExprNode::Lambda { body, .. } => inside_prefiltered_block || block_has_include_prefilter(body),
        _ => inside_prefiltered_block,
    };

    // Rewrite JsonRender.encode / encode_escaped direct Hash literal timestamp leaves first.
    rewrite_json_render_hash_timestamps(e, ctx.model_dt_cols, ctx.own_dt_cols);

    // Top-down compound fusions whose inner sub-expressions would otherwise be
    // rewritten first by narrower bottom-up patterns.
    if try_fuse_flat_map_each_with_index_to_h(e, tmp_counter) {
        return;
    }

    // Bottom-up walk over children first; mark non-final statements in a Seq
    // as `discarded_result` so value-discarding `.zip(...).each` rewrites stay 100% exact.
    // Extend `outer_locals` when descending into a `Lambda` so nested fused blocks never
    // rename or reset locals captured from an enclosing block.
    match &mut *e.node {
        ExprNode::Seq { exprs } => {
            let n = exprs.len();
            for (idx, child) in exprs.iter_mut().enumerate() {
                let child_discarded = (idx + 1 < n) || discarded_result;
                rewrite_peepholes(child, ctx, next_prefiltered, child_discarded, tmp_counter);
            }
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, .. } => {
            for ep in extra_params.iter_mut() {
                if let Some(d) = ep.default.as_mut() {
                    rewrite_peepholes(d, ctx, next_prefiltered, false, tmp_counter);
                }
            }
            let mut child_outer = ctx.outer_locals.clone();
            for p in params.iter() {
                child_outer.insert(p.as_str().to_string());
            }
            if let Some(rp) = rest_param {
                child_outer.insert(rp.as_str().to_string());
            }
            for ep in extra_params.iter() {
                child_outer.insert(ep.name.as_str().to_string());
            }
            if let Some(bp) = block_param {
                child_outer.insert(bp.as_str().to_string());
            }
            for bl in block_locals.iter() {
                child_outer.insert(bl.as_str().to_string());
            }
            collect_direct_var_assigns_into(body, &mut child_outer);
            let child_ctx = PeepholeCtx {
                outer_locals: &child_outer,
                ..*ctx
            };
            rewrite_peepholes(body, &child_ctx, next_prefiltered, false, tmp_counter);
        }
        _ => {
            e.node.for_each_child_mut(&mut |child| {
                rewrite_peepholes(child, ctx, next_prefiltered, false, tmp_counter);
            });
        }
    }

    // 1. First-present-line fusion.
    if try_fuse_first_present_line(e) {
        return;
    }

    // 2. Split + normalize + reject blank + uniq fusion (same-class and cross-class).
    if try_fuse_split_normalized_uniq(e, ctx.norm_methods, ctx.global_norm_methods) {
        return;
    }

    // 2b. Constant `[Regexp, String|Proc]` rule-table `.reduce(init) { |cur, (pat, rep)| ... cur.sub(...) }` fusion.
    if !ctx.uses_last_match && try_fuse_sub_rules_reduce(e) {
        return;
    }

    // 3. Constant-regexp prefiltered scan (including zero-Enumerator `to_enum(:scan, RE).map { Regexp.last_match[0] }`).
    if !ctx.uses_last_match && try_prefilter_const_regex_scan(e, ctx.regex_consts, inside_prefiltered_block) {
        return;
    }

    // 4. Anchored literal-byte `.sub(/\A<char>+<rest>/, rep)` fast guard.
    if !ctx.uses_last_match && try_guard_anchored_sub(e) {
        return;
    }

    // 5. Zero-Time DB timestamp `.iso8601` / `.utc.iso8601` / safe-nav lowerings.
    if try_lower_db_time_iso8601(e, ctx.model_dt_cols, ctx.own_dt_cols) {
        return;
    }

    // 6. Data.define keyword-arg `.new(k: v, ...)` -> positional `.new(v1, v2, ...)`.
    if try_rewrite_data_define_new_kwargs(e, ctx.current_class, ctx.data_defines, ctx.declared_consts, tmp_counter) {
        return;
    }

    // 7. Data.define `expr.to_h.slice(:k1, :k2, ...)` -> direct Hash literal.
    if try_rewrite_data_to_h_slice(e, ctx.data_defines, tmp_counter) {
        return;
    }

    // 8. Zero-alloc `.association(arg).{loaded?, target, target=, reset, reader}`.
    if try_rewrite_association_proxy_chain(e, tmp_counter) {
        return;
    }

    // 9. Lazy `h.fetch(k, [])` / `h.fetch(k, {})` avoiding empty-container alloc on Hash hits.
    if try_rewrite_hash_fetch_empty_default(e, tmp_counter) {
        return;
    }

    // 10. `xs.compact.flat_map { |v| ... next [] ... }` zero-waste fusion.
    if try_fuse_compact_flat_map(e, ctx.outer_locals, tmp_counter) {
        return;
    }

    // 10b. Empty-array chain short-circuit on `.filter_map` / `.map` / `.uniq` / `.select` / `.reject`
    //      immediately following a fused `compact.flat_map` or inner empty guard.
    if try_guard_empty_extractor_chain(e, tmp_counter) {
        return;
    }

    // 11. Zero-Enumerator `each_with_index` fusions (`.to_h`, `.to_a`, `.sum`, `.map`, `.reduce`, `.sort_by.map(&:first)`, `flat_map { it.each_with_index.to_a }.to_h`).
    if try_fuse_each_with_index(e, ctx.outer_locals, tmp_counter) {
        return;
    }

    // 12. Zero-intermediate-Array `a.zip(b).each` / `a.zip(b).map`.
    if try_fuse_zip(e, discarded_result, ctx.outer_locals, tmp_counter) {
        return;
    }

    // 13. 2-element `(Integer, Integer)` / `(Time, Integer)` `sort_by { |x| [e1, e2] }` key packing.
    try_pack_sort_by_pair(e, tmp_counter);
}

fn match_sub_rules_reduce(e: &Expr) -> Option<&Expr> {
    let ExprNode::Send {
        recv: Some(rules_recv),
        method,
        args,
        block: Some(blk),
        ..
    } = &*e.node
    else {
        return None;
    };
    if !matches!(method.as_str(), "reduce" | "inject") || args.len() != 1 {
        return None;
    }
    if !matches!(&*rules_recv.node, ExprNode::Const { .. }) {
        return None;
    }
    let ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } = &*blk.node else {
        return None;
    };
    if params.len() != 2 || rest_param.is_some() || !extra_params.is_empty() || block_param.is_some() {
        return None;
    }
    let cur_var = params[0].as_str();
    let pair_var = params[1].as_str();
    let ExprNode::Seq { exprs } = &*body.node else {
        return None;
    };
    if exprs.len() != 2 {
        return None;
    }
    let ExprNode::MultiAssign { targets, value } = &*exprs[0].node else {
        return None;
    };
    if targets.len() != 2
        || !matches!(&*value.node, ExprNode::Var { name, .. } if name.as_str() == pair_var)
    {
        return None;
    }
    let (LValue::Var { name: pat_name, .. }, LValue::Var { name: rep_name, .. }) =
        (&targets[0], &targets[1])
    else {
        return None;
    };
    let pat_var = pat_name.as_str();
    let rep_var = rep_name.as_str();
    let ExprNode::If { cond, then_branch, else_branch } = &*exprs[1].node else {
        return None;
    };
    let cond_ok = matches!(
        &*cond.node,
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "respond_to?"
                && args.len() == 1
                && matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == rep_var)
                && matches!(&*args[0].node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "call")
    );
    if !cond_ok {
        return None;
    }
    let else_ok = matches!(
        &*else_branch.node,
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "sub"
                && args.len() == 2
                && matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == cur_var)
                && matches!(&*args[0].node, ExprNode::Var { name, .. } if name.as_str() == pat_var)
                && matches!(&*args[1].node, ExprNode::Var { name, .. } if name.as_str() == rep_var)
    );
    if !else_ok {
        return None;
    }
    let then_ok = match &*then_branch.node {
        ExprNode::Send { recv: Some(r), method, args, block: Some(sb), .. }
            if method.as_str() == "sub"
                && args.len() == 1
                && matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == cur_var)
                && matches!(&*args[0].node, ExprNode::Var { name, .. } if name.as_str() == pat_var) =>
        {
            if let ExprNode::Lambda { params: sp, rest_param: sr, extra_params: se, block_param: sbp, body: sbody, .. } = &*sb.node {
                sp.is_empty()
                    && sr.is_none()
                    && se.is_empty()
                    && sbp.is_none()
                    && matches!(
                        &*sbody.node,
                        ExprNode::Send { recv: Some(cr), method: cm, args: cargs, block: None, .. }
                            if cm.as_str() == "call"
                                && cargs.len() == 1
                                && matches!(&*cr.node, ExprNode::Var { name, .. } if name.as_str() == rep_var)
                                && is_last_match_obj(&cargs[0])
                    )
            } else {
                false
            }
        }
        _ => false,
    };
    if !then_ok {
        return None;
    }
    Some(&args[0])
}

/// Fuse `<CONST_RULES>.reduce(<init>) { |cur, pair| pat, rep = pair; if rep.respond_to?(:call); cur.sub(pat) { rep.call(Regexp.last_match) }; else; cur.sub(pat, rep); end }`
/// into `ActiveSupport._rh_sub_rules_reduce(<init>, <CONST_RULES>)`.
fn try_fuse_sub_rules_reduce(e: &mut Expr) -> bool {
    if match_sub_rules_reduce(e).is_none() {
        return false;
    }
    let ExprNode::Send { recv: Some(rules_recv), args, .. } = &*e.node else {
        return false;
    };
    let span = e.span;
    let init_expr = args[0].clone();
    let rules_expr = rules_recv.clone();
    *e = make_active_support_call(span, "_rh_sub_rules_reduce", vec![init_expr, rules_expr]);
    true
}

fn is_present_call(expr: &Expr, var: &str) -> bool {
    match &*expr.node {
        // ActiveSupport.present?(x)
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "present?"
                && args.len() == 1
                && matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "ActiveSupport"))
                && matches!(&*args[0].node, ExprNode::Var { name, .. } if name.as_str() == var) =>
        {
            true
        }
        // x.present?
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "present?"
                && args.is_empty()
                && matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == var) =>
        {
            true
        }
        _ => false,
    }
}

fn is_blank_call(expr: &Expr, var: &str) -> bool {
    match &*expr.node {
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "blank?"
                && args.len() == 1
                && matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "ActiveSupport"))
                && matches!(&*args[0].node, ExprNode::Var { name, .. } if name.as_str() == var) =>
        {
            true
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "blank?"
                && args.is_empty()
                && matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == var) =>
        {
            true
        }
        _ => false,
    }
}

fn try_fuse_first_present_line(e: &mut Expr) -> bool {
    let ExprNode::Send { recv: Some(find_recv), method: find_m, args: find_args, block: Some(find_blk), .. } =
        &*e.node
    else {
        return false;
    };
    if find_m.as_str() != "find" || !find_args.is_empty() {
        return false;
    }
    let ExprNode::Lambda { params: fparams, extra_params: fextra, rest_param: frest, block_param: fblk, body: fbody, .. } = &*find_blk.node else {
        return false;
    };
    if !fextra.is_empty() || frest.is_some() || fblk.is_some() {
        return false;
    }
    let [fp] = fparams.as_slice() else { return false };

    // Form A: `<src>.each_line.map { |x| x.strip }.find { |y| ActiveSupport.present?(y) }`
    if is_present_call(fbody, fp.as_str())
        && let ExprNode::Send { recv: Some(map_recv), method: map_m, args: map_args, block: Some(map_blk), .. } =
            &*find_recv.node
        && map_m.as_str() == "map"
        && map_args.is_empty()
        && let ExprNode::Lambda { params: mparams, extra_params: mextra, rest_param: mrest, block_param: mblk, body: mbody, .. } = &*map_blk.node
        && mextra.is_empty()
        && mrest.is_none()
        && mblk.is_none()
        && let [mp] = mparams.as_slice()
        && let ExprNode::Send { recv: Some(sr), method: sm, args: sa, block: None, .. } = &*mbody.node
        && sm.as_str() == "strip"
        && sa.is_empty()
        && matches!(&*sr.node, ExprNode::Var { name, .. } if name == mp)
        && let ExprNode::Send { recv: Some(el_recv), method: el_m, args: el_args, block: None, .. } =
            &*map_recv.node
        && matches!(el_m.as_str(), "each_line" | "lines")
        && el_args.is_empty()
    {
        let span = e.span;
        let src = el_recv.clone();
        *e = make_active_support_call(
            span,
            "_rh_first_present_line",
            vec![src, Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } })],
        );
        return true;
    }

    // Form B: `<src>.each_line.find { |x| ActiveSupport.present?(x.strip) }`
    let is_strip_present = match &*fbody.node {
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "present?"
                && args.len() == 1
                && matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "ActiveSupport")) =>
        {
            matches!(
                &*args[0].node,
                ExprNode::Send { recv: Some(sr), method: sm, args: sa, block: None, .. }
                    if sm.as_str() == "strip" && sa.is_empty() && matches!(&*sr.node, ExprNode::Var { name, .. } if name == fp)
            )
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "present?" && args.is_empty() =>
        {
            matches!(
                &*r.node,
                ExprNode::Send { recv: Some(sr), method: sm, args: sa, block: None, .. }
                    if sm.as_str() == "strip" && sa.is_empty() && matches!(&*sr.node, ExprNode::Var { name, .. } if name == fp)
            )
        }
        _ => false,
    };
    if is_strip_present
        && let ExprNode::Send { recv: Some(el_recv), method: el_m, args: el_args, block: None, .. } =
            &*find_recv.node
        && matches!(el_m.as_str(), "each_line" | "lines")
        && el_args.is_empty()
    {
        let span = e.span;
        let src = el_recv.clone();
        *e = make_active_support_call(
            span,
            "_rh_first_present_line",
            vec![src, Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: false } })],
        );
        return true;
    }
    false
}

fn try_fuse_split_normalized_uniq(
    e: &mut Expr,
    norm_methods: &HashSet<String>,
    global_norm_methods: &HashSet<(String, String)>,
) -> bool {
    // `<src>.split("<c>").map { |t| t.strip.downcase OR norm(t) OR Cls.norm(t) }.reject { |x| ActiveSupport.blank?(x) }.uniq`
    let ExprNode::Send { recv: Some(uniq_recv), method: uniq_m, args: uniq_args, block: None, .. } = &*e.node else {
        return false;
    };
    if uniq_m.as_str() != "uniq" || !uniq_args.is_empty() {
        return false;
    }
    let ExprNode::Send { recv: Some(rej_recv), method: rej_m, args: rej_args, block: Some(rej_blk), .. } =
        &*uniq_recv.node
    else {
        return false;
    };
    if rej_m.as_str() != "reject" || !rej_args.is_empty() {
        return false;
    }
    let ExprNode::Lambda { params: rparams, extra_params: rextra, rest_param: rrest, block_param: rblk, body: rbody, .. } = &*rej_blk.node else { return false };
    if !rextra.is_empty() || rrest.is_some() || rblk.is_some() {
        return false;
    }
    let [rp] = rparams.as_slice() else { return false };
    if !is_blank_call(rbody, rp.as_str()) {
        return false;
    }
    let ExprNode::Send { recv: Some(map_recv), method: map_m, args: map_args, block: Some(map_blk), .. } =
        &*rej_recv.node
    else {
        return false;
    };
    if map_m.as_str() != "map" || !map_args.is_empty() {
        return false;
    }
    let ExprNode::Lambda { params: mparams, extra_params: mextra, rest_param: mrest, block_param: mblk, body: mbody, .. } = &*map_blk.node else { return false };
    if !mextra.is_empty() || mrest.is_some() || mblk.is_some() {
        return false;
    }
    let [mp] = mparams.as_slice() else { return false };
    let is_norm = is_strip_downcase_expr(mbody, mp.as_str())
        || match &*mbody.node {
            ExprNode::Send { recv: None, method, args, block: None, .. }
                if norm_methods.contains(method.as_str())
                    && args.len() == 1
                    && matches!(&*args[0].node, ExprNode::Var { name, .. } if name == mp) =>
            {
                true
            }
            ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if args.len() == 1
                    && matches!(&*args[0].node, ExprNode::Var { name, .. } if name == mp) =>
            {
                match &*r.node {
                    ExprNode::SelfRef => norm_methods.contains(method.as_str()),
                    ExprNode::Const { path } => {
                        let cls = path
                            .iter()
                            .map(|s| s.as_str())
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("::");
                        global_norm_methods.contains(&(cls, method.as_str().to_string()))
                    }
                    _ => false,
                }
            }
            _ => false,
        };
    if !is_norm {
        return false;
    }
    let ExprNode::Send { recv: Some(split_recv), method: split_m, args: split_args, block: None, .. } =
        &*map_recv.node
    else {
        return false;
    };
    if split_m.as_str() != "split" || split_args.len() != 1 {
        return false;
    }
    let ExprNode::Lit { value: Literal::Str { value: sep } } = &*split_args[0].node else {
        return false;
    };
    if sep.len() != 1 || !sep.is_ascii() {
        return false;
    }
    let span = e.span;
    let src = split_recv.clone();
    let sep_lit = Expr::new(span, ExprNode::Lit { value: Literal::Str { value: sep.clone() } });
    *e = make_active_support_call(span, "_rh_split_normalized_uniq", vec![src, sep_lit]);
    true
}

enum ScanPrefilterMode {
    Default,
    FullMatch,
    MatchData,
}

fn try_prefilter_const_regex_scan(
    e: &mut Expr,
    regex_consts: &HashMap<String, RegexPrefilter>,
    inside_prefiltered_block: bool,
) -> bool {
    if regex_consts.is_empty() {
        return false;
    }
    // Form A: `<str>.to_enum(:scan, CONST).map { Regexp.last_match[0] }`
    // Form C: `<str>.to_enum(:scan, CONST).map { Regexp.last_match }`
    if let ExprNode::Send { recv: Some(map_recv), method: map_m, args: map_args, block: Some(map_blk), .. } =
        &*e.node
        && map_m.as_str() == "map"
        && map_args.is_empty()
        && let ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } = &*map_blk.node
        && params.is_empty()
        && rest_param.is_none()
        && extra_params.is_empty()
        && block_param.is_none()
        && let Some(mode) = if is_last_match_zero(body) {
            Some(ScanPrefilterMode::FullMatch)
        } else if is_last_match_obj(body) {
            Some(ScanPrefilterMode::MatchData)
        } else {
            None
        }
        && let ExprNode::Send { recv: Some(src), method: te_m, args: te_args, block: None, .. } = &*map_recv.node
        && te_m.as_str() == "to_enum"
        && te_args.len() == 2
        && matches!(&*te_args[0].node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "scan")
        && let Some(pf) = lookup_regex_const(&te_args[1], regex_consts)
    {
        let span = e.span;
        let src_expr = src.clone();
        let re_expr = te_args[1].clone();
        *e = make_prefiltered_scan_call(span, src_expr, re_expr, pf, mode);
        return true;
    }

    // Form B: `<str>.scan(CONST)` (when not already inside a block that has `include?` prefilter)
    if !inside_prefiltered_block
        && let ExprNode::Send { recv: Some(src), method: scan_m, args: scan_args, block: None, .. } = &*e.node
        && scan_m.as_str() == "scan"
        && scan_args.len() == 1
        && let Some(pf) = lookup_regex_const(&scan_args[0], regex_consts)
    {
        let span = e.span;
        let src_expr = src.clone();
        let re_expr = scan_args[0].clone();
        *e = make_prefiltered_scan_call(span, src_expr, re_expr, pf, ScanPrefilterMode::Default);
        return true;
    }

    false
}

fn is_last_match_obj(e: &Expr) -> bool {
    matches!(
        &*e.node,
        ExprNode::Send { recv: Some(rr), method: rm, args: ra, block: None, .. }
            if rm.as_str() == "last_match"
                && ra.is_empty()
                && matches!(&*rr.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "Regexp"))
    )
}

fn is_last_match_zero(e: &Expr) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else {
        return false;
    };
    if method.as_str() != "[]"
        || args.len() != 1
        || !matches!(&*args[0].node, ExprNode::Lit { value: Literal::Int { value: 0 } })
    {
        return false;
    }
    is_last_match_obj(r)
}

fn lookup_regex_const<'a>(
    arg: &Expr,
    regex_consts: &'a HashMap<String, RegexPrefilter>,
) -> Option<&'a RegexPrefilter> {
    let ExprNode::Const { path } = &*arg.node else { return None };
    let joined = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
    regex_consts.get(&joined)
}

fn make_prefiltered_scan_call(
    span: Span,
    src: Expr,
    re: Expr,
    pf: &RegexPrefilter,
    mode: ScanPrefilterMode,
) -> Expr {
    let exact_arg = match &pf.exact {
        Some(s) => Expr::new(span, ExprNode::Lit { value: Literal::Str { value: s.clone() } }),
        None => Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
    };
    let ci_arg = match &pf.ci_pattern {
        Some(pat) => Expr::new(
            span,
            ExprNode::Lit { value: Literal::Regex { pattern: pat.clone(), flags: "i".to_string() } },
        ),
        None => Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
    };
    let mode_arg = match mode {
        ScanPrefilterMode::Default => Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: false } }),
        ScanPrefilterMode::FullMatch => Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }),
        ScanPrefilterMode::MatchData => Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from("match") } }),
    };
    make_active_support_call(
        span,
        "_rh_scan_prefiltered",
        vec![src, re, exact_arg, ci_arg, mode_arg],
    )
}

/// Guard `<var>.sub(/\A<char>+<rest>/, rep)` with a single `getbyte(0) == <byte>`
/// check when the receiver is a plain local variable and the regex is anchored at
/// `\A` with a required ASCII literal first byte (e.g., `/\A#+\s*/` in `Card.first_line_of`).
fn try_guard_anchored_sub(e: &mut Expr) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else {
        return false;
    };
    if method.as_str() != "sub" || args.len() != 2 {
        return false;
    }
    let ExprNode::Var { .. } = &*r.node else { return false };
    let ExprNode::Lit { value: Literal::Regex { pattern, flags } } = &*args[0].node else {
        return false;
    };
    // Only guard when the replacement argument is a pure String literal so any
    // side-effectful or raising replacement expression is always evaluated.
    if !matches!(&*args[1].node, ExprNode::Lit { value: Literal::Str { .. } }) {
        return false;
    }
    if flags.contains('i') || flags.contains('x') || !pattern.starts_with("\\A") || pattern.contains('|') {
        return false;
    }
    let rest = &pattern.as_bytes()[2..];
    if rest.is_empty() {
        return false;
    }
    let first_byte = rest[0];
    // Require plain non-meta ASCII byte NOT made optional by `?` or `*`.
    if !first_byte.is_ascii()
        || matches!(first_byte, b'\\' | b'.' | b'^' | b'$' | b'[' | b']' | b'(' | b')' | b'{' | b'}' | b'?' | b'*' | b'+')
    {
        return false;
    }
    if rest.len() >= 2 && matches!(rest[1], b'?' | b'*') {
        return false;
    }
    if rest.len() >= 3 && rest[1] == b'{' && (rest[2] == b'0' || rest[2] == b',') {
        return false;
    }
    let span = e.span;
    let var_expr = r.clone();
    let orig = e.clone();
    // `(v.is_a?(::String) && v.getbyte(0) != <byte>) ? v.dup : v.sub(...)`
    let is_str = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(var_expr.clone()),
            method: Symbol::from("is_a?"),
            args: vec![Expr::new(span, ExprNode::Const { path: vec![Symbol::from("String")] })],
            block: None,
            parenthesized: true,
        },
    );
    let getbyte = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(var_expr.clone()),
            method: Symbol::from("getbyte"),
            args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Int { value: 0 } })],
            block: None,
            parenthesized: true,
        },
    );
    let neq = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(getbyte),
            method: Symbol::from("!="),
            args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Int { value: first_byte as i64 } })],
            block: None,
            parenthesized: false,
        },
    );
    let cond = Expr::new(
        span,
        ExprNode::BoolOp {
            op: BoolOpKind::And,
            surface: crate::expr::BoolOpSurface::Symbol,
            left: is_str,
            right: neq,
        },
    );
    let dup_call = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(var_expr),
            method: Symbol::from("dup"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    *e = Expr::new(span, ExprNode::If { cond, then_branch: dup_call, else_branch: orig });
    true
}

fn expr_model_dt_col<'a>(
    recv: &Option<Expr>,
    col_name: &Symbol,
    model_dt_cols: &'a HashMap<ClassId, HashSet<Symbol>>,
    own_dt_cols: Option<&'a HashSet<Symbol>>,
) -> bool {
    match recv {
        None => own_dt_cols.is_some_and(|cols| cols.contains(col_name)),
        Some(r) => {
            if matches!(&*r.node, ExprNode::SelfRef) {
                return own_dt_cols.is_some_and(|cols| cols.contains(col_name));
            }
            if let Some(Ty::Class { id, .. }) = &r.ty {
                return model_dt_cols.get(id).is_some_and(|cols| cols.contains(col_name));
            }
            false
        }
    }
}

fn rewrite_json_render_hash_timestamps(
    e: &mut Expr,
    model_dt_cols: &HashMap<ClassId, HashSet<Symbol>>,
    own_dt_cols: Option<&HashSet<Symbol>>,
) {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *e.node else {
        return;
    };
    let is_json_render = matches!(method.as_str(), "encode" | "encode_escaped")
        && matches!(
            &*r.node,
            ExprNode::Const { path }
                if path.len() >= 2
                    && path[path.len() - 2].as_str() == "ActionController"
                    && path[path.len() - 1].as_str() == "JsonRender"
        );
    if !is_json_render || args.is_empty() {
        return;
    }
    rewrite_hash_dt_leaves(&mut args[0], model_dt_cols, own_dt_cols);
}

fn rewrite_hash_dt_leaves(
    e: &mut Expr,
    model_dt_cols: &HashMap<ClassId, HashSet<Symbol>>,
    own_dt_cols: Option<&HashSet<Symbol>>,
) {
    match &mut *e.node {
        ExprNode::Hash { entries, .. } => {
            for (_, v) in entries.iter_mut() {
                rewrite_hash_dt_leaves(v, model_dt_cols, own_dt_cols);
            }
        }
        ExprNode::Array { elements, .. } => {
            for el in elements.iter_mut() {
                rewrite_hash_dt_leaves(el, model_dt_cols, own_dt_cols);
            }
        }
        ExprNode::Send { recv, method, args, block: None, .. }
            if args.is_empty() && expr_model_dt_col(recv, method, model_dt_cols, own_dt_cols) =>
        {
            *method = Symbol::from(format!("_rh_json_{}", method.as_str()));
        }
        _ => {}
    }
}

/// Extract `(model_recv_opt, dt_col, utc)` from `<rec>.<dt_col>` or `<rec>.<dt_col>.utc`.
fn match_dt_col_chain(
    expr: &Expr,
    model_dt_cols: &HashMap<ClassId, HashSet<Symbol>>,
    own_dt_cols: Option<&HashSet<Symbol>>,
) -> Option<(Option<Expr>, Symbol, bool)> {
    let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node else {
        return None;
    };
    if !args.is_empty() {
        return None;
    }
    if method.as_str() == "utc" {
        let inner = recv.as_ref()?;
        let ExprNode::Send { recv: ir, method: im, args: ia, block: None, .. } = &*inner.node else {
            return None;
        };
        if ia.is_empty() && expr_model_dt_col(ir, im, model_dt_cols, own_dt_cols) {
            return Some((ir.clone(), im.clone(), true));
        }
        return None;
    }
    if expr_model_dt_col(recv, method, model_dt_cols, own_dt_cols) {
        return Some((recv.clone(), method.clone(), false));
    }
    None
}

fn try_lower_db_time_iso8601(
    e: &mut Expr,
    model_dt_cols: &HashMap<ClassId, HashSet<Symbol>>,
    own_dt_cols: Option<&HashSet<Symbol>>,
) -> bool {
    // Pattern 1: direct `<rec>.<dt_col>[.utc].iso8601([digits])`
    if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node
        && method.as_str() == "iso8601"
        && args.len() <= 1
        && let Some((model_recv, col, utc)) = match_dt_col_chain(r, model_dt_cols, own_dt_cols)
    {
        let span = e.span;
        let digits = args
            .first()
            .cloned()
            .unwrap_or_else(|| Expr::new(span, ExprNode::Lit { value: Literal::Int { value: 0 } }));
        let call = Expr::new(
            span,
            ExprNode::Send {
                recv: model_recv,
                method: Symbol::from(format!("_rh_iso8601_{}", col.as_str())),
                args: vec![
                    digits,
                    Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: utc } }),
                ],
                block: None,
                parenthesized: true,
            },
        );
        // Preserve `NoMethodError` if the nullable column happens to be NULL.
        let nil_err = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::Lit { value: Literal::Nil })),
                method: Symbol::from("iso8601"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        *e = Expr::new(
            span,
            ExprNode::BoolOp {
                op: BoolOpKind::Or,
                surface: crate::expr::BoolOpSurface::Symbol,
                left: call,
                right: nil_err,
            },
        );
        return true;
    }

    // Pattern 2: safe-nav `(__safe_nav* = <rec>.<dt_col>[.utc]) && __safe_nav*.iso8601([digits])`
    // and double safe-nav `(__safe_nav1 = <rec>.<dt_col>) && (__safe_nav2 = __safe_nav1.utc) && __safe_nav2.iso8601([digits])`.
    // Restrict to compiler-generated `__safe_nav*` temporaries so source-written
    // local assignments (`(ts = rec.created_at) && ts.iso8601`) keep binding `ts`.
    if let ExprNode::BoolOp { op: BoolOpKind::And, left, right, .. } = &*e.node
        && let ExprNode::Assign { target: LValue::Var { name: sn_var, .. }, value: assigned } = &*left.node
        && sn_var.as_str().starts_with("__safe_nav")
    {
        // Single safe-nav: `(__sn = <rec>.<dt_col>[.utc]) && __sn.iso8601([d])`
        if let ExprNode::Send { recv: Some(rr), method: rm, args: rargs, block: None, .. } = &*right.node
            && rm.as_str() == "iso8601"
            && rargs.len() <= 1
            && rargs.first().is_none_or(|a| matches!(&*a.node, ExprNode::Lit { .. }))
            && matches!(&*rr.node, ExprNode::Var { name, .. } if name == sn_var)
            && let Some((model_recv, col, utc)) = match_dt_col_chain(assigned, model_dt_cols, own_dt_cols)
        {
            let span = e.span;
            let digits = rargs
                .first()
                .cloned()
                .unwrap_or_else(|| Expr::new(span, ExprNode::Lit { value: Literal::Int { value: 0 } }));
            *e = Expr::new(
                span,
                ExprNode::Send {
                    recv: model_recv,
                    method: Symbol::from(format!("_rh_iso8601_{}", col.as_str())),
                    args: vec![
                        digits,
                        Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: utc } }),
                    ],
                    block: None,
                    parenthesized: true,
                },
            );
            return true;
        }
        // Double safe-nav (right-associated):
        // `(__safe_nav1 = <rec>.<dt_col>) && ((__safe_nav2 = __safe_nav1.utc) && __safe_nav2.iso8601([d]))`
        if let ExprNode::BoolOp { op: BoolOpKind::And, left: l2, right: r2, .. } = &*right.node
            && let ExprNode::Assign { target: LValue::Var { name: s2_var, .. }, value: v2 } = &*l2.node
            && s2_var.as_str().starts_with("__safe_nav")
            && let ExprNode::Send { recv: Some(u_recv), method: u_m, args: u_args, block: None, .. } = &*v2.node
            && u_m.as_str() == "utc"
            && u_args.is_empty()
            && matches!(&*u_recv.node, ExprNode::Var { name, .. } if name == sn_var)
            && let ExprNode::Send { recv: Some(i_recv), method: i_m, args: i_args, block: None, .. } = &*r2.node
            && i_m.as_str() == "iso8601"
            && i_args.len() <= 1
            && i_args.first().is_none_or(|a| matches!(&*a.node, ExprNode::Lit { .. }))
            && matches!(&*i_recv.node, ExprNode::Var { name, .. } if name == s2_var)
            && let Some((model_recv, col, false)) = match_dt_col_chain(assigned, model_dt_cols, own_dt_cols)
        {
            let span = e.span;
            let digits = i_args
                .first()
                .cloned()
                .unwrap_or_else(|| Expr::new(span, ExprNode::Lit { value: Literal::Int { value: 0 } }));
            *e = Expr::new(
                span,
                ExprNode::Send {
                    recv: model_recv,
                    method: Symbol::from(format!("_rh_iso8601_{}", col.as_str())),
                    args: vec![
                        digits,
                        Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }),
                    ],
                    block: None,
                    parenthesized: true,
                },
            );
            return true;
        }
    }

    // Left-associated double safe-nav:
    // `((__s1 = <rec>.<dt_col>) && (__s2 = __s1.utc)) && __s2.iso8601([d])`
    if let ExprNode::BoolOp { op: BoolOpKind::And, left, right, .. } = &*e.node
        && let ExprNode::BoolOp { op: BoolOpKind::And, left: l1, right: r1, .. } = &*left.node
        && let ExprNode::Assign { target: LValue::Var { name: s1_var, .. }, value: v1 } = &*l1.node
        && let ExprNode::Assign { target: LValue::Var { name: s2_var, .. }, value: v2 } = &*r1.node
        && let ExprNode::Send { recv: Some(u_recv), method: u_m, args: u_args, block: None, .. } = &*v2.node
        && u_m.as_str() == "utc"
        && u_args.is_empty()
        && matches!(&*u_recv.node, ExprNode::Var { name, .. } if name == s1_var)
        && let ExprNode::Send { recv: Some(i_recv), method: i_m, args: i_args, block: None, .. } = &*right.node
        && i_m.as_str() == "iso8601"
        && i_args.len() <= 1
        && i_args.first().is_none_or(|a| matches!(&*a.node, ExprNode::Lit { .. }))
        && matches!(&*i_recv.node, ExprNode::Var { name, .. } if name == s2_var)
        && let Some((model_recv, col, false)) = match_dt_col_chain(v1, model_dt_cols, own_dt_cols)
    {
        let span = e.span;
        let digits = i_args
            .first()
            .cloned()
            .unwrap_or_else(|| Expr::new(span, ExprNode::Lit { value: Literal::Int { value: 0 } }));
        *e = Expr::new(
            span,
            ExprNode::Send {
                recv: model_recv,
                method: Symbol::from(format!("_rh_iso8601_{}", col.as_str())),
                args: vec![
                    digits,
                    Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }),
                ],
                block: None,
                parenthesized: true,
            },
        );
        return true;
    }
    false
}

fn next_id(counter: &mut usize) -> usize {
    let id = *counter;
    *counter += 1;
    id
}

fn parse_template_expr(src: &str) -> Expr {
    let wrapped = format!("def self.__rh_t\n{src}\nend\n");
    crate::runtime_src::parse_methods(&wrapped)
        .unwrap_or_else(|err| panic!("cruby_peepholes: template parse failed: {err:?}\n{src}"))
        .remove(0)
        .body
}

/// Replace placeholder constants inside `e` according to `(name, replacement)`.
fn replace_placeholders(e: &mut Expr, map: &[(&str, &Expr)]) {
    if let ExprNode::Const { path } = &*e.node
        && path.len() == 1
    {
        for (name, repl) in map {
            if path[0].as_str() == *name {
                *e = (*repl).clone();
                return;
            }
        }
    }
    e.node.for_each_child_mut(&mut |c| replace_placeholders(c, map));
}

/// Splice a statement list at the placeholder constant `RH_STMT_PLACEHOLDER` inside a `Seq`.
fn splice_placeholder_stmts(e: &mut Expr, placeholder: &str, stmts: &[Expr]) {
    if let ExprNode::Seq { exprs } = &mut *e.node {
        let mut i = 0;
        while i < exprs.len() {
            if matches!(&*exprs[i].node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == placeholder) {
                exprs.splice(i..=i, stmts.iter().cloned());
                i += stmts.len();
            } else {
                splice_placeholder_stmts(&mut exprs[i], placeholder, stmts);
                i += 1;
            }
        }
        return;
    }
    e.node.for_each_child_mut(&mut |c| splice_placeholder_stmts(c, placeholder, stmts));
}

/// Rename local variables (outside nested lambdas that rebind the same name).
fn rename_vars(e: &mut Expr, renames: &[(String, String)]) {
    if renames.is_empty() {
        return;
    }
    match &mut *e.node {
        ExprNode::Var { name, .. } => {
            for (from, to) in renames {
                if name.as_str() == from {
                    *name = Symbol::from(to.as_str());
                    return;
                }
            }
            return;
        }
        ExprNode::Assign { target, value } | ExprNode::OpAssign { target, value, .. } => {
            rename_lvalue(target, renames);
            rename_vars(value, renames);
            return;
        }
        ExprNode::MultiAssign { targets, value } => {
            for t in targets.iter_mut() {
                rename_lvalue(t, renames);
            }
            rename_vars(value, renames);
            return;
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, .. } => {
            // Do not cross numbered-param bindings if this nested block uses numbered params.
            let nested_has_numbered = params.is_empty() && expr_reads_numbered_params(body);
            let mut filtered: Vec<(String, String)> = Vec::new();
            for (from, to) in renames {
                if nested_has_numbered && crate::naming::is_numbered_param(from) {
                    continue;
                }
                let shadowed = params.iter().any(|p| p.as_str() == from)
                    || rest_param.as_ref().is_some_and(|p| p.as_str() == from)
                    || extra_params.iter().any(|p| p.name.as_str() == from)
                    || block_param.as_ref().is_some_and(|p| p.as_str() == from)
                    || block_locals.iter().any(|p| p.as_str() == from);
                if !shadowed {
                    filtered.push((from.clone(), to.clone()));
                }
            }
            for ep in extra_params.iter_mut() {
                if let Some(d) = ep.default.as_mut() {
                    rename_vars(d, &filtered);
                }
            }
            rename_vars(body, &filtered);
            return;
        }
        _ => {}
    }
    e.node.for_each_child_mut(&mut |c| rename_vars(c, renames));
}

fn rename_lvalue(lv: &mut LValue, renames: &[(String, String)]) {
    match lv {
        LValue::Var { name, .. } => {
            for (from, to) in renames {
                if name.as_str() == from {
                    *name = Symbol::from(to.as_str());
                    return;
                }
            }
        }
        LValue::Index { recv, index } => {
            rename_vars(recv, renames);
            rename_vars(index, renames);
        }
        LValue::Attr { recv, .. } => {
            rename_vars(recv, renames);
        }
        _ => {}
    }
}

fn expr_reads_numbered_params(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Var { name, .. } if crate::naming::is_numbered_param(name.as_str()) => return true,
        ExprNode::Lambda { .. } => return false,
        _ => {}
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found |= expr_reads_numbered_params(c));
    found
}

fn max_numbered_param(e: &Expr) -> u8 {
    match &*e.node {
        ExprNode::Var { name, .. } => {
            let s = name.as_str();
            if s.len() == 2 && s.starts_with('_') {
                let b = s.as_bytes()[1];
                if (b'1'..=b'9').contains(&b) {
                    return b - b'0';
                }
            }
            0
        }
        ExprNode::Lambda { .. } => 0,
        _ => {
            let mut mx = 0u8;
            e.node.for_each_child(&mut |c| mx = mx.max(max_numbered_param(c)));
            mx
        }
    }
}

/// Collect all constant/class/module names declared anywhere in the app so
/// relative `Data.define` lookup respects lexical shadowing by non-Data constants.
fn collect_declared_consts(app: &App, lcs: &[LibraryClass]) -> HashSet<String> {
    let mut out = HashSet::default();
    let mut record_name = |name: &str| {
        if !name.is_empty() {
            out.insert(name.to_string());
        }
    };
    for m in &app.models {
        record_name(m.name.0.as_str());
    }
    for c in &app.controllers {
        record_name(c.name.0.as_str());
    }
    for lc in app.library_classes.iter().chain(lcs.iter()) {
        let owner = lc.name.0.as_str();
        record_name(owner);
        for (cname, _) in lc.constants() {
            if owner.is_empty() || owner == "Object" {
                record_name(cname.as_str());
            } else {
                record_name(&format!("{owner}::{}", cname.as_str()));
            }
        }
    }
    out
}

fn collect_direct_var_assigns_into(e: &Expr, out: &mut HashSet<String>) {
    match &*e.node {
        ExprNode::Lambda { .. } => return,
        ExprNode::Assign { target: LValue::Var { name, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
            out.insert(name.as_str().to_string());
        }
        ExprNode::MultiAssign { targets, .. } => {
            for t in targets {
                if let LValue::Var { name, .. } = t {
                    out.insert(name.as_str().to_string());
                }
            }
        }
        _ => {}
    }
    e.node.for_each_child(&mut |c| collect_direct_var_assigns_into(c, out));
}

/// Collect all local variable names declared in a method outside nested lambdas/blocks
/// (params + any top-level `LValue::Var` assignment target).
fn collect_method_outer_locals(m: &MethodDef) -> HashSet<String> {
    let mut out = HashSet::default();
    for p in &m.params {
        out.insert(p.name.as_str().to_string());
    }
    if let Some(bp) = &m.block_param {
        out.insert(bp.as_str().to_string());
    }
    collect_direct_var_assigns_into(&m.body, &mut out);
    out
}

/// Known synchronous Ruby/Enumerable iterator methods whose blocks execute
/// strictly before the call returns and do not escape or capture loop variables.
const SYNC_ITERATOR_METHODS: &[&str] = &[
    "each", "each_with_index", "each_with_object", "each_key", "each_value",
    "each_pair", "each_line", "each_char", "each_byte", "reverse_each",
    "map", "collect", "flat_map", "collect_concat", "filter_map",
    "select", "filter", "find_all", "reject", "find", "detect",
    "any?", "all?", "none?", "one?", "count", "sum", "reduce", "inject",
    "group_by", "sort_by", "min_by", "max_by", "minmax_by", "partition",
    "uniq", "tap", "then", "yield_self", "times", "upto", "downto",
    "gsub", "sub", "scan", "delete_if", "keep_if", "reject!", "select!",
    "map!", "transform_values", "transform_keys",
];

/// Rename every local introduced inside a fused block to a fresh `__rh_bl_<id>_<k>`
/// and return `<var> = nil` reset statements to run at the top of each `while` iteration.
/// Returns `None` if the block assigns to an outer-method local (skip fusion conservatively).
fn prepare_fused_block_locals(
    body: &mut Expr,
    id: usize,
    params: &[&str],
    block_locals: &[Symbol],
    outer_locals: &HashSet<String>,
) -> Option<Vec<Expr>> {
    fn collect_direct_assigns(e: &Expr, out: &mut Vec<String>) {
        match &*e.node {
            ExprNode::Lambda { .. } => return,
            ExprNode::Assign { target: LValue::Var { name, .. }, .. }
            | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
                let s = name.as_str().to_string();
                if !out.contains(&s) {
                    out.push(s);
                }
            }
            ExprNode::MultiAssign { targets, .. } => {
                for t in targets {
                    if let LValue::Var { name, .. } = t {
                        let s = name.as_str().to_string();
                        if !out.contains(&s) {
                            out.push(s);
                        }
                    }
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| collect_direct_assigns(c, out));
    }
    let mut assigned = Vec::new();
    collect_direct_assigns(body, &mut assigned);
    for bl in block_locals {
        let s = bl.as_str().to_string();
        if !assigned.contains(&s) {
            assigned.push(s);
        }
    }
    let mut renames: Vec<(String, String)> = Vec::new();
    let mut resets: Vec<Expr> = Vec::new();
    for v in assigned {
        if params.contains(&v.as_str()) {
            continue;
        }
        let explicit_block_local = block_locals.iter().any(|bl| bl.as_str() == v);
        if !explicit_block_local && outer_locals.contains(&v) {
            return None;
        }
        let fresh = format!("__rh_bl_{id}_{}", renames.len());
        resets.push(Expr::new(
            body.span,
            ExprNode::Assign {
                target: LValue::Var {
                    id: crate::ident::VarId(0),
                    name: Symbol::from(fresh.as_str()),
                },
                value: Expr::new(body.span, ExprNode::Lit { value: Literal::Nil }),
            },
        ));
        renames.push((v, fresh));
    }
    if !renames.is_empty() {
        rename_vars(body, &renames);
    }
    Some(resets)
}

/// True if `e` contains `Break`, `Redo`, `Retry`, `Next` (optionally allowing
/// top-level `next` or `next []`), or an escaping proc/lambda/non-synchronous
/// nested block that could capture loop-local variables across `while` iterations.
fn block_body_unsafe_for_while(e: &Expr, allow_unit_next: bool, allow_empty_array_next: bool) -> bool {
    fn walk(
        e: &Expr,
        in_nested_loop: bool,
        allow_unit_next: bool,
        allow_empty_array_next: bool,
    ) -> bool {
        match &*e.node {
            ExprNode::Break { .. } | ExprNode::Redo | ExprNode::Retry | ExprNode::Yield { .. } => {
                return !in_nested_loop;
            }
            ExprNode::Next { value } => {
                if !in_nested_loop {
                    match value {
                        None if allow_unit_next => {}
                        Some(v)
                            if allow_empty_array_next
                                && matches!(&*v.node, ExprNode::Array { elements, .. } if elements.is_empty()) => {}
                        _ => return true,
                    }
                }
            }
            // Standalone `-> { ... }` lambda literal could escape and capture loop variables.
            ExprNode::Lambda { .. } => return true,
            ExprNode::Send { recv, method, args, block, .. } => {
                if block.is_some() && !SYNC_ITERATOR_METHODS.contains(&method.as_str()) {
                    return true;
                }
                if let Some(r) = recv
                    && walk(r, in_nested_loop, allow_unit_next, allow_empty_array_next)
                {
                    return true;
                }
                for a in args {
                    if walk(a, in_nested_loop, allow_unit_next, allow_empty_array_next) {
                        return true;
                    }
                }
                if let Some(blk) = block
                    && let ExprNode::Lambda { body, .. } = &*blk.node
                {
                    if walk(body, true, allow_unit_next, allow_empty_array_next) {
                        return true;
                    }
                }
                return false;
            }
            ExprNode::While { cond, body, .. } => {
                return walk(cond, in_nested_loop, allow_unit_next, allow_empty_array_next)
                    || walk(body, true, allow_unit_next, allow_empty_array_next);
            }
            _ => {}
        }
        let mut bad = false;
        e.node.for_each_child(&mut |c| {
            if !bad {
                bad = walk(c, in_nested_loop, allow_unit_next, allow_empty_array_next);
            }
        });
        bad
    }
    walk(e, false, allow_unit_next, allow_empty_array_next)
}

/// Conservative check for fusions that replace a snapshot-creating receiver
/// (`xs.compact.flat_map`, `a.zip(b).{each,map}`) with an indexed `while` loop:
/// returns `true` unless every expression in `body` is provably unable to
/// mutate the input Array(s) (allowing only read-only built-in sends, local
/// variable assignments, and — when `allow_local_push` is set — `acc << expr`
/// on local variables that the caller guards against aliasing the inputs).
fn collect_assigned_locals(e: &Expr, out: &mut crate::det::HashSet<String>) {
    match &*e.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => {
            out.insert(name.as_str().to_string());
        }
        ExprNode::MultiAssign { targets, .. } => {
            for t in targets {
                if let LValue::Var { name, .. } = t {
                    out.insert(name.as_str().to_string());
                }
            }
        }
        ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } => {
            for p in params {
                out.insert(p.as_str().to_string());
            }
            if let Some(r) = rest_param {
                out.insert(r.as_str().to_string());
            }
            for p in extra_params {
                out.insert(p.name.as_str().to_string());
            }
            if let Some(b) = block_param {
                out.insert(b.as_str().to_string());
            }
            for l in block_locals {
                out.insert(l.as_str().to_string());
            }
        }
        _ => {}
    }
    e.node.for_each_child(&mut |c| collect_assigned_locals(c, out));
}

fn block_body_may_mutate_snapshot(
    body: &Expr,
    inputs: &[&Expr],
    block_bound: &[&str],
    push_targets: &mut Vec<String>,
    allow_local_push: bool,
) -> bool {
    let mut input_vars: Vec<&str> = Vec::new();
    for inp in inputs {
        if let ExprNode::Var { name, .. } = &*inp.node {
            input_vars.push(name.as_str());
        }
    }
    let mut non_enclosing: crate::det::HashSet<String> = crate::det::HashSet::default();
    for &b in block_bound {
        non_enclosing.insert(b.to_string());
    }
    collect_assigned_locals(body, &mut non_enclosing);
    fn walk(
        e: &Expr,
        input_vars: &[&str],
        non_enclosing: &crate::det::HashSet<String>,
        push_targets: &mut Vec<String>,
        allow_local_push: bool,
    ) -> bool {
        match &*e.node {
            ExprNode::Assign { target, value } | ExprNode::OpAssign { target, value, .. } => {
                if !matches!(target, LValue::Var { .. }) {
                    return true;
                }
                if let LValue::Var { name, .. } = target
                    && input_vars.contains(&name.as_str())
                {
                    return true;
                }
                return walk(value, input_vars, non_enclosing, push_targets, allow_local_push);
            }
            ExprNode::MultiAssign { targets, value } => {
                if !targets.iter().all(|t| matches!(t, LValue::Var { name, .. } if !input_vars.contains(&name.as_str()))) {
                    return true;
                }
                return walk(value, input_vars, non_enclosing, push_targets, allow_local_push);
            }
            ExprNode::Send { recv, method, args, block, .. } => {
                let m = method.as_str();
                if allow_local_push
                    && m == "<<"
                    && block.is_none()
                    && let Some(r) = recv
                    && let ExprNode::Var { name, .. } = &*r.node
                    && !input_vars.contains(&name.as_str())
                    && !non_enclosing.contains(name.as_str())
                {
                    let v = name.as_str().to_string();
                    if !push_targets.contains(&v) {
                        push_targets.push(v);
                    }
                    return args.iter().any(|a| walk(a, input_vars, non_enclosing, push_targets, allow_local_push));
                }
                let Some(r) = recv else {
                    return true;
                };
                if let Some(blk) = block {
                    let is_readonly_iter = SYNC_ITERATOR_METHODS.contains(&m)
                        && !matches!(m, "delete_if" | "keep_if" | "reject!" | "select!" | "map!");
                    if !is_readonly_iter {
                        return true;
                    }
                    let ExprNode::Lambda { body: blk_body, .. } = &*blk.node else {
                        return true;
                    };
                    return walk(r, input_vars, non_enclosing, push_targets, allow_local_push)
                        || args.iter().any(|a| walk(a, input_vars, non_enclosing, push_targets, allow_local_push))
                        || walk(blk_body, input_vars, non_enclosing, push_targets, allow_local_push);
                }
                let is_readonly = PURE_METHODS.contains(&m)
                    || matches!(
                        m,
                        "==" | "!=" | "<" | "<=" | ">" | ">=" | "<=>" | "+" | "-" | "*" | "/" | "%" | "!"
                            | "is_a?" | "instance_of?" | "kind_of?" | "equal?" | "eql?" | "hash"
                            | "_rh_scan_prefiltered"
                    );
                if !is_readonly || m == "new" {
                    return true;
                }
                return walk(r, input_vars, non_enclosing, push_targets, allow_local_push)
                    || args.iter().any(|a| walk(a, input_vars, non_enclosing, push_targets, allow_local_push));
            }
            ExprNode::Super { .. } | ExprNode::Yield { .. } => return true,
            _ => {}
        }
        let mut bad = false;
        e.node.for_each_child(&mut |c| {
            if !bad {
                bad = walk(c, input_vars, non_enclosing, push_targets, allow_local_push);
            }
        });
        bad
    }
    walk(body, &input_vars, &non_enclosing, push_targets, allow_local_push)
}

fn rewrite_top_level_next_empty_array(e: &mut Expr) {
    match &mut *e.node {
        ExprNode::Next { value } => {
            if let Some(v) = value
                && matches!(&*v.node, ExprNode::Array { elements, .. } if elements.is_empty())
            {
                *value = None;
            }
            return;
        }
        ExprNode::While { .. } | ExprNode::Lambda { .. } => return,
        ExprNode::Send { recv, args, .. } => {
            if let Some(r) = recv {
                rewrite_top_level_next_empty_array(r);
            }
            for a in args {
                rewrite_top_level_next_empty_array(a);
            }
            return;
        }
        _ => {}
    }
    e.node.for_each_child_mut(&mut rewrite_top_level_next_empty_array);
}

fn split_seq_tail(body: Expr) -> (Vec<Expr>, Expr) {
    match *body.node {
        ExprNode::Seq { mut exprs } if !exprs.is_empty() => {
            let tail = exprs.pop().unwrap();
            (exprs, tail)
        }
        _ => (Vec::new(), body),
    }
}

fn expr_mentions_var_name(e: &Expr, target: &str) -> bool {
    if let ExprNode::Var { name, .. } = &*e.node
        && name.as_str() == target
    {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found |= expr_mentions_var_name(c, target));
    found
}

fn is_pure_side_effect_free_sort_key(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Assign { .. }
        | ExprNode::OpAssign { .. }
        | ExprNode::MultiAssign { .. }
        | ExprNode::Raise { .. }
        | ExprNode::Return { .. }
        | ExprNode::Break { .. }
        | ExprNode::Next { .. }
        | ExprNode::Redo
        | ExprNode::Retry
        | ExprNode::Yield { .. }
        | ExprNode::BeginRescue { .. }
        | ExprNode::While { .. } => return false,
        ExprNode::Send { method, block, .. } => {
            if block.is_some() || method.as_str().ends_with('!') || method.as_str().ends_with('=') {
                if !matches!(method.as_str(), "==" | "!=" | "<=" | ">=" | "===" | "<=>") {
                    return false;
                }
            }
        }
        _ => {}
    }
    let mut ok = true;
    e.node.for_each_child(&mut |c| {
        if ok {
            ok = is_pure_side_effect_free_sort_key(c);
        }
    });
    ok
}

fn is_trivial_pure_arg(e: &Expr) -> bool {
    matches!(
        &*e.node,
        ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. } | ExprNode::SelfRef
    )
}

/// 6. Rewrite `DataClass.new(k1: v1, k2: v2, ...)` -> positional `DataClass.new(v_m1, v_m2, ...)`
/// when `DataClass` is a known `Data.define(:m1, :m2, ...)` with no custom `initialize`/`new`,
/// eliminating per-call Ruby keyword Hash allocations.
fn try_rewrite_data_define_new_kwargs(
    e: &mut Expr,
    current_class: &str,
    data_defines: &HashMap<String, DataDefineInfo>,
    declared_consts: &HashSet<String>,
    tmp_counter: &mut usize,
) -> bool {
    if data_defines.is_empty() {
        return false;
    }
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else {
        return false;
    };
    if method.as_str() != "new" || args.len() != 1 {
        return false;
    }
    let ExprNode::Const { path } = &*r.node else { return false };
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    let joined = path
        .iter()
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("::");
    let info = if rooted {
        data_defines.get(&joined)
    } else {
        let mut resolved: Option<&DataDefineInfo> = None;
        let mut prefix = current_class;
        let mut shadowed = false;
        while !prefix.is_empty() {
            let cand = format!("{prefix}::{joined}");
            if let Some(d) = data_defines.get(&cand) {
                resolved = Some(d);
                break;
            }
            if declared_consts.contains(&cand) {
                shadowed = true;
                break;
            }
            prefix = match prefix.rsplit_once("::") {
                Some((parent, _)) => parent,
                None => "",
            };
        }
        if shadowed {
            return false;
        }
        resolved.or_else(|| data_defines.get(&joined))
    };
    let Some(info) = info else {
        return false;
    };
    if info.has_custom_init {
        return false;
    }
    let ExprNode::Hash { entries, kwargs: true } = &*args[0].node else {
        return false;
    };
    if entries.len() != info.members.len() {
        return false;
    }
    let mut by_name: HashMap<&str, usize> = HashMap::default();
    for (idx, (k, _)) in entries.iter().enumerate() {
        let ExprNode::Lit { value: Literal::Sym { value } } = &*k.node else {
            return false;
        };
        if by_name.insert(value.as_str(), idx).is_some() {
            return false;
        }
    }
    let mut order: Vec<usize> = Vec::with_capacity(info.members.len());
    for m in &info.members {
        let Some(&idx) = by_name.get(m.as_str()) else {
            return false;
        };
        order.push(idx);
    }
    let in_order = order.iter().enumerate().all(|(i, &idx)| i == idx);
    let all_trivial = entries.iter().all(|(_, v)| is_trivial_pure_arg(v));
    if in_order || all_trivial {
        let pos_args: Vec<Expr> = order.into_iter().map(|idx| entries[idx].1.clone()).collect();
        if let ExprNode::Send { args, .. } = e.node.as_mut() {
            *args = pos_args;
        }
        return true;
    }
    // Preserve exact left-to-right keyword evaluation order via temps inside an `if true` expression.
    let id = next_id(tmp_counter);
    let span = e.span;
    let recv_expr = r.clone();
    let mut stmts: Vec<Expr> = Vec::with_capacity(entries.len() + 1);
    for (idx, (_, val)) in entries.iter().enumerate() {
        stmts.push(Expr::new(
            span,
            ExprNode::Assign {
                target: LValue::Var {
                    id: crate::ident::VarId(0),
                    name: Symbol::from(format!("__rh_dk_{id}_{idx}")),
                },
                value: val.clone(),
            },
        ));
    }
    let pos_args: Vec<Expr> = order
        .into_iter()
        .map(|idx| {
            Expr::new(
                span,
                ExprNode::Var {
                    id: crate::ident::VarId(0),
                    name: Symbol::from(format!("__rh_dk_{id}_{idx}")),
                },
            )
        })
        .collect();
    stmts.push(Expr::new(
        span,
        ExprNode::Send {
            recv: Some(recv_expr),
            method: Symbol::from("new"),
            args: pos_args,
            block: None,
            parenthesized: true,
        },
    ));
    *e = Expr::new(
        span,
        ExprNode::If {
            cond: Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } }),
            then_branch: Expr::new(span, ExprNode::Seq { exprs: stmts }),
            else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
        },
    );
    true
}

/// 7. Rewrite `expr.to_h.slice(:k1, :k2, ...)` into direct member reads when
/// 1..=4 standard (non-custom-`to_h`) `Data.define` classes in the app define
/// all requested symbol keys, avoiding both the intermediate `to_h` Hash and
/// `Hash#slice`.
fn try_rewrite_data_to_h_slice(
    e: &mut Expr,
    data_defines: &HashMap<String, DataDefineInfo>,
    tmp_counter: &mut usize,
) -> bool {
    if data_defines.is_empty() {
        return false;
    }
    let ExprNode::Send { recv: Some(to_h_call), method: slice_m, args: slice_args, block: None, .. } = &*e.node else {
        return false;
    };
    if slice_m.as_str() != "slice" || slice_args.is_empty() || slice_args.len() > 8 {
        return false;
    }
    let ExprNode::Send { recv: Some(target), method: to_h_m, args: to_h_args, block: None, .. } = &*to_h_call.node else {
        return false;
    };
    if to_h_m.as_str() != "to_h" || !to_h_args.is_empty() {
        return false;
    }
    let mut keys: Vec<String> = Vec::with_capacity(slice_args.len());
    let mut seen_keys = HashSet::default();
    for a in slice_args {
        let ExprNode::Lit { value: Literal::Sym { value } } = &*a.node else {
            return false;
        };
        let s = value.as_str();
        let bytes = s.as_bytes();
        if bytes.is_empty()
            || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
            || !bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            return false;
        }
        let s = s.to_string();
        if seen_keys.insert(s.clone()) {
            keys.push(s);
        }
    }
    let mut matching: Vec<&str> = Vec::new();
    for info in data_defines.values() {
        if info.has_custom_to_h {
            continue;
        }
        if keys.iter().all(|k| info.members.iter().any(|m| m == k)) {
            matching.push(info.full_name.as_str());
        }
    }
    matching.sort_unstable();
    matching.dedup();
    if matching.is_empty() || matching.len() > 4 {
        return false;
    }
    let id = next_id(tmp_counter);
    let dvar = format!("__rh_d_{id}");
    let cond = matching
        .iter()
        .enumerate()
        .map(|(i, cls)| {
            if i == 0 {
                format!("({dvar} = RH_DATA_RECV).instance_of?(::{cls})")
            } else {
                format!("{dvar}.instance_of?(::{cls})")
            }
        })
        .collect::<Vec<_>>()
        .join(" || ");
    let hash_fields = keys
        .iter()
        .map(|k| format!("{k}: {dvar}.{k}"))
        .collect::<Vec<_>>()
        .join(", ");
    let slice_syms = keys
        .iter()
        .map(|k| format!(":{k}"))
        .collect::<Vec<_>>()
        .join(", ");
    let src = format!(
        "if {cond}\n  {{ {hash_fields} }}\nelse\n  {dvar}.to_h.slice({slice_syms})\nend"
    );
    let target_expr = target.clone();
    let mut out = parse_template_expr(&src);
    replace_placeholders(&mut out, &[("RH_DATA_RECV", &target_expr)]);
    *e = out;
    true
}

/// 8. Rewrite `<recv>.association(<arg>).{loaded?, target, target=, reset, reader}`
/// to direct `ActiveRecord::Base#_rh_assoc_*` helpers (guarded by `is_a?(::ActiveRecord::Base)`),
/// eliminating `AssociationProxy` object allocations while preserving exact ivar slots.
fn try_rewrite_association_proxy_chain(e: &mut Expr, tmp_counter: &mut usize) -> bool {
    let extracted: Option<(Expr, Expr, &'static str, Option<Expr>)> = match &*e.node {
        ExprNode::Send { recv: Some(assoc_call), method, args, block: None, .. } => {
            let helper = match (method.as_str(), args.len()) {
                ("loaded?", 0) => Some(("_rh_assoc_loaded?", None)),
                ("target", 0) => Some(("_rh_assoc_target", None)),
                ("target=", 1) => Some(("_rh_assoc_set_target", Some(args[0].clone()))),
                ("reset", 0) => Some(("_rh_assoc_reset", None)),
                ("reader", 0) => Some(("_rh_assoc_reader", None)),
                _ => None,
            };
            if let Some((h, val)) = helper
                && let ExprNode::Send { recv: Some(owner), method: am, args: aargs, block: None, .. } = &*assoc_call.node
                && am.as_str() == "association"
                && aargs.len() == 1
            {
                Some((owner.clone(), aargs[0].clone(), h, val))
            } else {
                None
            }
        }
        ExprNode::Assign { target: LValue::Attr { recv: assoc_call, name }, value }
            if name.as_str() == "target" =>
        {
            if let ExprNode::Send { recv: Some(owner), method: am, args: aargs, block: None, .. } = &*assoc_call.node
                && am.as_str() == "association"
                && aargs.len() == 1
            {
                Some((owner.clone(), aargs[0].clone(), "_rh_assoc_set_target", Some(value.clone())))
            } else {
                None
            }
        }
        _ => None,
    };
    let Some((owner, arg, helper, val_opt)) = extracted else {
        return false;
    };
    let id = next_id(tmp_counter);
    let rvar = format!("__rh_ar_{id}");
    let avar = format!("__rh_an_{id}");
    let src = if let Some(_) = val_opt {
        format!(
            "if ({rvar} = RH_ASSOC_OWNER).is_a?(::ActiveRecord::Base)\n  {rvar}.{helper}(RH_ASSOC_ARG, RH_ASSOC_VAL)\nelse\n  {rvar}.association(RH_ASSOC_ARG).target = RH_ASSOC_VAL\nend"
        )
    } else {
        let orig_m = match helper {
            "_rh_assoc_loaded?" => "loaded?",
            "_rh_assoc_target" => "target",
            "_rh_assoc_reset" => "reset",
            _ => "reader",
        };
        format!(
            "if ({rvar} = RH_ASSOC_OWNER).is_a?(::ActiveRecord::Base)\n  {rvar}.{helper}(RH_ASSOC_ARG)\nelse\n  {rvar}.association(RH_ASSOC_ARG).{orig_m}\nend"
        )
    };
    let _ = avar;
    let mut out = parse_template_expr(&src);
    if let Some(val) = val_opt {
        replace_placeholders(&mut out, &[("RH_ASSOC_OWNER", &owner), ("RH_ASSOC_ARG", &arg), ("RH_ASSOC_VAL", &val)]);
    } else {
        replace_placeholders(&mut out, &[("RH_ASSOC_OWNER", &owner), ("RH_ASSOC_ARG", &arg)]);
    }
    *e = out;
    true
}

/// 9. Rewrite `h.fetch(k, [])` / `h.fetch(k, {})` with lazy default allocation
/// on Hash hits, preserving fresh mutable default allocation on misses.
fn try_rewrite_hash_fetch_empty_default(e: &mut Expr, tmp_counter: &mut usize) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else {
        return false;
    };
    if method.as_str() != "fetch" || args.len() != 2 {
        return false;
    }
    // Leave controller `@params.fetch(...)` untouched so lowered parameter
    // filter chains keep their canonical `@params.fetch(k, {})` form.
    if matches!(&*r.node, ExprNode::Ivar { name } if name.as_str() == "params") {
        return false;
    }
    let default_src = match &*args[1].node {
        ExprNode::Array { elements, .. } if elements.is_empty() => "[]",
        ExprNode::Hash { entries, kwargs: false } if entries.is_empty() => "{}",
        _ => return false,
    };
    let id = next_id(tmp_counter);
    let hvar = format!("__rh_fh_{id}");
    let kvar = format!("__rh_fk_{id}");
    let src = format!(
        "if ({hvar} = RH_FETCH_RECV).instance_of?(::Hash)\n  {kvar} = RH_FETCH_KEY\n  {hvar}.key?({kvar}) ? {hvar}[{kvar}] : {default_src}\nelse\n  {hvar}.fetch(RH_FETCH_KEY, {default_src})\nend"
    );
    let recv_expr = r.clone();
    let key_expr = args[0].clone();
    let mut out = parse_template_expr(&src);
    replace_placeholders(&mut out, &[("RH_FETCH_RECV", &recv_expr), ("RH_FETCH_KEY", &key_expr)]);
    *e = out;
    true
}

fn is_empty_guarded_array_expr(e: &Expr) -> bool {
    if let ExprNode::If { cond, .. } = &*e.node {
        let mut has_tag = false;
        fn scan(x: &Expr, found: &mut bool) {
            if let ExprNode::Assign { target: LValue::Var { name, .. }, .. } = &*x.node
                && (name.as_str().starts_with("__rh_xs_") || name.as_str().starts_with("__rh_ec_"))
            {
                *found = true;
                return;
            }
            x.node.for_each_child(&mut |c| if !*found { scan(c, found); });
        }
        scan(cond, &mut has_tag);
        return has_tag;
    }
    false
}

/// 10. Fuse `xs.compact.flat_map { |v| ... next [] ... }` into a zero-waste
/// `while` loop that skips `nil`, turns `next []` into `next`, and lazily
/// allocates the output Array only when non-empty elements are produced.
fn try_fuse_compact_flat_map(
    e: &mut Expr,
    outer_locals: &HashSet<String>,
    tmp_counter: &mut usize,
) -> bool {
    let ExprNode::Send { recv: Some(compact_call), method: fm_m, args: fm_args, block: Some(blk), .. } = &*e.node else {
        return false;
    };
    if fm_m.as_str() != "flat_map" || !fm_args.is_empty() {
        return false;
    }
    let ExprNode::Send { recv: Some(xs), method: c_m, args: c_args, block: None, .. } = &*compact_call.node else {
        return false;
    };
    if c_m.as_str() != "compact" || !c_args.is_empty() {
        return false;
    }
    let ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, body, .. } = &*blk.node else {
        return false;
    };
    if params.len() != 1 || rest_param.is_some() || !extra_params.is_empty() || block_param.is_some() {
        return false;
    }
    if block_body_unsafe_for_while(body, false, true)
        || block_body_may_mutate_snapshot(body, &[xs], &[], &mut Vec::new(), false)
    {
        return false;
    }

    let id = next_id(tmp_counter);
    let xs_var = format!("__rh_xs_{id}");
    let out_var = format!("__rh_out_{id}");
    let i_var = format!("__rh_i_{id}");
    let n_var = format!("__rh_n_{id}");
    let el_var = format!("__rh_el_{id}");
    let fm_var = format!("__rh_fm_{id}");

    let mut body_cloned = body.clone();
    let Some(mut reset_stmts) = prepare_fused_block_locals(
        &mut body_cloned,
        id,
        &[params[0].as_str()],
        block_locals,
        outer_locals,
    ) else {
        return false;
    };
    rewrite_top_level_next_empty_array(&mut body_cloned);
    rename_vars(&mut body_cloned, &[(params[0].as_str().to_string(), el_var.clone())]);
    let (mut prefix_stmts, tail_expr) = split_seq_tail(body_cloned);
    if !reset_stmts.is_empty() {
        reset_stmts.extend(prefix_stmts);
        prefix_stmts = reset_stmts;
    }

    let orig_fallback = Expr::new(
        e.span,
        ExprNode::Send {
            recv: Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        e.span,
                        ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(xs_var.as_str()) },
                    )),
                    method: Symbol::from("compact"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            )),
            method: Symbol::from("flat_map"),
            args: Vec::new(),
            block: Some(blk.clone()),
            parenthesized: false,
        },
    );

    let src = format!(
        "if ({xs_var} = RH_CFM_XS).instance_of?(::Array)\n\
           {out_var} = nil\n\
           {i_var} = 0\n\
           {n_var} = {xs_var}.length\n\
           while {i_var} < {n_var}\n\
             {el_var} = {xs_var}[{i_var}]\n\
             {i_var} += 1\n\
             next if {el_var}.nil?\n\
             RH_CFM_PREFIX\n\
             {fm_var} = RH_CFM_TAIL\n\
             if {fm_var}.instance_of?(::Array)\n\
               unless {fm_var}.empty?\n\
                 {out_var} ||= []\n\
                 {out_var}.concat({fm_var})\n\
               end\n\
             elsif {fm_var}.respond_to?(:to_ary) && !(__rh_ary = {fm_var}.to_ary).nil?\n\
               unless __rh_ary.empty?\n\
                 {out_var} ||= []\n\
                 {out_var}.concat(__rh_ary)\n\
               end\n\
             else\n\
               {out_var} ||= []\n\
               {out_var} << {fm_var}\n\
             end\n\
           end\n\
           {out_var} || []\n\
         else\n\
           RH_CFM_ORIG\n\
         end"
    );
    let xs_expr = xs.clone();
    let mut out = parse_template_expr(&src);
    splice_placeholder_stmts(&mut out, "RH_CFM_PREFIX", &prefix_stmts);
    replace_placeholders(&mut out, &[("RH_CFM_XS", &xs_expr), ("RH_CFM_TAIL", &tail_expr), ("RH_CFM_ORIG", &orig_fallback)]);
    *e = out;
    true
}

/// 10b. Short-circuit `.filter_map` / `.map` / `.uniq` / `.select` / `.reject`
/// immediately chained onto a fused `compact.flat_map` when the input Array is
/// empty (reusing the freshly created empty Array with 0 extra allocations).
fn try_guard_empty_extractor_chain(e: &mut Expr, tmp_counter: &mut usize) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, block, .. } = &*e.node else {
        return false;
    };
    if !matches!(method.as_str(), "filter_map" | "map" | "uniq" | "select" | "reject") || !args.is_empty() {
        return false;
    }
    if method.as_str() != "uniq" && block.is_none() {
        return false;
    }
    if !is_empty_guarded_array_expr(r) {
        return false;
    }
    let id = next_id(tmp_counter);
    let ec_var = format!("__rh_ec_{id}");
    let call_on_var = Expr::new(
        e.span,
        ExprNode::Send {
            recv: Some(Expr::new(
                e.span,
                ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(ec_var.as_str()) },
            )),
            method: method.clone(),
            args: Vec::new(),
            block: block.clone(),
            parenthesized: false,
        },
    );
    let src = format!(
        "if ({ec_var} = RH_EC_RECV).instance_of?(::Array) && {ec_var}.empty?\n\
           {ec_var}\n\
         else\n\
           RH_EC_CALL\n\
         end"
    );
    let recv_expr = r.clone();
    let mut out = parse_template_expr(&src);
    replace_placeholders(&mut out, &[("RH_EC_RECV", &recv_expr), ("RH_EC_CALL", &call_on_var)]);
    *e = out;
    true
}

fn match_each_with_index_recv(e: &Expr) -> Option<Expr> {
    if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node
        && method.as_str() == "each_with_index"
        && args.is_empty()
    {
        return Some(r.clone());
    }
    None
}

/// Top-down fusion for `a.flat_map { |it| it.each_with_index.to_a }.to_h`
/// before `it.each_with_index.to_a` is rewritten bottom-up.
fn try_fuse_flat_map_each_with_index_to_h(e: &mut Expr, tmp_counter: &mut usize) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else {
        return false;
    };
    if method.as_str() == "to_h"
        && args.is_empty()
        && let ExprNode::Send { recv: Some(outer_arr), method: fm_m, args: fm_args, block: Some(fm_blk), .. } = &*r.node
        && fm_m.as_str() == "flat_map"
        && fm_args.is_empty()
        && let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*fm_blk.node
        && params.len() == 1
        && extra_params.is_empty()
        && let ExprNode::Send { recv: Some(inner_ewi), method: to_a_m, args: to_a_args, block: None, .. } = &*body.node
        && to_a_m.as_str() == "to_a"
        && to_a_args.is_empty()
        && let Some(inner_var) = match_each_with_index_recv(inner_ewi)
        && matches!(&*inner_var.node, ExprNode::Var { name, .. } if name == &params[0])
    {
        let id = next_id(tmp_counter);
        let fa = format!("__rh_fa_{id}");
        let fh = format!("__rh_fh_{id}");
        let fi = format!("__rh_fi_{id}");
        let fn_v = format!("__rh_fn_{id}");
        let sub = format!("__rh_sub_{id}");
        let fj = format!("__rh_fj_{id}");
        let fm_v = format!("__rh_fm_{id}");
        let src = format!(
            "if ({fa} = RH_FM_ARR).instance_of?(::Array)\n\
               {fh} = {{}}\n\
               {fi} = 0\n\
               {fn_v} = {fa}.length\n\
               while {fi} < {fn_v}\n\
                 {sub} = {fa}[{fi}]\n\
                 if {sub}.instance_of?(::Array)\n\
                   {fj} = 0\n\
                   {fm_v} = {sub}.length\n\
                   while {fj} < {fm_v}\n\
                     {fh}[{sub}[{fj}]] = {fj}\n\
                     {fj} += 1\n\
                   end\n\
                 else\n\
                   {sub}.each_with_index {{ |__rh_k, __rh_v| {fh}[__rh_k] = __rh_v }}\n\
                 end\n\
                 {fi} += 1\n\
               end\n\
               {fh}\n\
             else\n\
               {fa}.flat_map {{ |it| it.each_with_index.to_a }}.to_h\n\
             end"
        );
        let arr_expr = outer_arr.clone();
        let mut out = parse_template_expr(&src);
        replace_placeholders(&mut out, &[("RH_FM_ARR", &arr_expr)]);
        *e = out;
        return true;
    }
    false
}

/// 11. Zero-Enumerator `each_with_index` fusions on Arrays:
/// - `a.each_with_index.sort_by { |el, idx| ... }.map { |x| x.first }`
/// - `a.each_with_index.to_h` (with or without block)
/// - `a.each_with_index.to_a`
/// - `a.each_with_index.sum { |el, idx| ... }`
/// - `a.each_with_index.map { |el, idx| ... }`
/// - `a.each_with_index.reduce(init) { |acc, pair| ... }`
fn try_fuse_each_with_index(
    e: &mut Expr,
    outer_locals: &HashSet<String>,
    tmp_counter: &mut usize,
) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, block, .. } = &*e.node else {
        return false;
    };

    // Pattern B: `a.each_with_index.sort_by { |el, idx| ... }.map { |x| x.first }`
    if method.as_str() == "map"
        && args.is_empty()
        && let Some(map_blk) = block
        && let ExprNode::Lambda { params: mp, rest_param: None, extra_params: mep, block_param: None, body: mbody, .. } = &*map_blk.node
        && mp.len() == 1
        && mep.is_empty()
        && matches!(
            &*mbody.node,
            ExprNode::Send { recv: Some(fr), method: fm, args: fa, block: None, .. }
                if fm.as_str() == "first" && fa.is_empty() && matches!(&*fr.node, ExprNode::Var { name, .. } if name == &mp[0])
        )
        && let ExprNode::Send { recv: Some(ewi_call), method: sb_m, args: sb_args, block: Some(sb_blk), .. } = &*r.node
        && sb_m.as_str() == "sort_by"
        && sb_args.is_empty()
        && let Some(arr_expr) = match_each_with_index_recv(ewi_call)
        && let ExprNode::Lambda { params: sp, rest_param: None, extra_params: sep, block_param: None, body: sbody, .. } = &*sb_blk.node
        && sp.len() == 2
        && sep.is_empty()
    {
        let id = next_id(tmp_counter);
        let ea = format!("__rh_ea_{id}");
        let ei = format!("__rh_ei_{id}");
        let ix = format!("__rh_ix_{id}");
        let el_name = sp[0].as_str();
        let mut body_renamed = sbody.clone();
        rename_vars(&mut body_renamed, &[(sp[1].as_str().to_string(), ix.clone())]);
        let (prefix_stmts, tail_expr) = split_seq_tail(body_renamed);

        let orig_fallback = Expr::new(
            e.span,
            ExprNode::Send {
                recv: Some(Expr::new(
                    e.span,
                    ExprNode::Send {
                        recv: Some(Expr::new(
                            e.span,
                            ExprNode::Send {
                                recv: Some(Expr::new(
                                    e.span,
                                    ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(ea.as_str()) },
                                )),
                                method: Symbol::from("each_with_index"),
                                args: Vec::new(),
                                block: None,
                                parenthesized: false,
                            },
                        )),
                        method: Symbol::from("sort_by"),
                        args: Vec::new(),
                        block: Some(sb_blk.clone()),
                        parenthesized: false,
                    },
                )),
                method: Symbol::from("map"),
                args: Vec::new(),
                block: Some(map_blk.clone()),
                parenthesized: false,
            },
        );
        let src = format!(
            "if ({ea} = RH_SB_ARR).instance_of?(::Array)\n\
               {ei} = -1\n\
               {ea}.sort_by do |{el_name}|\n\
                 {ei} += 1\n\
                 {ix} = {ei}\n\
                 RH_SB_PREFIX\n\
                 RH_SB_TAIL\n\
               end\n\
             else\n\
               RH_SB_ORIG\n\
             end"
        );
        let mut out = parse_template_expr(&src);
        splice_placeholder_stmts(&mut out, "RH_SB_PREFIX", &prefix_stmts);
        replace_placeholders(&mut out, &[("RH_SB_ARR", &arr_expr), ("RH_SB_TAIL", &tail_expr), ("RH_SB_ORIG", &orig_fallback)]);
        *e = out;
        return true;
    }

    // All remaining patterns require `<arr>.each_with_index.<method>` directly.
    let Some(arr_expr) = match_each_with_index_recv(r) else {
        return false;
    };

    // Pattern C: `a.each_with_index.to_h` (no block)
    if method.as_str() == "to_h" && args.is_empty() && block.is_none() {
        let id = next_id(tmp_counter);
        let ea = format!("__rh_ea_{id}");
        let eh = format!("__rh_eh_{id}");
        let ei = format!("__rh_ei_{id}");
        let en = format!("__rh_en_{id}");
        let src = format!(
            "if ({ea} = RH_EWI_ARR).instance_of?(::Array)\n\
               {eh} = {{}}\n\
               {ei} = 0\n\
               {en} = {ea}.length\n\
               while {ei} < {en}\n\
                 {eh}[{ea}[{ei}]] = {ei}\n\
                 {ei} += 1\n\
               end\n\
               {eh}\n\
             else\n\
               {ea}.each_with_index.to_h\n\
             end"
        );
        let mut out = parse_template_expr(&src);
        replace_placeholders(&mut out, &[("RH_EWI_ARR", &arr_expr)]);
        *e = out;
        return true;
    }

    // Pattern D: `a.each_with_index.to_a`
    if method.as_str() == "to_a" && args.is_empty() && block.is_none() {
        let id = next_id(tmp_counter);
        let ea = format!("__rh_ea_{id}");
        let eo = format!("__rh_eo_{id}");
        let ei = format!("__rh_ei_{id}");
        let en = format!("__rh_en_{id}");
        let src = format!(
            "if ({ea} = RH_EWI_ARR).instance_of?(::Array)\n\
               {en} = {ea}.length\n\
               {eo} = ::Array.new({en})\n\
               {ei} = 0\n\
               while {ei} < {en}\n\
                 {eo}[{ei}] = [{ea}[{ei}], {ei}]\n\
                 {ei} += 1\n\
               end\n\
               {eo}\n\
             else\n\
               {ea}.each_with_index.to_a\n\
             end"
        );
        let mut out = parse_template_expr(&src);
        replace_placeholders(&mut out, &[("RH_EWI_ARR", &arr_expr)]);
        *e = out;
        return true;
    }

    // Pattern E: `a.each_with_index.sum { |el, idx| ... }`
    if method.as_str() == "sum"
        && args.is_empty()
        && let Some(blk) = block
        && let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, block_locals, body, .. } = &*blk.node
        && params.len() == 2
        && extra_params.is_empty()
        && !block_body_unsafe_for_while(body, false, false)
    {
        let id = next_id(tmp_counter);
        let ea = format!("__rh_ea_{id}");
        let es = format!("__rh_es_{id}");
        let ei = format!("__rh_ei_{id}");
        let en = format!("__rh_en_{id}");
        let el = format!("__rh_el_{id}");
        let ix = format!("__rh_ix_{id}");
        let mut body_renamed = body.clone();
        let Some(mut reset_stmts) = prepare_fused_block_locals(
            &mut body_renamed,
            id,
            &[params[0].as_str(), params[1].as_str()],
            block_locals,
            outer_locals,
        ) else {
            return false;
        };
        rename_vars(
            &mut body_renamed,
            &[
                (params[0].as_str().to_string(), el.clone()),
                (params[1].as_str().to_string(), ix.clone()),
            ],
        );
        let (mut prefix_stmts, tail_expr) = split_seq_tail(body_renamed);
        if !reset_stmts.is_empty() {
            reset_stmts.extend(prefix_stmts);
            prefix_stmts = reset_stmts;
        }
        let orig_fallback = Expr::new(
            e.span,
            ExprNode::Send {
                recv: Some(Expr::new(
                    e.span,
                    ExprNode::Send {
                        recv: Some(Expr::new(
                            e.span,
                            ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(ea.as_str()) },
                        )),
                        method: Symbol::from("each_with_index"),
                        args: Vec::new(),
                        block: None,
                        parenthesized: false,
                    },
                )),
                method: Symbol::from("sum"),
                args: Vec::new(),
                block: Some(blk.clone()),
                parenthesized: false,
            },
        );
        let src = format!(
            "if ({ea} = RH_EWI_ARR).instance_of?(::Array)\n\
               {es} = 0\n\
               {ei} = 0\n\
               {en} = {ea}.length\n\
               while {ei} < {en}\n\
                 {el} = {ea}[{ei}]\n\
                 {ix} = {ei}\n\
                 RH_EWI_PREFIX\n\
                 {es} += (RH_EWI_TAIL)\n\
                 {ei} += 1\n\
               end\n\
               {es}\n\
             else\n\
               RH_EWI_ORIG\n\
             end"
        );
        let mut out = parse_template_expr(&src);
        splice_placeholder_stmts(&mut out, "RH_EWI_PREFIX", &prefix_stmts);
        replace_placeholders(&mut out, &[("RH_EWI_ARR", &arr_expr), ("RH_EWI_TAIL", &tail_expr), ("RH_EWI_ORIG", &orig_fallback)]);
        *e = out;
        return true;
    }

    // Pattern F: `a.each_with_index.map { |el, idx| ... }`
    if method.as_str() == "map"
        && args.is_empty()
        && let Some(blk) = block
        && let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, block_locals, body, .. } = &*blk.node
        && params.len() == 2
        && extra_params.is_empty()
        && !block_body_unsafe_for_while(body, false, false)
    {
        let id = next_id(tmp_counter);
        let ea = format!("__rh_ea_{id}");
        let eo = format!("__rh_eo_{id}");
        let ei = format!("__rh_ei_{id}");
        let en = format!("__rh_en_{id}");
        let el = format!("__rh_el_{id}");
        let ix = format!("__rh_ix_{id}");
        let mut body_renamed = body.clone();
        let Some(mut reset_stmts) = prepare_fused_block_locals(
            &mut body_renamed,
            id,
            &[params[0].as_str(), params[1].as_str()],
            block_locals,
            outer_locals,
        ) else {
            return false;
        };
        rename_vars(
            &mut body_renamed,
            &[
                (params[0].as_str().to_string(), el.clone()),
                (params[1].as_str().to_string(), ix.clone()),
            ],
        );
        let (mut prefix_stmts, tail_expr) = split_seq_tail(body_renamed);
        if !reset_stmts.is_empty() {
            reset_stmts.extend(prefix_stmts);
            prefix_stmts = reset_stmts;
        }
        let orig_fallback = Expr::new(
            e.span,
            ExprNode::Send {
                recv: Some(Expr::new(
                    e.span,
                    ExprNode::Send {
                        recv: Some(Expr::new(
                            e.span,
                            ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(ea.as_str()) },
                        )),
                        method: Symbol::from("each_with_index"),
                        args: Vec::new(),
                        block: None,
                        parenthesized: false,
                    },
                )),
                method: Symbol::from("map"),
                args: Vec::new(),
                block: Some(blk.clone()),
                parenthesized: false,
            },
        );
        let src = format!(
            "if ({ea} = RH_EWI_ARR).instance_of?(::Array)\n\
               {en} = {ea}.length\n\
               {eo} = ::Array.new({en})\n\
               {ei} = 0\n\
               while {ei} < {en}\n\
                 {el} = {ea}[{ei}]\n\
                 {ix} = {ei}\n\
                 RH_EWI_PREFIX\n\
                 {eo}[{ei}] = (RH_EWI_TAIL)\n\
                 {ei} += 1\n\
               end\n\
               {eo}\n\
             else\n\
               RH_EWI_ORIG\n\
             end"
        );
        let mut out = parse_template_expr(&src);
        splice_placeholder_stmts(&mut out, "RH_EWI_PREFIX", &prefix_stmts);
        replace_placeholders(&mut out, &[("RH_EWI_ARR", &arr_expr), ("RH_EWI_TAIL", &tail_expr), ("RH_EWI_ORIG", &orig_fallback)]);
        *e = out;
        return true;
    }

    // Pattern G: `a.each_with_index.to_h { |el, idx| ... [k, v] }`
    if method.as_str() == "to_h"
        && args.is_empty()
        && let Some(blk) = block
        && let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, block_locals, body, .. } = &*blk.node
        && params.len() == 2
        && extra_params.is_empty()
        && !block_body_unsafe_for_while(body, false, false)
    {
        let id = next_id(tmp_counter);
        let ea = format!("__rh_ea_{id}");
        let eh = format!("__rh_eh_{id}");
        let ei = format!("__rh_ei_{id}");
        let en = format!("__rh_en_{id}");
        let el = format!("__rh_el_{id}");
        let ix = format!("__rh_ix_{id}");
        let mut body_renamed = body.clone();
        let Some(mut reset_stmts) = prepare_fused_block_locals(
            &mut body_renamed,
            id,
            &[params[0].as_str(), params[1].as_str()],
            block_locals,
            outer_locals,
        ) else {
            return false;
        };
        rename_vars(
            &mut body_renamed,
            &[
                (params[0].as_str().to_string(), el.clone()),
                (params[1].as_str().to_string(), ix.clone()),
            ],
        );
        let (mut prefix_stmts, tail_expr) = split_seq_tail(body_renamed);
        if !reset_stmts.is_empty() {
            reset_stmts.extend(prefix_stmts);
            prefix_stmts = reset_stmts;
        }
        if let ExprNode::Array { elements, .. } = &*tail_expr.node
            && elements.len() == 2
            && !matches!(&*elements[0].node, ExprNode::Splat { .. })
            && !matches!(&*elements[1].node, ExprNode::Splat { .. })
        {
            let k_expr = elements[0].clone();
            let v_expr = elements[1].clone();
            let orig_fallback = Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        e.span,
                        ExprNode::Send {
                            recv: Some(Expr::new(
                                e.span,
                                ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(ea.as_str()) },
                            )),
                            method: Symbol::from("each_with_index"),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    )),
                    method: Symbol::from("to_h"),
                    args: Vec::new(),
                    block: Some(blk.clone()),
                    parenthesized: false,
                },
            );
            let src = format!(
                "if ({ea} = RH_EWI_ARR).instance_of?(::Array)\n\
                   {eh} = {{}}\n\
                   {ei} = 0\n\
                   {en} = {ea}.length\n\
                   while {ei} < {en}\n\
                     {el} = {ea}[{ei}]\n\
                     {ix} = {ei}\n\
                     RH_EWI_PREFIX\n\
                     {eh}[RH_EWI_K] = (RH_EWI_V)\n\
                     {ei} += 1\n\
                   end\n\
                   {eh}\n\
                 else\n\
                   RH_EWI_ORIG\n\
                 end"
            );
            let mut out = parse_template_expr(&src);
            splice_placeholder_stmts(&mut out, "RH_EWI_PREFIX", &prefix_stmts);
            replace_placeholders(
                &mut out,
                &[
                    ("RH_EWI_ARR", &arr_expr),
                    ("RH_EWI_K", &k_expr),
                    ("RH_EWI_V", &v_expr),
                    ("RH_EWI_ORIG", &orig_fallback),
                ],
            );
            *e = out;
            return true;
        }
    }

    // Pattern H: `a.each_with_index.reduce(init) { |acc, pair| k, idx = pair; ... }`
    if matches!(method.as_str(), "reduce" | "inject")
        && args.len() == 1
        && let Some(blk) = block
        && let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, block_locals, body, .. } = &*blk.node
        && params.len() == 2
        && extra_params.is_empty()
        && !block_body_unsafe_for_while(body, false, false)
    {
        let acc_param = params[0].as_str().to_string();
        let pair_param = params[1].as_str().to_string();
        if let ExprNode::Seq { exprs } = &*body.node
            && exprs.len() >= 2
            && let ExprNode::MultiAssign { targets, value } = &*exprs[0].node
            && targets.len() == 2
            && matches!(&*value.node, ExprNode::Var { name, .. } if name.as_str() == pair_param)
            && let (LValue::Var { name: k_var, .. }, LValue::Var { name: i_var, .. }) = (&targets[0], &targets[1])
        {
            let rest_stmts = exprs[1..].to_vec();
            let rest_expr = if rest_stmts.len() == 1 {
                rest_stmts.into_iter().next().unwrap()
            } else {
                Expr::new(body.span, ExprNode::Seq { exprs: rest_stmts })
            };
            if !expr_mentions_var_name(&rest_expr, &pair_param) {
                let id = next_id(tmp_counter);
                let ea = format!("__rh_ea_{id}");
                let eacc = format!("__rh_eacc_{id}");
                let ei = format!("__rh_ei_{id}");
                let en = format!("__rh_en_{id}");
                let el = format!("__rh_el_{id}");
                let ix = format!("__rh_ix_{id}");
                let mut rest_renamed = rest_expr;
                let Some(mut reset_stmts) = prepare_fused_block_locals(
                    &mut rest_renamed,
                    id,
                    &[acc_param.as_str(), k_var.as_str(), i_var.as_str()],
                    block_locals,
                    outer_locals,
                ) else {
                    return false;
                };
                rename_vars(
                    &mut rest_renamed,
                    &[
                        (acc_param, eacc.clone()),
                        (k_var.as_str().to_string(), el.clone()),
                        (i_var.as_str().to_string(), ix.clone()),
                    ],
                );
                let (mut prefix_stmts, tail_expr) = split_seq_tail(rest_renamed);
                if !reset_stmts.is_empty() {
                    reset_stmts.extend(prefix_stmts);
                    prefix_stmts = reset_stmts;
                }
                let init_expr = args[0].clone();
                let orig_fallback = Expr::new(
                    e.span,
                    ExprNode::Send {
                        recv: Some(Expr::new(
                            e.span,
                            ExprNode::Send {
                                recv: Some(Expr::new(
                                    e.span,
                                    ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(ea.as_str()) },
                                )),
                                method: Symbol::from("each_with_index"),
                                args: Vec::new(),
                                block: None,
                                parenthesized: false,
                            },
                        )),
                        method: method.clone(),
                        args: vec![init_expr.clone()],
                        block: Some(blk.clone()),
                        parenthesized: true,
                    },
                );
                let src = format!(
                    "if ({ea} = RH_EWI_ARR).instance_of?(::Array)\n\
                       {eacc} = RH_EWI_INIT\n\
                       {ei} = 0\n\
                       {en} = {ea}.length\n\
                       while {ei} < {en}\n\
                         {el} = {ea}[{ei}]\n\
                         {ix} = {ei}\n\
                         RH_EWI_PREFIX\n\
                         {eacc} = (RH_EWI_TAIL)\n\
                         {ei} += 1\n\
                       end\n\
                       {eacc}\n\
                     else\n\
                       RH_EWI_ORIG\n\
                     end"
                );
                let mut out = parse_template_expr(&src);
                splice_placeholder_stmts(&mut out, "RH_EWI_PREFIX", &prefix_stmts);
                replace_placeholders(
                    &mut out,
                    &[
                        ("RH_EWI_ARR", &arr_expr),
                        ("RH_EWI_INIT", &init_expr),
                        ("RH_EWI_TAIL", &tail_expr),
                        ("RH_EWI_ORIG", &orig_fallback),
                    ],
                );
                *e = out;
                return true;
            }
        }
    }

    false
}

/// 12. Fuse `a.zip(b).each { |x, y| ... }` (in value-discarded statement position)
/// and `a.zip(b).map { |x, y| ... }` / `a.zip(b).map { _1 + _2 }` into direct
/// `while` loops without allocating `a.length` intermediate 2-element pair Arrays.
fn try_fuse_zip(
    e: &mut Expr,
    discarded_result: bool,
    outer_locals: &HashSet<String>,
    tmp_counter: &mut usize,
) -> bool {
    let ExprNode::Send { recv: Some(zip_call), method, args, block: Some(blk), .. } = &*e.node else {
        return false;
    };
    if !args.is_empty() {
        return false;
    }
    let is_each = method.as_str() == "each";
    let is_map = method.as_str() == "map";
    if (!is_each || !discarded_result) && !is_map {
        return false;
    }
    let ExprNode::Send { recv: Some(a_expr), method: zip_m, args: zip_args, block: None, .. } = &*zip_call.node else {
        return false;
    };
    if zip_m.as_str() != "zip" || zip_args.len() != 1 {
        return false;
    }
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, block_locals, body, .. } = &*blk.node else {
        return false;
    };
    if !extra_params.is_empty() {
        return false;
    }
    let pair_names: Option<(String, String)> = if params.len() == 2 {
        Some((params[0].as_str().to_string(), params[1].as_str().to_string()))
    } else if params.is_empty() {
        let max_np = max_numbered_param(body);
        if max_np == 2 {
            Some(("_1".to_string(), "_2".to_string()))
        } else {
            None
        }
    } else {
        None
    };
    let Some((p0, p1)) = pair_names else {
        return false;
    };
    let mut block_bound: Vec<&str> = vec![p0.as_str(), p1.as_str()];
    for l in block_locals {
        block_bound.push(l.as_str());
    }
    let mut push_targets: Vec<String> = Vec::new();
    if block_body_unsafe_for_while(body, is_each, false)
        || block_body_may_mutate_snapshot(body, &[a_expr, &zip_args[0]], &block_bound, &mut push_targets, is_each)
    {
        return false;
    }

    let id = next_id(tmp_counter);
    let za = format!("__rh_za_{id}");
    let zb = format!("__rh_zb_{id}");
    let zi = format!("__rh_zi_{id}");
    let zn = format!("__rh_zn_{id}");
    let zx = format!("__rh_zx_{id}");
    let zy = format!("__rh_zy_{id}");
    let alias_guards: String = push_targets
        .iter()
        .map(|v| format!(" && !{v}.equal?({za}) && !{v}.equal?({zb})"))
        .collect();

    let mut body_renamed = body.clone();
    let Some(mut reset_stmts) = prepare_fused_block_locals(
        &mut body_renamed,
        id,
        &[p0.as_str(), p1.as_str()],
        block_locals,
        outer_locals,
    ) else {
        return false;
    };
    rename_vars(&mut body_renamed, &[(p0, zx.clone()), (p1, zy.clone())]);

    let a_cl = a_expr.clone();
    let b_cl = zip_args[0].clone();
    let orig_fallback = Expr::new(
        e.span,
        ExprNode::Send {
            recv: Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        e.span,
                        ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(za.as_str()) },
                    )),
                    method: Symbol::from("zip"),
                    args: vec![Expr::new(
                        e.span,
                        ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(zb.as_str()) },
                    )],
                    block: None,
                    parenthesized: true,
                },
            )),
            method: method.clone(),
            args: Vec::new(),
            block: Some(blk.clone()),
            parenthesized: false,
        },
    );

    if is_each {
        let mut body_stmts = match *body_renamed.node {
            ExprNode::Seq { exprs } => exprs,
            _ => vec![body_renamed],
        };
        if !reset_stmts.is_empty() {
            reset_stmts.extend(body_stmts);
            body_stmts = reset_stmts;
        }
        let src = format!(
            "begin\n\
               {za} = RH_ZIP_A\n\
               {zb} = RH_ZIP_B\n\
               if {za}.instance_of?(::Array) && {zb}.instance_of?(::Array){alias_guards}\n\
                 {zi} = 0\n\
                 {zn} = {za}.length\n\
                 while {zi} < {zn}\n\
                   {zx} = {za}[{zi}]\n\
                   {zy} = {zb}[{zi}]\n\
                   {zi} += 1\n\
                   RH_ZIP_BODY\n\
                 end\n\
                 nil\n\
               else\n\
                 RH_ZIP_ORIG\n\
               end\n\
             end"
        );
        let mut out = parse_template_expr(&src);
        splice_placeholder_stmts(&mut out, "RH_ZIP_BODY", &body_stmts);
        replace_placeholders(&mut out, &[("RH_ZIP_A", &a_cl), ("RH_ZIP_B", &b_cl), ("RH_ZIP_ORIG", &orig_fallback)]);
        *e = out;
    } else {
        let zo = format!("__rh_zo_{id}");
        let (mut prefix_stmts, tail_expr) = split_seq_tail(body_renamed);
        if !reset_stmts.is_empty() {
            reset_stmts.extend(prefix_stmts);
            prefix_stmts = reset_stmts;
        }
        let src = format!(
            "begin\n\
               {za} = RH_ZIP_A\n\
               {zb} = RH_ZIP_B\n\
               if {za}.instance_of?(::Array) && {zb}.instance_of?(::Array)\n\
                 {zn} = {za}.length\n\
                 {zo} = ::Array.new({zn})\n\
                 {zi} = 0\n\
                 while {zi} < {zn}\n\
                   {zx} = {za}[{zi}]\n\
                   {zy} = {zb}[{zi}]\n\
                   RH_ZIP_PREFIX\n\
                   {zo}[{zi}] = (RH_ZIP_TAIL)\n\
                   {zi} += 1\n\
                 end\n\
                 {zo}\n\
               else\n\
                 RH_ZIP_ORIG\n\
               end\n\
             end"
        );
        let mut out = parse_template_expr(&src);
        splice_placeholder_stmts(&mut out, "RH_ZIP_PREFIX", &prefix_stmts);
        replace_placeholders(
            &mut out,
            &[("RH_ZIP_A", &a_cl), ("RH_ZIP_B", &b_cl), ("RH_ZIP_TAIL", &tail_expr), ("RH_ZIP_ORIG", &orig_fallback)],
        );
        *e = out;
    }
    true
}

/// 13. Pack homogeneous 2-element `(Integer, Integer)` or `(Time, Integer)` keys
/// in `arr.sort_by { |x| [e1, e2] }` into a single Integer key (immediate 62-bit
/// Fixnum for `(Int, Int)` and exact nanosecond+int32 Integer for `(Time, Int)`),
/// eliminating per-element Array allocations and `Array#<=>`/`Time#<=>` dispatches.
/// Falls back cleanly via zero-backtrace `catch`/`throw` if any element has
/// another type or out-of-range integer.
fn try_pack_sort_by_pair(e: &mut Expr, tmp_counter: &mut usize) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, block: Some(blk), .. } = &*e.node else {
        return false;
    };
    if method.as_str() != "sort_by" || !args.is_empty() {
        return false;
    }
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*blk.node else {
        return false;
    };
    if params.len() != 1 || !extra_params.is_empty() {
        return false;
    }
    let ExprNode::Array { elements, .. } = &*body.node else {
        return false;
    };
    if elements.len() != 2
        || matches!(&*elements[0].node, ExprNode::Splat { .. })
        || matches!(&*elements[1].node, ExprNode::Splat { .. })
    {
        return false;
    }
    if !is_pure_side_effect_free_sort_key(&elements[0]) || !is_pure_side_effect_free_sort_key(&elements[1]) {
        return false;
    }
    let id = next_id(tmp_counter);
    let sa = format!("__rh_sa_{id}");
    let sm = format!("__rh_sm_{id}");
    let sr = format!("__rh_sr_{id}");
    let k1 = format!("__rh_k1_{id}");
    let k2 = format!("__rh_k2_{id}");
    let p_name = params[0].as_str();
    let e1 = elements[0].clone();
    let e2 = elements[1].clone();
    let recv_expr = r.clone();
    let orig_on_sa = Expr::new(
        e.span,
        ExprNode::Send {
            recv: Some(Expr::new(
                e.span,
                ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(sa.as_str()) },
            )),
            method: Symbol::from("sort_by"),
            args: Vec::new(),
            block: Some(blk.clone()),
            parenthesized: false,
        },
    );
    let src = format!(
        "if ({sa} = RH_SB_RECV).instance_of?(::Array)\n\
           {sm} = nil\n\
           {sr} = catch(:__rh_sf) do\n\
             {sa}.sort_by do |{p_name}|\n\
               {k1} = (RH_SB_E1)\n\
               {k2} = (RH_SB_E2)\n\
               if {k2}.instance_of?(::Integer) && {k2} >= -2147483648 && {k2} < 2147483648\n\
                 if {k1}.instance_of?(::Integer) && {k1} >= -536870912 && {k1} < 536870912 && ({sm}.nil? || {sm} == 0)\n\
                   {sm} = 0\n\
                   ({k1} << 32) | ({k2} + 2147483648)\n\
                 elsif {k1}.instance_of?(::Time) && ({sm}.nil? || {sm} == 1)\n\
                   {sm} = 1\n\
                   (({k1}.tv_sec * 1_000_000_000 + {k1}.tv_nsec) << 32) | ({k2} + 2147483648)\n\
                 else\n\
                   throw(:__rh_sf, nil)\n\
                 end\n\
               else\n\
                 throw(:__rh_sf, nil)\n\
               end\n\
             end\n\
           end\n\
           {sr}.nil? ? RH_SB_ORIG : {sr}\n\
         else\n\
           RH_SB_ORIG\n\
         end"
    );
    let mut out = parse_template_expr(&src);
    replace_placeholders(
        &mut out,
        &[("RH_SB_RECV", &recv_expr), ("RH_SB_E1", &e1), ("RH_SB_E2", &e2), ("RH_SB_ORIG", &orig_on_sa)],
    );
    *e = out;
    true
}

/// Collect field reader names and constant names of any `Data.define(:a, :b, ...)`
/// constants declared directly on `lc` so pure-method analysis recognizes read-only
/// accesses and `.new` construction on locally defined Data structs generically.
fn collect_local_data_info(lc: &LibraryClass) -> (HashSet<String>, HashSet<String>) {
    let mut fields = HashSet::default();
    let mut consts = HashSet::default();
    for (cname, val) in lc.constants() {
        let mut cur = unwrap_freeze(val);
        if let ExprNode::Send { recv: Some(r), method, args, .. } = &*cur.node
            && method.as_str() == "define"
            && matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "Data"))
        {
            consts.insert(cname.as_str().to_string());
            for arg in args {
                if let ExprNode::Lit { value: Literal::Sym { value } } = &*arg.node {
                    fields.insert(value.as_str().to_string());
                }
            }
        }
        let _ = &mut cur;
    }
    (fields, consts)
}

/// Auto-memoize provably pure class methods on non-AR utility classes that
/// perform regex scanning (`scan` / `to_enum(:scan)` / `_rh_scan_prefiltered`)
/// over `*args` (or 1-2 string args) in `Fiber[:__rh_pure_memo]` (cleared at
/// the end of every request in `Main.dispatch_core`).
fn memoize_pure_scan_class_methods(lc: &mut LibraryClass) {
    let class_name = lc.name.0.as_str().to_string();
    let (data_fields, data_consts) = collect_local_data_info(lc);
    let class_consts: HashSet<String> = lc
        .constants()
        .filter(|(cname, val)| {
            data_consts.contains(cname.as_str())
                || matches!(&*unwrap_freeze(val).node, ExprNode::Lit { value: Literal::Regex { .. } })
                || matches!(
                    &*unwrap_freeze(val).node,
                    ExprNode::Send { recv: Some(r), method, .. }
                        if method.as_str() == "new"
                            && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Regexp")
                )
        })
        .map(|(cname, _)| cname.as_str().to_string())
        .collect();
    let mut pure_names: HashSet<String> = HashSet::default();
    let mut changed = true;
    while changed {
        changed = false;
        for m in lc.methods() {
            if m.receiver != MethodReceiver::Class || pure_names.contains(m.name.as_str()) {
                continue;
            }
            if is_memoizable_pure_class_method(
                m,
                &class_name,
                &pure_names,
                &data_fields,
                &data_consts,
                &class_consts,
            ) {
                pure_names.insert(m.name.as_str().to_string());
                changed = true;
            }
        }
    }
    if pure_names.is_empty() {
        return;
    }

    for m in lc.methods_mut() {
        if m.receiver != MethodReceiver::Class || !pure_names.contains(m.name.as_str()) {
            continue;
        }
        if !body_contains_scan_or_pure_call(&m.body, &pure_names) {
            continue;
        }
        if expr_contains_return(&m.body) {
            continue;
        }
        let args_array_src = if m.params.len() == 1 && m.params[0].rest && !m.params[0].keyword {
            m.params[0].name.as_str().to_string()
        } else if m.params.len() == 1
            && !m.params[0].rest
            && !m.params[0].keyword
            && !m.params[0].forwarding
            && m.params[0].default.is_none()
        {
            m.params[0].name.as_str().to_string()
        } else if !m.params.is_empty()
            && m.params.len() <= 2
            && m.params.iter().all(|p| !p.rest && !p.keyword && !p.forwarding && p.default.is_none())
        {
            let elems = m.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ");
            format!("[{elems}]")
        } else {
            continue;
        };

        let tag_sym = super::expr::ruby_str_literal(&format!("{class_name}.{}", m.name.as_str()));
        let prelude_src = format!(
            "def self.__rh_p\n\
               __rh_pm = ::Fiber[:__rh_pure_memo]\n\
               __rh_pk = nil\n\
               if __rh_pm\n\
                 __rh_pk = {args_array_src}\n\
                 __rh_hit = ::ActiveSupport._rh_pure_memo_get(__rh_pm, :{tag_sym}, __rh_pk)\n\
                 return __rh_hit unless __rh_hit.equal?(::ActiveSupport::RH_PURE_MEMO_MISS)\n\
               end\n\
             end\n"
        );
        let epilogue_src = format!(
            "def self.__rh_e\n\
               __rh_res = RH_PURE_MEMO_BODY_PLACEHOLDER\n\
               ::ActiveSupport._rh_pure_memo_put(__rh_pm, :{tag_sym}, __rh_pk, __rh_res) if __rh_pm\n\
               __rh_res\n\
             end\n"
        );
        let prelude = crate::runtime_src::parse_methods(&prelude_src)
            .expect("cruby_peepholes: pure memo prelude parses")
            .remove(0)
            .body;
        let mut epilogue = crate::runtime_src::parse_methods(&epilogue_src)
            .expect("cruby_peepholes: pure memo epilogue parses")
            .remove(0)
            .body;

        let orig_body = std::mem::replace(
            &mut m.body,
            Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
        );
        let (prefix_stmts, tail_expr) = match *orig_body.node {
            ExprNode::Seq { mut exprs } if !exprs.is_empty() => {
                let last = exprs.pop().unwrap();
                (exprs, last)
            }
            _ => (Vec::new(), orig_body),
        };
        replace_placeholder_const(&mut epilogue, "RH_PURE_MEMO_BODY_PLACEHOLDER", &tail_expr);

        let mut all_stmts = Vec::new();
        match *prelude.node {
            ExprNode::Seq { exprs } => all_stmts.extend(exprs),
            _ => all_stmts.push(prelude),
        }
        all_stmts.extend(prefix_stmts);
        match *epilogue.node {
            ExprNode::Seq { exprs } => all_stmts.extend(exprs),
            _ => all_stmts.push(epilogue),
        }
        m.body = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: all_stmts });
    }
}

fn replace_placeholder_const(e: &mut Expr, placeholder: &str, replacement: &Expr) {
    if matches!(&*e.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == placeholder) {
        *e = replacement.clone();
        return;
    }
    e.node.for_each_child_mut(&mut |c| replace_placeholder_const(c, placeholder, replacement));
}

fn expr_contains_return(e: &Expr) -> bool {
    if matches!(&*e.node, ExprNode::Return { .. }) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found |= expr_contains_return(c));
    found
}

fn body_contains_scan_or_pure_call(e: &Expr, pure_names: &HashSet<String>) -> bool {
    if let ExprNode::Send { method, .. } = &*e.node {
        let m = method.as_str();
        if m == "scan" || m == "_rh_scan_prefiltered" || m == "to_enum" || pure_names.contains(m) {
            return true;
        }
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found |= body_contains_scan_or_pure_call(c, pure_names));
    found
}

const PURE_METHODS: &[&str] = &[
    "compact", "flat_map", "filter_map", "map", "select", "reject", "uniq", "flatten",
    "to_s", "to_i", "to_f", "to_a", "to_h", "to_sym", "downcase", "upcase", "strip",
    "lstrip", "rstrip", "chomp", "chop", "squeeze", "tr", "sub", "gsub", "split",
    "slice", "byteslice", "include?", "start_with?", "end_with?", "empty?", "nil?",
    "match", "match?", "scan", "to_enum", "last_match", "[]", "first", "last",
    "length", "size", "count", "any?", "all?", "none?", "group_by", "values",
    "values_at", "keys", "merge", "max", "min", "sort", "sort_by", "reverse",
    "join", "zip", "each", "each_with_object", "new", "present?", "blank?",
    "==", "!=", "<", ">", "<=", ">=", "+", "-", "*", "/", "%", "!",
    "_rh_scan_prefiltered", "_rh_first_present_line", "_rh_split_normalized_uniq",
];

fn is_memoizable_pure_class_method(
    m: &MethodDef,
    class_name: &str,
    pure_names: &HashSet<String>,
    data_fields: &HashSet<String>,
    data_consts: &HashSet<String>,
    class_consts: &HashSet<String>,
) -> bool {
    if m.block_param.is_some() || m.has_anonymous_block || m.unsupported_formals.is_some() {
        return false;
    }
    let ok_params = (m.params.len() == 1 && m.params[0].rest && !m.params[0].keyword)
        || (!m.params.is_empty()
            && m.params.len() <= 2
            && m.params.iter().all(|p| !p.rest && !p.keyword && !p.forwarding && p.default.is_none()));
    if !ok_params {
        return false;
    }
    expr_is_pure(&m.body, class_name, pure_names, data_fields, data_consts, class_consts)
}

fn expr_is_pure(
    e: &Expr,
    class_name: &str,
    pure_names: &HashSet<String>,
    data_fields: &HashSet<String>,
    data_consts: &HashSet<String>,
    class_consts: &HashSet<String>,
) -> bool {
    match &*e.node {
        ExprNode::Ivar { .. }
        | ExprNode::Super { .. }
        | ExprNode::Yield { .. }
        | ExprNode::Raise { .. }
        | ExprNode::BeginRescue { .. } => return false,
        ExprNode::Var { name, .. } if name.as_str().starts_with('$') || name.as_str().starts_with("@@") => {
            return false;
        }
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
            if !matches!(target, LValue::Var { .. }) {
                return false;
            }
        }
        ExprNode::Const { path } => {
            let segs: Vec<&str> = path
                .iter()
                .map(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .collect();
            let joined = segs.join("::");
            let self_prefix_match = segs.len() >= 2
                && segs[..segs.len() - 1].join("::") == class_name;
            let leaf = segs.last().copied().unwrap_or("");
            let is_allowed_const = joined == class_name
                || ((segs.len() == 1 || self_prefix_match) && (class_consts.contains(leaf) || data_consts.contains(leaf)))
                || matches!(segs.as_slice(), ["Regexp"] | ["ActiveSupport"] | ["Set"] | ["String"] | ["Array"] | ["Hash"]);
            if !is_allowed_const {
                return false;
            }
        }
        ExprNode::Send { recv, method, .. } => {
            let m = method.as_str();
            if let Some(r) = recv
                && let ExprNode::Const { path } = &*r.node
            {
                let segs: Vec<&str> = path
                    .iter()
                    .map(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .collect();
                let joined = segs.join("::");
                let is_self_class = joined == class_name;
                let self_prefix_match = segs.len() >= 2
                    && segs[..segs.len() - 1].join("::") == class_name;
                let leaf = segs.last().copied().unwrap_or("");
                let is_local_const = (segs.len() == 1 || self_prefix_match)
                    && class_consts.contains(leaf);
                let is_local_data = (segs.len() == 1 || self_prefix_match)
                    && data_consts.contains(leaf);
                let is_known_pure_const =
                    matches!(segs.as_slice(), ["Regexp"] | ["ActiveSupport"]);
                let is_pure_ctor_target = is_local_data
                    || matches!(segs.as_slice(), ["Set"] | ["String"] | ["Array"] | ["Hash"] | ["Regexp"]);
                let allowed = if m == "new" {
                    is_pure_ctor_target
                } else if is_self_class {
                    pure_names.contains(m)
                } else if is_known_pure_const || is_local_const {
                    PURE_METHODS.contains(&m) || data_fields.contains(m)
                } else {
                    false
                };
                if !allowed {
                    return false;
                }
            } else {
                let is_self_recv = recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef));
                let allowed = if is_self_recv {
                    pure_names.contains(m)
                } else {
                    (m != "new" && PURE_METHODS.contains(&m)) || data_fields.contains(m)
                };
                if !allowed {
                    return false;
                }
            }
        }
        _ => {}
    }
    let mut ok = true;
    e.node.for_each_child(&mut |c| {
        if ok && !expr_is_pure(c, class_name, pure_names, data_fields, data_consts, class_consts) {
            ok = false;
        }
    });
    ok
}

fn make_active_support_call(span: Span, method: &str, args: Vec<Expr>) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(
                span,
                ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] },
            )),
            method: Symbol::from(method),
            args,
            block: None,
            parenthesized: true,
        },
    )
}
