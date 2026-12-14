//! Ruby's semantics, construct by construct and position by position, on
//! each target: a table of small typed probes pasted into the blog's
//! `Article`, answered first by CRuby with ActiveSupport, then by the
//! emitted program. See `tests/support/differential_probes.rs` for the
//! table, the verdicts and the environment variables.
//!
//! Each target's ledger (`tests/differential_probes/<target>.ledger`) lists
//! every cell that does not answer as CRuby, with its kind; a run that
//! differs from it in either direction fails, and
//! `ROUNDHOUSE_PROBES_BLESS=1` rewrites it when the change is intended. The
//! target's `KNOWN` gives the reason for every family of cells that fails
//! silently (build, panic, wrong, unstable, varying).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/prerequisite.rs"]
mod prerequisite;
#[path = "support/differential_probes.rs"]
mod differential_probes;
#[path = "support/scratch.rs"]
mod scratch;

use std::time::{Duration, Instant};

use differential_probes::{Go, Known, Owner, Ruby, Ty, TypeScript, check, known};

const KNOWN_RUBY: &[Known] = &[
    // Time#to_fs (#2709).
    known(
        "s:Time.to_fs(i)#*",
        "a bare Time#to_fs is emitted as is (lower/time_current.rs: every target is said to answer to_s), \
         and the Ruby runtime has no Time#to_fs: NoMethodError",
    ),
    known(
        "s:Time.to_fs(:epoch)(i)#*",
        "to_fs with a format the app does not register is left in source shape (lower/time_current.rs, \
         decline), and the Ruby runtime has no Time#to_fs: NoMethodError, where Rails falls back to to_s",
    ),
    // View helpers called as a model can, through ActionController::Base.helpers, which the
    // emitted Ruby answers with runtime/ruby/action_view (#2712).
    known("s:h.image_tag(s)#*", "the runtime's image_tag closes the void <img> with `>`, Rails 8.1 with ` />`"),
    known("s:h.tag.span(s)#*", "the runtime's `tag` needs the tag name (`ActionView::ViewHelpers.tag`): no tag builder, ArgumentError"),
    known("s:h.concat(s)#*", "the runtime's concat raises outside a view's buffer, by design (`ActionView::ViewHelpers.concat`)"),
    known(
        "s:h.simple_format(s)#*",
        "the runtime's simple_format takes the wrapper tag as its second positional argument (`ActionView::ViewHelpers.simple_format`), \
         which only the view lowering passes: ArgumentError",
    ),
    known("s:h.render(s)#*", "the runtime's ActionView::ViewHelpers has no render (it is lowered in views and controllers): NoMethodError"),
    // The same three under `rescue`: the cell answers what the emitted Ruby raised where Rails answers HTML.
    known("s:h.render-rescued(s)#*", "ActionView::ViewHelpers has no render: the cell answers \"raised NoMethodError\""),
    known("s:h.concat-rescued(s)#*", "the runtime's concat raises outside a view's buffer: the cell answers \"raised RuntimeError\""),
    known(
        "s:h.simple_format-rescued(s)#*",
        "the runtime's simple_format wants the wrapper tag as its second argument: the cell answers \"raised ArgumentError\"",
    ),
];

const KNOWN_TYPESCRIPT: &[Known] = &[
    // What is not a String reaches text through JavaScript's own conversion:
    // a whole Float without its `.0`, nil as "null" or "undefined", an Array
    // as its join(","), a Hash as "[object Object]".
    known("s:any.to_s(f)#*", "Float#to_s is JavaScript's String(): no `.0`, no exponent form"),
    known("s:interp(f)#*", "a Float interpolates as JavaScript's String()"),
    known("f:*#interp", "a Float interpolates as JavaScript's String()"),
    known("f:*#to_s+", "Float#to_s is JavaScript's String()"),
    known("ni:*#interp", "nil interpolates as \"null\""),
    known("ns:*#interp", "nil interpolates as \"null\" or \"undefined\""),
    known("ns:s[0](s)#to_s+", "`\"\"[0]` is undefined, and its to_s \"undefined\""),
    known("ai:*#interp", "an Array interpolates as JavaScript's join(\",\"), not inspect"),
    known("as:*#interp", "an Array interpolates as JavaScript's join(\",\"), not inspect"),
    known("h:*#interp", "a Hash interpolates as \"[object Object]\""),
    known("h:*#to_s+", "Hash#to_s is \"[object Object]\""),
    known("s:interp(ni)#*", "nil interpolates as \"null\""),
    known("s:interp(ns)#*", "nil interpolates as \"null\""),
    known("s:interp(ai)#*", "an Array interpolates as JavaScript's join(\",\")"),
    known("s:interp(as)#*", "an Array interpolates as JavaScript's join(\",\")"),
    known("s:interp(h)#*", "a Hash interpolates as \"[object Object]\""),
    known("s:any.to_s(h)#*", "Hash#to_s is \"[object Object]\""),
    // Accepted, then called on a JavaScript value that has no such method.
    known("h:h.select(h)#*", "Hash#select is emitted as a.select(...): TypeError at run time"),
    known("h:h.reject(h)#*", "Hash#reject is emitted as a.reject(...): TypeError at run time"),
    known("h:h.transform_values(h)#*", "Hash#transform_values is emitted as a call: TypeError at run time"),
    known("h:h.except(h)#*", "Hash#except is emitted as a call: TypeError at run time"),
    known("h:h.slice(h)#*", "Hash#slice is emitted as a call: TypeError at run time"),
    known("ns:h.key(h,i)#*", "Hash#key is emitted as a.key(...): TypeError at run time"),
    known("s:format-d(i)#*", "Kernel#format is emitted as this.format(...): TypeError at run time"),
    known("s:format-f(f)#*", "Kernel#format is emitted as this.format(...): TypeError at run time"),
    known("s:s.squish(s)#*", "String#squish names ActiveSupport, which the module does not import"),
    known("s:s.titleize(s)#*", "String#titleize names ActiveSupport, which the module does not import"),
    known("s:s.truncate(s)#*", "String#truncate names ActiveSupport, which the module does not import"),
    // Answers that differ.
    known("i:s.to_i(s)#*", "String#to_i is Number(): NaN for \"a\", where Ruby answers 0 (and 12 for \"12abc\")"),
    known("s:s.strip(s)#*", "String#strip is JavaScript's trim(), which also removes a no-break space; Ruby's keeps it"),
    known("as:s.split(s)#*", "String#split with no argument splits on JavaScript's whitespace, which includes a no-break space"),
    known("as:s.split( )(s)#*", "String#split(\" \") splits on JavaScript's whitespace, which includes a no-break space"),
    known("ni:ai[i](ai,i)#*", "Array#[] with a negative index answers nil, not the element from the end"),
    known("b:h==h(h,h)#*", "Hash#== compares the two objects' identity, not their pairs"),
    // Cells for past fixes the table did not show before.
    known("s:s.camelize(s)#*", "String#camelize names ActiveSupport, which the module does not import"),
    known("s:s.camelcase(s)#*", "String#camelcase names ActiveSupport, which the module does not import"),
    known("s:s.classify(s)#*", "String#classify names ActiveSupport, which the module does not import"),
    known("s:s.dasherize(s)#*", "String#dasherize names ActiveSupport, which the module does not import"),
    known("s:s.titlecase(s)#*", "String#titlecase names ActiveSupport, which the module does not import"),
    known("s:s.deconstantize(s)#*", "String#deconstantize names ActiveSupport, which the module does not import"),
    known("s:s.foreign_key(s)#*", "String#foreign_key names ActiveSupport, which the module does not import"),
    known("ns:ns&.camelize(ns)#*", "String#camelize names ActiveSupport, which the module does not import"),
    known("sy:sy.presence_in(sy)#*", "Object#presence_in names ActiveSupport, which the module does not import"),
    known("ns:s.presence_in(s)#*", "Object#presence_in names ActiveSupport, which the module does not import"),
    known("b:(b?as:nil).dup.present?(b,as)#*", "Object#present? names ActiveSupport, which the module does not import"),
    known("b:(b?as:nil).clone.present?(b,as)#*", "Object#present? names ActiveSupport, which the module does not import"),
    known("ns:Date::MONTHNAMES[i](i)#*", "Date::MONTHNAMES is undefined in the module: indexing it throws a TypeError"),
    known("ns:Date::DAYNAMES[i](i)#*", "Date::DAYNAMES is undefined in the module: indexing it throws a TypeError"),
    known("ns:Date::ABBR_MONTHNAMES[i](i)#*", "Date::ABBR_MONTHNAMES is undefined in the module: indexing it throws a TypeError"),
    known("i:i+IO::SEEK_END(i)#*", "IO is not defined in the module: a ReferenceError"),
    known("i:i+Date::ITALY(i)#*", "Date::ITALY is not a number in the module: i + Date::ITALY is NaN"),
    known("b:f<Date::JULIAN(f)#*", "f < Date::JULIAN answers false on every value (Ruby's Date::JULIAN is Infinity)"),
    known("b:f>Date::GREGORIAN(f)#*", "f > Date::GREGORIAN answers false on every value (Ruby's Date::GREGORIAN is -Infinity)"),
    known("i:param-rebind-loop(i)#*", "a parameter assigned in the body is declared a second time: \"a0\" has already been declared"),
    // Keys the lowering rewrites, written as Campfire, Lobsters and Mastodon write them.
    known("s:as.to_sentence(as)#*", "Array#to_sentence names ActiveSupport, which the module does not import"),
    known("s:%w.index_by(s)#*", "Array#index_by names ActiveSupport, which the module does not import"),
    known("s:[].push.index_by(s,s)#*", "Array#index_by names ActiveSupport, which the module does not import"),
    known("s:s+s<<s(s,s)#*", "`a + b << c` is emitted as an assignment to `a + b`: esbuild's \"Invalid assignment target\""),
    known(
        "s:s<<s-shared(s,s)#*",
        "after `t << x`, another name for the same String still answers it without x; in a branch, \
         the locals of the sequence are not defined (\"fz_v is not defined\")",
    ),
    known("b:(Time|nil).present?(i,b)#*", "Time is not defined in the module: a ReferenceError"),
    known("s:Time.to_fs(i)#*", "Time is not defined in the module: a ReferenceError"),
    known("s:Time.to_fs(:db)(i)#*", "Time is not defined in the module: a ReferenceError"),
    known("s:Time.to_fs(:epoch)(i)#*", "Time is not defined in the module: a ReferenceError"),
    // A view helper called from a model.
    known("s:h.*(s)#*", "ActionController::Base.helpers is emitted as Base.helpers, which is not a function: a TypeError"),
    known("s:h.number_with_delimiter(i)#*", "ActionController::Base.helpers is emitted as Base.helpers, which is not a function: a TypeError"),
    known("s:h.link_to_if(b,s)#*", "ActionController::Base.helpers is emitted as Base.helpers, which is not a function: a TypeError"),
    known("b:h.content_for?(sy)#*", "ActionController::Base.helpers is emitted as Base.helpers, which is not a function: a TypeError"),
    // Syntax constructs the apps write.
    known("i:sym-hash-nested(i)#*", "a nested symbol-key Hash literal, in one position, does not parse: esbuild's \"Expected \\\";\\\" but found \\\":\\\"\""),
    known("ns:&.chain(ns)#*", "`a&.b&.c` reads a temporary the module does not declare: a ReferenceError (__safe_nav…)"),
    known("ai:&blk(ai)#*", "in a branch, the local that holds the lambda is not defined where `&fz_b` reads it: a ReferenceError"),
    known("s:defined?(i)#*", "defined? is emitted as this.is_defined, which the module does not have: a TypeError"),
    known("h:h[k]||=(h)#*", "in a branch, the locals of the sequence are not defined: a ReferenceError (fz_h)"),
    known("i:yield-self(i)#*", "block_given? does not see the block of the cell's own call: it recurses until \"Maximum call stack size exceeded\""),
    known("s:ERB::Util.h(s)#*", "ERB is not defined in the module: a ReferenceError"),
    known("s:c.controller_name(s)#*", "the controller instance has no controller_name method: a TypeError"),
    known("s:c.params(s)#*", "the controller instance has no tap method: a TypeError"),
    // Other keys the apps call.
    known("s:s.match(s)#*", "a missed match is null, and its to_s is \"null\", where Ruby's nil.to_s is \"\""),
    known("s:regexp.match(s)#*", "a missed match is null, and its to_s is \"null\", where Ruby's nil.to_s is \"\""),
    known("f:Time.to_f(i)#*", "Time is not defined in the module: a ReferenceError"),
    known("i:Time.to_i(i)#*", "Time is not defined in the module: a ReferenceError"),
    known("i:Time-Time(i,i)#*", "Time is not defined in the module: a ReferenceError"),
    known("b:Time>Time(i,i)#*", "Time is not defined in the module: a ReferenceError"),
    known("b:Time>=Time(i,i)#*", "Time is not defined in the module: a ReferenceError"),
    known("s:Time.strftime(i)#*", "Time is not defined in the module: a ReferenceError"),
    known("i:Time.month(i)#*", "Time is not defined in the module: a ReferenceError"),
    known("i:Time.day(i)#*", "Time is not defined in the module: a ReferenceError"),
    known("i:(Time|nil)-i(i,b)#*", "Time is not defined in the module: a ReferenceError"),
    known("b:(Time|nil)!=Time(i,b)#*", "Time is not defined in the module: a ReferenceError"),
    known("s:SHA256.hexdigest(s)#*", "Digest is not defined in the module: a ReferenceError"),
    known("s:SHA256.base64digest(s)#*", "Digest is not defined in the module: a ReferenceError"),
    known("s:MD5.hexdigest(s)#*", "Digest is not defined in the module: a ReferenceError"),
    known("s:URI.parse(s)#*", "URI is not defined in the module: a ReferenceError"),
    known("s:URI.join(s)#*", "URI is not defined in the module: a ReferenceError"),
    known("as:Array.new(i)#*", "Array.new(n, x) answers an Array that starts with n: JavaScript's Array(n, x) is the two elements [n, x]"),
    known("i:Hash.new(s)#*", "Hash is not defined in the module: a ReferenceError"),
    known("ni:{}.merge!.[](h)#*", "Hash#merge! is emitted as merge_bang, which the object does not have: a TypeError"),
    known("h:{}.merge!.slice(h)#*", "Hash#merge! is emitted as merge_bang, which the object does not have: a TypeError"),
    known("ai:{}.merge!.values(h)#*", "Hash#merge! is emitted as merge_bang, which the object does not have: a TypeError"),
    known("i:{}.merge!.each_value(h)#*", "the module does not parse there: esbuild's \"Unexpected \\\".\\\"\""),
];

/// Go does not build most of the table yet (a non-boolean condition, `if`
/// used as an expression, a Ruby method called on a Go value, an empty
/// literal or nil passed to a typed parameter); its ledger names each cell
/// and its kind. One reason for all of it until the families are opened as
/// issues: the ledger, not this list, is what holds Go to its state.
const KNOWN_GO: &[Known] = &[known("*", "Go's ledger: most constructs do not build yet; see the cell's kind there")];

/// A two-key Hash literal, where its order shows: a Go map iterates its keys
/// in an order that changes from run to run, where Ruby keeps insertion order.
/// Only a wrong or unstable answer is accepted there, not a build or a panic.
const VARYING_GO: &[&str] = &[
    "h:{a,b}(i,i)#tail",
    "h:{a,b}(i,i)#local",
    "h:{a,b}(i,i)#if-else",
    "h:{a,b}(i,i)#or",
    "h:{a,b}(i,i)#return-if",
    // `{ "b" => 0, "a" => -2 }`, the Hash values' two-key literal, as a value and as an argument.
    "h:lit[2]()#tail",
    "h:id(lit[2])()#tail",
];

#[test]
fn probes_answer_as_cruby_on_ruby() {
    check(&Ruby, KNOWN_RUBY, &[]);
}

#[test]
#[ignore = "requires Node.js; runs the emitted TypeScript"]
fn probes_answer_as_cruby_on_typescript() {
    check(&TypeScript, KNOWN_TYPESCRIPT, &[]);
}

#[test]
#[ignore = "requires Go; builds an emitted app"]
fn probes_answer_as_cruby_on_go() {
    check(&Go, KNOWN_GO, VARYING_GO);
}

/// View helpers the apps call, written in an ERB view of the blog and served
/// by the emitted Ruby, against what ActionView 8.1.4 writes under
/// `load_defaults 8.1` (`differential_probes::VIEW_PRODUCTIONS`).
const KNOWN_RUBY_VIEW: &[Known] = &[
    known(
        "html:button_to(s)#*",
        "the lowered button_to writes <form action method class> (button_to_wrapper_markup) where Rails 8.1 writes \
         <form class method action>, and the token's hidden <input> (the runtime's csrf_token_hidden_input_for) closes \
         with `>`, Rails with ` />`",
    ),
    known("html:button_to-do(s)#*", "the lowered button_to writes the same form with a block (see html:button_to)"),
    known(
        "html:button_to(url)(s)#*",
        "button_to with a computed label and a URL computed as a String stays a call (a literal URL, or an inert label, \
         is lowered), and the emitted view module has no button_to: NoMethodError",
    ),
    known(
        "html:concat(s)#*",
        "concat inside a capture block raises in the emitted view (\"concat outside capture\"): its views write through io<<",
    ),
    known(
        "html:form_with(s)#*",
        "the lowered form_with writes the token's hidden <input> through the runtime's csrf_token_hidden_input_for, \
         closed with `>`, Rails 8.1 with ` />`",
    ),
    known(
        "html:form_with{}(s)#*",
        "form_with with a brace block (the do-block form is lowered): the block's parameter is not bound in the emitted view \
         (\"undefined local variable or method 'f'\")",
    ),
    known("html:tag(s)#*", "tag(name, options) in a view is left as a call, and the emitted view module has no tag: NoMethodError"),
    known("html:image_tag(s)#*", "the runtime's image_tag closes the void <img> with `>`, Rails 8.1 with ` />` (as s:h.image_tag above)"),
];

#[test]
fn view_probes_answer_as_actionview_on_ruby() {
    differential_probes::check_views(KNOWN_RUBY_VIEW);
}

#[test]
fn a_view_page_is_read_back_into_its_fragments_with_only_the_tokens_hidden() {
    use differential_probes::{mask_tokens, view_fragments};
    let page = "<!--fz 0--><i>a</i><!--/fz-->\n<!--fz 1-->x\ny<!--/fz-->\n<!--fz 3-->lost<!--/fz-->\n";
    assert_eq!(view_fragments(page), vec!["<i>a</i>", "x\ny"], "in order, up to the first one missing");
    assert_eq!(view_fragments("<p>no markers</p>"), Vec::<String>::new());
    let form = r#"<form action="/b"><input type="hidden" name="authenticity_token" value="a1/b+=" autocomplete="off" /><input value="v" name="q" /></form>"#;
    assert_eq!(
        mask_tokens(form),
        r#"<form action="/b"><input type="hidden" name="authenticity_token" value="TOKEN" autocomplete="off" /><input value="v" name="q" /></form>"#
    );
    let meta = r#"<meta name="csrf-param" content="authenticity_token" /><meta name="csrf-token" content="Zz9" />"#;
    assert_eq!(
        mask_tokens(meta),
        r#"<meta name="csrf-param" content="authenticity_token" /><meta name="csrf-token" content="TOKEN" />"#
    );
    assert_eq!(mask_tokens("<b title=\"x\">value=\"1\"</b>"), "<b title=\"x\">value=\"1\"</b>", "only a token's own tag");
    assert_eq!(
        mask_tokens(r#"<input data-value="d" name="authenticity_token" value="t" />"#),
        r#"<input data-value="d" name="authenticity_token" value="TOKEN" />"#,
        "the token's own attribute, not one that ends like it"
    );
    for kept in [r#"<meta name="csrf-token" content="" />"#, r#"<input type="hidden" name="q" value="v" />"#] {
        assert_eq!(mask_tokens(kept), kept, "an empty token, or a hidden input that is no token, stays as it is");
    }
    use differential_probes::view_page;
    let exact = "<!--fz 0-->a<!--/fz-->\n<!--fz 1-->b<!--/fz-->\n";
    assert_eq!(view_page(exact), vec!["a", "b"]);
    for page in ["x<!--fz 0-->a<!--/fz-->\n", "<!--fz 0-->a<!--/fz-->\n<!--fz 0-->a<!--/fz-->\n", "<!--fz 0-->a<!--/fz-->"] {
        assert_eq!(view_page(page), vec![page], "a page that is not exactly its fragments is one answer: {page:?}");
    }
}

/// The view run's own paths, on cells made to take them: a refused cell, a
/// cell that stops the program, a cell ActionView raises on for some values
/// (those leave its template), one it raises on for every value (the cell
/// leaves the run), and one that answers.
#[test]
fn the_view_run_settles_a_refused_a_stopping_and_a_dropped_value_cell() {
    use differential_probes::{Expected, VIEW_POSITIONS, actionview, settle_views, view_cells, view_controls};
    // `refused`: a String method Rails answers and the emit does not know today ("no known
    // method `crypt` on String"); once it does, this test asks for another.
    let cells = view_cells(
        &[
            ("refused", "-", r#"a0.crypt("ab")"#),
            ("stops", "-", "exit!(3)"),
            ("integer", "-", "Integer(a0).to_s"),
            ("never", "-", r#"Integer(a0 + "x").to_s"#),
            ("echo", "-", r#"a0 + "!""#),
        ],
        &VIEW_POSITIONS[..1],
        2_500_000,
    );
    // ActionView renders in the oracle's own process, which `exit!` would end: that cell's
    // answer is written here, and only the others go to the oracle.
    let (stops, others): (Vec<_>, Vec<_>) = cells.into_iter().partition(|p| p.cell.starts_with("html:stops("));
    let Some(mut expected) = actionview(&[others.clone(), view_controls()].concat()) else { return };
    expected.insert(stops[0].id, Expected { tuples: vec![vec![r#""0""#.to_string()]], answers: vec!["0".to_string()] });
    let Some(outcome) = settle_views(others.into_iter().chain(stops).collect(), expected) else { return };
    let cell = |name: &str| outcome.probes.iter().find(|p| p.cell.starts_with(&format!("html:{name}("))).expect(name);
    let kind = |name: &str| outcome.verdicts[&cell(name).id].kind();
    assert_eq!(kind("refused"), "refused", "{:?}", outcome.verdicts[&cell("refused").id]);
    assert_eq!(kind("stops"), "panic", "{:?}", outcome.verdicts[&cell("stops").id]);
    assert_eq!(outcome.expected[&cell("integer").id].tuples, vec![vec![r#""0""#.to_string()]], "ActionView keeps \"0\" alone");
    assert_eq!(kind("integer"), "ok", "{:?}", outcome.verdicts[&cell("integer").id]);
    assert_eq!(kind("echo"), "ok", "{:?}", outcome.verdicts[&cell("echo").id]);
    assert_eq!(outcome.dropped, vec!["html:never(s)#tag".to_string()], "ActionView raises on every value");
    assert!(!outcome.probes.iter().any(|p| p.cell == "html:never(s)#tag"), "a dropped cell is not run");
}

#[test]
fn a_pattern_star_matches_any_run_and_nothing_else_is_special() {
    use differential_probes::glob;
    assert!(glob("f:*", "f:f+f(f,f)#tail"));
    assert!(glob("ni:ai[i](ai,i)#*", "ni:ai[i](ai,i)#tail"));
    assert!(!glob("ni:ai[i](ai,i)#*", "ni:ai.first(ai)#tail"));
    assert!(glob("*#interp", "b:s.empty?(s)#interp"));
    assert!(!glob("i:i+i(i,i)#tail", "i:i+i(i,i)#local"));
    assert!(glob("a*b*c", "aXbYc") && !glob("a*b*c", "aXcYb") && !glob("ab*ba", "aba"));
}

#[test]
fn every_parameter_of_every_cell_takes_every_edge_value() {
    for probe in differential_probes::matrix() {
        for (k, (name, ty)) in probe.params.iter().enumerate() {
            let values = ty.values();
            for v in values {
                assert!(
                    probe.tuples.iter().any(|t| t[k] == *v),
                    "{}: parameter {name} is never {v}",
                    probe.cell
                );
            }
        }
    }
}

#[test]
fn an_error_belongs_to_the_probe_it_names() {
    use differential_probes::{owner_in_text, owner_named};
    assert_eq!(owner_in_text("differential_probes_test.go:9: undefined: Article_fz_run_12"), Some(Owner::Probe(12)));
    assert_eq!(
        owner_in_text("cannot use Article_fz_enc_s(Article_fz_7(a0)) (value of type string)"),
        Some(Owner::Probe(7))
    );
    assert_eq!(owner_in_text("Article_fz_enc_ai: v.each is not a function"), Some(Owner::Encoder(Ty::AI)));
    assert_eq!(owner_named("Article_fz_run_3"), Some(Owner::Probe(3)));
    assert_eq!(owner_named("TestDifferentialProbes"), None);
}

#[cfg(unix)]
#[test]
fn a_run_past_its_limit_is_killed_with_its_children() {
    // The children keep the output pipes open: without the process group,
    // the run would wait for them (bounded at 10 s) after its own kill.
    let mut command = std::process::Command::new("sh");
    command.args(["-c", "sleep 600 & sleep 600 & wait"]);
    let start = Instant::now();
    let ran = differential_probes::run_within(command, differential_probes::Limit::Total(Duration::from_secs(1)))
        .expect("sh is on PATH");
    assert!(ran.timed_out, "the limit did not stop the run");
    assert!(start.elapsed() < Duration::from_secs(5), "the children outlived the kill: {:?}", start.elapsed());
}

#[cfg(unix)]
#[test]
fn an_idle_limit_spares_a_run_that_keeps_answering_and_stops_one_that_goes_quiet() {
    use differential_probes::{Limit, run_within};
    let idle = Limit::Idle(Duration::from_secs(1));
    // 4 s in all, a line every 0.2 s; the quiet run must stop before 3 s. A limit on the
    // total time would have to be above 4 s and below 3 s at once.
    let mut answering = std::process::Command::new("sh");
    answering.args(["-c", "i=0; while [ $i -lt 20 ]; do echo $i; i=$((i + 1)); sleep 0.2; done"]);
    let ran = run_within(answering, idle).expect("sh is on PATH");
    assert!(!ran.timed_out && ran.success, "a run that answers every 0.2 s was cut at a 1 s idle limit");
    let mut quiet = std::process::Command::new("sh");
    quiet.args(["-c", "echo loaded; sleep 8"]);
    let start = Instant::now();
    let ran = run_within(quiet, idle).expect("sh is on PATH");
    assert!(ran.timed_out, "a run silent past the idle limit was not stopped");
    assert!(start.elapsed() < Duration::from_secs(3), "stopped only after {:?}", start.elapsed());
    assert_eq!(ran.stdout, "loaded\n");
}

#[test]
fn a_run_differs_from_its_ledger_in_kind_tuples_and_lines() {
    use differential_probes::ledger_differences;
    use std::collections::{BTreeMap, BTreeSet};
    let ledger = "# a header line\nwrong\ta\t(\"\") | (\"x\")\nrefused\tb\n";
    let ran: BTreeSet<&str> = ["a", "b", "c"].into_iter().collect();
    let none = |_: &str, _: &str| String::new();
    let actual = |cells: &[(&str, &'static str, &str)]| -> BTreeMap<String, (&'static str, String)> {
        cells.iter().map(|(c, k, d)| (c.to_string(), (*k, d.to_string()))).collect()
    };
    let same = actual(&[("a", "wrong", "(\"\") | (\"x\")"), ("b", "refused", "")]);
    let diff = |run: &BTreeMap<String, (&str, String)>, text: &str, filtered: bool| {
        ledger_differences(run, text, &ran, filtered, &none)
    };
    assert_eq!(diff(&same, ledger, false), Vec::<String>::new(), "a run that matches its ledger");
    let one = |run: &BTreeMap<String, (&str, String)>, text: &str, filtered: bool, what: &str| {
        let found = diff(run, text, filtered);
        assert_eq!(found.len(), 1, "{what}: {found:?}");
        found[0].clone()
    };
    let tuples = one(&actual(&[("a", "wrong", "(\"\")"), ("b", "refused", "")]), ledger, false, "other tuples");
    assert!(tuples.starts_with("wrong on (\"\") | (\"x\") -> wrong on (\"\"): a"), "{tuples}");
    let kind = one(&actual(&[("a", "wrong", "(\"\") | (\"x\")"), ("b", "build", "")]), ledger, false, "another kind");
    assert!(kind.starts_with("refused -> build: b"), "{kind}");
    let fixed = one(&actual(&[("a", "wrong", "(\"\") | (\"x\")")]), ledger, false, "a cell now ok");
    assert_eq!(fixed, "refused -> ok: b");
    let new = one(
        &actual(&[("a", "wrong", "(\"\") | (\"x\")"), ("b", "refused", ""), ("c", "panic", "")]),
        ledger,
        false,
        "a cell newly failing",
    );
    assert!(new.starts_with("ok -> panic: c"), "{new}");
    let gone = format!("{ledger}build\tz\n");
    assert!(one(&same, &gone, false, "a line for no cell").starts_with("a ledger line for no cell"));
    assert_eq!(diff(&same, &gone, true), Vec::<String>::new(), "a filtered run leaves the other lines alone");
    let own = one(&actual(&[("a", "wrong", "(\"\") | (\"x\")")]), &gone, true, "a filtered run, its own cells");
    assert_eq!(own, "refused -> ok: b");
    let twice = format!("{ledger}refused\tb\n");
    assert_eq!(one(&same, &twice, false, "a cell twice"), "a cell twice in the ledger: b");
    let tabless = format!("{ledger}refused b\n");
    assert!(one(&same, &tabless, false, "no tab").starts_with("a ledger line without a tab"));
}

#[test]
fn pruning_takes_a_go_function_out_whole_and_nothing_else() {
    use differential_probes::without_go_functions;
    let src = "package v2\n\nfunc Article_fz_1(a0 interface{}, a1 int64) int64 {\n\ts := \"}{\" + `{\n` + string('}')\n\tq := \"\\\"{\"\n\tif q == \"\\\\\" || q[0] == '\\'' {\n\t}\n\t// }\n\t/* { */\n\tf := func() interface{} {\n\treturn 1\n}()\n\t_ = f\n\treturn a1\n}\n\nfunc Article_fz_run_1() []string { return []string{\"}\"} }\nfunc Article_fz_2(a0 int64) int64 {\n\treturn a0\n}\n";
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        without_go_functions(src, &names(&["Article_fz_1", "Article_fz_run_1"])).as_deref(),
        Some("package v2\n\n\nfunc Article_fz_2(a0 int64) int64 {\n\treturn a0\n}\n")
    );
    assert_eq!(
        without_go_functions(src, &names(&["Article_fz_2"])).as_deref(),
        Some(&src[..src.find("func Article_fz_2").unwrap()])
    );
    assert_eq!(without_go_functions(src, &names(&["Article_fz_9"])).as_deref(), Some(src), "nothing to take out");
    let unclosed = "func Article_fz_1() {\n\tx := \"{\"\n";
    assert_eq!(without_go_functions(unclosed, &names(&["Article_fz_1"])), None, "unclosed");
    let imports = "package v2\n\nimport (\n\t\"fmt\"\n\t\"slices\"\n)\n";
    let at = |n: usize| std::collections::BTreeSet::from([n]);
    assert_eq!(
        differential_probes::without_import_lines(imports, &at(5)).as_deref(),
        Some("package v2\n\nimport (\n\t\"fmt\"\n)\n")
    );
    assert_eq!(differential_probes::without_import_lines(imports, &at(3)), None, "not an import spec");
}

#[test]
fn pruning_takes_a_typescript_member_out_whole_and_nothing_else() {
    use differential_probes::without_typescript_members;
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<std::collections::BTreeSet<_>>();
    // A regular expression with an unbalanced brace, template literals and strings holding braces,
    // a nested block closing at four spaces: none of them ends the member; `  }` does.
    let src = "export class Article extends ApplicationRecord {\n  static fz_enc_s(v: string): string {\n    return \"s:\" + v;\n  }\n  static fz_1(a0: string): string {\n    if (/^\\d+{/.test(a0)) {\n      return `${a0}}`;\n    }\n    return \"{\" + '}';\n  }\n  static fz_run_1(): string[] { return [\"}\"]; }\n  static fz_2(a0: string): string {\n    return a0;\n  }\n}\n";
    assert_eq!(
        without_typescript_members(src, &names(&["fz_1", "fz_run_1"])).as_deref(),
        Some("export class Article extends ApplicationRecord {\n  static fz_enc_s(v: string): string {\n    return \"s:\" + v;\n  }\n  static fz_2(a0: string): string {\n    return a0;\n  }\n}\n")
    );
    assert_eq!(
        without_typescript_members(src, &names(&["fz_2"])).as_deref(),
        Some(src.replace("  static fz_2(a0: string): string {\n    return a0;\n  }\n", "").as_str())
    );
    assert_eq!(without_typescript_members(src, &names(&["fz_9"])).as_deref(), Some(src), "nothing to take out");
    let unclosed = "export class Article {\n  static fz_1(): string {\n    return \"\";\n}\n";
    assert_eq!(without_typescript_members(unclosed, &names(&["fz_1"])), None, "unclosed");
}

/// A take-out that takes another cell need not show in a run: on the table of
/// 2026-12-13 the TypeScript run passed with one, the round falling back on an
/// emit without the cells.
#[test]
fn the_typescript_take_out_removes_the_cell_named_and_its_runner_and_no_other() {
    use differential_probes::typescript_take_out;
    let dir = scratch::dir("differential-probes-take-out");
    std::fs::create_dir_all(dir.join("app/models")).expect("mkdir");
    let cell = |id: u32| {
        format!("  static fz_{id}(a0: string): string {{\n    return a0;\n  }}\n  static fz_run_{id}(): string[] {{\n    return [Article.fz_{id}(\"a\")];\n  }}\n")
    };
    let model = |ids: &[u32]| format!("export class Article {{\n{}}}\n", ids.iter().map(|&id| cell(id)).collect::<String>());
    std::fs::write(dir.join("app/models/article.ts"), model(&[1, 2, 3])).expect("write the model");
    let taken = typescript_take_out(&dir, &std::collections::BTreeSet::from([2]));
    let left = std::fs::read_to_string(dir.join("app/models/article.ts")).expect("read the model");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(taken, "the model was not read as expected");
    assert_eq!(left, model(&[1, 3]));
}
