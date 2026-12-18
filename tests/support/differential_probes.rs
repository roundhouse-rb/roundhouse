//! Differential probes: the emitted program answers as Ruby does, cell by cell.
//!
//! `AGENTS.md` does not permit a target to silently approximate a construct
//! `check` accepts. The fixture lanes see the constructs their apps happen
//! to use; this harness sees every construct of a table, in every position,
//! on edge values. The table is the cross product of `PRODUCTIONS` (one Ruby
//! expression each, over typed parameters: the Ruby that Rails code is
//! written in) and `CONTEXTS` (where the value is used: returned, kept in a
//! local, tested by `if`, interpolated, defaulted by `||`, memoized, mapped
//! in a block). A cell such as `ni:ai.first(ai)#interp` is the production
//! `ai.first` over an `Array[Integer]` parameter, its `Integer?` value
//! interpolated into a String.
//!
//! Each cell becomes one class method of the blog's `Article`, typed by
//! `sig/differential_probes.rbs` (a model's class-method parameters take no
//! type from their callers), and is called on literal edge values: `0`,
//! `""`, `nil`, `false`, `[]`, `-2.5`, `1.0e20`. CRuby with ActiveSupport
//! answers first (`differential_probes_oracle.rb`, through
//! `rails_oracle.rb`); a call that raises there, or answers outside the
//! declared type, is dropped. Every answer is encoded to a String by encoder
//! methods that are themselves part of the probe, so the target's answer and
//! CRuby's compare as strings.
//!
//! A cell ends as one of:
//! - `Refused`: analysis or emit reports an error inside the cell. The
//!   honest boundary; the cell leaves the app and the app is emitted again.
//! - `Build`: the emit is clean, and the emitted program does not build where
//!   the cell's code is (Go: compile; Ruby and TypeScript: load — `tsx` does
//!   not type-check). Leaves, and again.
//! - `Panic`: it builds, and the call raises.
//! - `Wrong`: it runs, and answers otherwise than CRuby on some tuples.
//! - `Unstable`: runs of the same program answer differently.
//! - `Ok`.
//!
//! `check` compares every cell that is not ok with the target's ledger
//! (`tests/differential_probes/<target>.ledger`): its kind, and for `wrong`
//! the tuples it answers wrong on. Any difference fails, in either direction;
//! `ROUNDHOUSE_PROBES_BLESS=1` rewrites the ledger. The target's `KNOWN`
//! gives each silent family its reason.
//!
//! The view probes (`check_views`, `VIEW_PRODUCTIONS`) are a table of their
//! own: a view helper the apps call, in a position of an ERB view of the blog
//! (`VIEW_POSITIONS`), on the String edge values; the emitted Ruby serves each
//! cell's page in process, and ActionView 8.1.4 under `load_defaults 8.1`
//! answers first (`differential_probes_view_oracle.rb`). Ledger `ruby-view`.
//!
//! Environment: `ROUNDHOUSE_PROBES=<substring>[ | <substring>...]` keeps the cells whose name
//! contains it; `ROUNDHOUSE_PROBES_REPORT=<file>` writes every cell as JSON;
//! `ROUNDHOUSE_PROBES_BLESS=1` rewrites the ledger; `ROUNDHOUSE_PROBES_TIMEOUT`
//! (900 s, a build or install), `ROUNDHOUSE_PROBES_IDLE` (120 s between two
//! lines of a run) and `ROUNDHOUSE_PROBES_ATTEMPTS` (400 emits) bound a run;
//! `ROUNDHOUSE_PROBES_TIMES=1` prints the wall time of each phase;
//! `ROUNDHOUSE_PROBES_PRUNE=0` makes Go and TypeScript emit again after each build failure
//! instead of taking the failing functions out of the emitted source.
//!
//! Each child runs in a process group of its own, so that a limit kills its
//! whole tree; a Ctrl-C at the terminal therefore stops the test but not a
//! child running at that moment, which then runs until it ends by itself.
#![allow(dead_code)]

#[path = "scratch.rs"]
mod scratch;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use roundhouse::project::BuildTarget;
use serde_json::{Value, json};

use super::emit_and_run;
use super::prerequisite;

/// Wall time per phase of a run (count, total), in the order first seen:
/// what `ROUNDHOUSE_PROBES_TIMES=1` prints.
static TIMES: Mutex<Vec<(&'static str, u32, Duration)>> = Mutex::new(Vec::new());

fn timed<T>(phase: &'static str, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let out = f();
    let spent = start.elapsed();
    let mut times = TIMES.lock().unwrap();
    match times.iter_mut().find(|(p, _, _)| *p == phase) {
        Some(entry) => {
            entry.1 += 1;
            entry.2 += spent;
        }
        None => times.push((phase, 1, spent)),
    }
    out
}

/// One line per emit (cells in, what came out), for `ROUNDHOUSE_PROBES_TIMES=1`.
static ATTEMPTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn times_on() -> bool {
    std::env::var("ROUNDHOUSE_PROBES_TIMES").is_ok_and(|v| !v.is_empty())
}

/// The phases' times, one line each, after `total`; then each emit.
fn print_times(target: &str, total: Duration) {
    if times_on() {
        let mut out = format!("differential probes, {target}: {:.1} s in all\n", total.as_secs_f64());
        for (phase, count, spent) in TIMES.lock().unwrap().iter() {
            let _ = writeln!(out, "  {phase:<16} {count:>4} × {:>8.1} s", spent.as_secs_f64());
        }
        for (k, line) in ATTEMPTS.lock().unwrap().iter().enumerate() {
            let _ = writeln!(out, "  emit {:>3}: {line}", k + 1);
        }
        eprint!("{out}");
    }
}

/// The types Rails code is written in, as the probes declare them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ty {
    I,
    F,
    S,
    B,
    NI,
    NS,
    AI,
    AS,
    H,
    SY,
}

impl Ty {
    pub const ALL: [Ty; 10] = [Ty::I, Ty::S, Ty::B, Ty::NI, Ty::NS, Ty::F, Ty::AI, Ty::AS, Ty::H, Ty::SY];

    pub fn code(self) -> &'static str {
        match self {
            Ty::I => "i",
            Ty::F => "f",
            Ty::S => "s",
            Ty::B => "b",
            Ty::NI => "ni",
            Ty::NS => "ns",
            Ty::AI => "ai",
            Ty::AS => "as",
            Ty::H => "h",
            Ty::SY => "sy",
        }
    }

    pub fn from_code(code: &str) -> Ty {
        Ty::try_from_code(code).unwrap_or_else(|| panic!("no type {code:?}"))
    }

    pub fn try_from_code(code: &str) -> Option<Ty> {
        Ty::ALL.into_iter().find(|t| t.code() == code)
    }

    fn rbs(self) -> &'static str {
        match self {
            Ty::I => "Integer",
            Ty::F => "Float",
            Ty::S => "String",
            Ty::B => "bool",
            Ty::NI => "Integer?",
            Ty::NS => "String?",
            Ty::AI => "Array[Integer]",
            Ty::AS => "Array[String]",
            Ty::H => "Hash[String, Integer]",
            Ty::SY => "Symbol",
        }
    }

    /// The values a parameter of this type is called with: the edges first.
    pub fn values(self) -> &'static [&'static str] {
        match self {
            Ty::I => &["0", "1", "-1", "7", "-7", "2", "10"],
            Ty::F => &["0.0", "1.5", "-2.5", "2.5", "3.0", "0.1", "1.0e20"],
            // `"  "` and a no-break space: blank to Rails (`[[:space:]]`), not to `strip`/`empty?`.
            Ty::S => &[r#""""#, r#""a""#, r#""0""#, r#"" x ""#, r#""aB""#, r#""a,b""#, r#""12abc""#, r#""  ""#, r#"" ""#],
            Ty::B => &["true", "false"],
            Ty::NI => &["nil", "0", "5", "-3"],
            Ty::NS => &["nil", r#""""#, r#""q""#, r#""0""#, r#""  ""#],
            Ty::AI => &["[]", "[3, -7, 10, 2]", "[0]", "[1, 1, 2]", "[10, 9, -1]"],
            Ty::AS => &["[]", r#"["b", "a", "b"]"#, r#"[""]"#, r#"["x y", "Z"]"#],
            Ty::H => &["{}", r#"{ "a" => 1 }"#, r#"{ "b" => 0, "a" => -2 }"#],
            Ty::SY => &[":a", ":b", ":c"],
        }
    }

    /// A second literal of this type, for a context that needs one.
    fn alt(self) -> &'static str {
        match self {
            Ty::I => "7",
            Ty::F => "1.25",
            Ty::S => r#""z""#,
            Ty::B => "true",
            Ty::NI | Ty::NS => "nil",
            Ty::AI => "[1]",
            Ty::AS => r#"["z"]"#,
            Ty::H => r#"{ "z" => 1 }"#,
            Ty::SY => ":z",
        }
    }

    /// `Integer` for `Integer?`, `String` for `String?`; itself otherwise.
    fn non_nil(self) -> Ty {
        match self {
            Ty::NI => Ty::I,
            Ty::NS => Ty::S,
            t => t,
        }
    }

    /// The nilable form, for the types that have one here.
    fn nilable(self) -> Option<Ty> {
        match self {
            Ty::I | Ty::NI => Some(Ty::NI),
            Ty::S | Ty::NS => Some(Ty::NS),
            _ => None,
        }
    }

    fn encoder(self) -> String {
        format!("fz_enc_{}", self.code())
    }
}

/// (name, result type, template, argument types). `{1}`..`{3}` are the
/// arguments, in order; `any` is an argument of every type in turn (a
/// condition, an interpolation, a `!`), one cell per type.
pub const PRODUCTIONS: &[(&str, &str, &str, &str)] = &[
    // Integer
    ("i+i", "i", "({1} + {2})", "i i"),
    ("i-i", "i", "({1} - {2})", "i i"),
    ("i_mul_i", "i", "({1} * {2})", "i i"),
    ("i/2", "i", "({1} / 2)", "i"),
    ("i/-3", "i", "({1} / -3)", "i"),
    ("i%3", "i", "({1} % 3)", "i"),
    ("i%-2", "i", "({1} % -2)", "i"),
    ("i_pow_2", "i", "({1} ** 2)", "i"),
    ("i<=>i", "i", "({1} <=> {2})", "i i"),
    ("s<=>s", "i", "({1} <=> {2})", "s s"),
    ("s.length", "i", "{1}.length", "s"),
    ("b?i:i", "i", "({1} ? {2} : {3})", "b i i"),
    ("ni||i", "i", "({1} || {2})", "ni i"),
    ("ni.to_i", "i", "{1}.to_i", "ni"),
    ("i.abs", "i", "{1}.abs", "i"),
    ("any?i:i", "i", "({1} ? {2} : {3})", "any i i"),
    ("[i,i].max", "i", "[{1}, {2}].max", "i i"),
    ("s.to_i", "i", "{1}.to_i", "s"),
    ("f.round", "i", "{1}.round", "f"),
    ("f.floor", "i", "{1}.floor", "f"),
    ("f.ceil", "i", "{1}.ceil", "f"),
    ("f.to_i", "i", "{1}.to_i", "f"),
    ("ai.sum", "i", "{1}.sum", "ai"),
    ("ai.length", "i", "{1}.length", "ai"),
    ("ai.count{}", "i", "{1}.count { |x| x > 0 }", "ai"),
    ("ai.sum{}", "i", "{1}.sum { |x| x * 2 }", "ai"),
    ("ai.reduce", "i", "{1}.reduce(0) { |acc, x| acc + x }", "ai"),
    ("h.size", "i", "{1}.size", "h"),
    ("h.fetch", "i", r#"{1}.fetch("a", {2})"#, "h i"),
    ("case-i", "i", "(case {1} when 0 then 1 when 1, 7 then 2 when 2..5 then 3 else 4 end)", "i"),
    ("case-s", "i", r#"(case {1} when "" then 1 when "a", "0" then 2 else 3 end)"#, "s"),
    ("s.count", "i", r#"{1}.count("a")"#, "s"),
    // Float
    ("f+f", "f", "({1} + {2})", "f f"),
    ("f_mul_f", "f", "({1} * {2})", "f f"),
    ("f-f", "f", "({1} - {2})", "f f"),
    ("f/2.0", "f", "({1} / 2.0)", "f"),
    ("i.to_f", "f", "{1}.to_f", "i"),
    ("i/2.0", "f", "({1} / 2.0)", "i"),
    ("f.abs", "f", "{1}.abs", "f"),
    ("f.round(1)", "f", "{1}.round(1)", "f"),
    ("s.to_f", "f", "{1}.to_f", "s"),
    ("b?f:f", "f", "({1} ? {2} : {3})", "b f f"),
    ("i+f", "f", "({1} + {2})", "i f"),
    // String
    ("s+s", "s", "({1} + {2})", "s s"),
    ("i.to_s", "s", "{1}.to_s", "i"),
    ("s.upcase", "s", "{1}.upcase", "s"),
    ("s.strip", "s", "{1}.strip", "s"),
    ("b?s:s", "s", "({1} ? {2} : {3})", "b s s"),
    ("ns||s", "s", "({1} || {2})", "ns s"),
    ("ns.to_s", "s", "{1}.to_s", "ns"),
    ("any?s:s", "s", "({1} ? {2} : {3})", "any s s"),
    ("s.capitalize", "s", "{1}.capitalize", "s"),
    ("interp", "s", r##""<#{{1}}>""##, "any"),
    ("any.to_s", "s", "{1}.to_s", "any"),
    ("ai.join", "s", r#"{1}.join(",")"#, "ai"),
    ("as.join", "s", r#"{1}.join(" ")"#, "as"),
    ("s_times_2", "s", "({1} * 2)", "s"),
    ("s.sub", "s", r#"{1}.sub("a", "b")"#, "s"),
    ("s.gsub", "s", r#"{1}.gsub("a", "-")"#, "s"),
    ("s.downcase", "s", "{1}.downcase", "s"),
    ("s.reverse", "s", "{1}.reverse", "s"),
    ("s.rjust", "s", r#"{1}.rjust(3, "0")"#, "s"),
    ("format-d", "s", r#"format("%03d", {1})"#, "i"),
    ("format-f", "s", r#"format("%.2f", {1})"#, "f"),
    ("s.squish", "s", "{1}.squish", "s"),
    ("s.titleize", "s", "{1}.titleize", "s"),
    ("s.truncate", "s", "{1}.truncate(4)", "s"),
    ("s[0,2]", "s", "{1}[0, 2]", "s"),
    ("case-sy", "s", r#"(case {1} when :a then "A" when :b, :c then "BC" else "Z" end)"#, "sy"),
    // true/false
    ("!any", "b", "!{1}", "any"),
    ("!!any", "b", "!!{1}", "any"),
    ("b&&b", "b", "({1} && {2})", "b b"),
    ("b||b", "b", "({1} || {2})", "b b"),
    ("i==i", "b", "({1} == {2})", "i i"),
    ("i<i", "b", "({1} < {2})", "i i"),
    ("s==s", "b", "({1} == {2})", "s s"),
    ("s!=s", "b", "({1} != {2})", "s s"),
    ("s.empty?", "b", "{1}.empty?", "s"),
    ("i.zero?", "b", "{1}.zero?", "i"),
    ("ni.nil?", "b", "{1}.nil?", "ni"),
    ("ns.nil?", "b", "{1}.nil?", "ns"),
    ("any.present?", "b", "{1}.present?", "any"),
    ("any.blank?", "b", "{1}.blank?", "any"),
    ("any?true:false", "b", "({1} ? true : false)", "any"),
    ("s.include?", "b", "{1}.include?({2})", "s s"),
    ("i.even?", "b", "{1}.even?", "i"),
    ("ai.include?", "b", "{1}.include?({2})", "ai i"),
    ("ai.empty?", "b", "{1}.empty?", "ai"),
    ("ai.any?", "b", "{1}.any?", "ai"),
    ("ai.any?{}", "b", "{1}.any? { |x| x > {2} }", "ai i"),
    ("ai.all?{}", "b", "{1}.all? { |x| x > {2} }", "ai i"),
    ("h.key?", "b", r#"{1}.key?("a")"#, "h"),
    ("h.empty?", "b", "{1}.empty?", "h"),
    ("i.between?", "b", "{1}.between?({2}, {3})", "i i i"),
    ("i.positive?", "b", "{1}.positive?", "i"),
    ("f>f", "b", "({1} > {2})", "f f"),
    ("f.zero?", "b", "{1}.zero?", "f"),
    ("f==i", "b", "({1} == {2})", "f i"),
    ("s.start_with?", "b", "{1}.start_with?({2})", "s s"),
    ("s.end_with?", "b", "{1}.end_with?({2})", "s s"),
    ("s<s", "b", "({1} < {2})", "s s"),
    ("sy==sy", "b", "({1} == {2})", "sy sy"),
    ("ai==ai", "b", "({1} == {2})", "ai ai"),
    ("h==h", "b", "({1} == {2})", "h h"),
    ("as.include?", "b", "{1}.include?({2})", "as s"),
    // Integer?
    ("b?i:nil", "ni", "({1} ? {2} : nil)", "b i"),
    ("ni&&i", "ni", "({1} && {2})", "ni i"),
    ("ni||ni", "ni", "({1} || {2})", "ni ni"),
    ("i if any", "ni", "({1} if {2})", "i any"),
    ("i unless any", "ni", "({1} unless {2})", "i any"),
    ("s.index", "ni", "{1}.index({2})", "s s"),
    ("ai.first", "ni", "{1}.first", "ai"),
    ("ai.last", "ni", "{1}.last", "ai"),
    ("ai.max", "ni", "{1}.max", "ai"),
    ("ai.min", "ni", "{1}.min", "ai"),
    ("ai[i]", "ni", "{1}[{2}]", "ai i"),
    ("ai.index", "ni", "{1}.index({2})", "ai i"),
    ("h[s]", "ni", "{1}[{2}]", "h s"),
    ("ai.find", "ni", "{1}.find { |x| x > {2} }", "ai i"),
    ("ni&.abs", "ni", "{1}&.abs", "ni"),
    ("ns&.length", "ni", "{1}&.length", "ns"),
    // String?
    ("s.presence", "ns", "{1}.presence", "s"),
    ("b?s:nil", "ns", "({1} ? {2} : nil)", "b s"),
    ("ns&&s", "ns", "({1} && {2})", "ns s"),
    ("ns||ns", "ns", "({1} || {2})", "ns ns"),
    ("s[0]", "ns", "{1}[0]", "s"),
    ("s if any", "ns", "({1} if {2})", "s any"),
    ("as.first", "ns", "{1}.first", "as"),
    ("as.last", "ns", "{1}.last", "as"),
    ("as.find", "ns", "{1}.find { |x| x.length > 1 }", "as"),
    ("ns&.upcase", "ns", "{1}&.upcase", "ns"),
    ("h.key", "ns", "{1}.key({2})", "h i"),
    // Array[Integer]
    ("[i,i]", "ai", "[{1}, {2}]", "i i"),
    ("ai.map", "ai", "{1}.map { |x| x * 2 }", "ai"),
    ("ai.select", "ai", "{1}.select { |x| x > {2} }", "ai i"),
    ("ai.select(&)", "ai", "{1}.select(&:even?)", "ai"),
    ("ai.reject", "ai", "{1}.reject { |x| x.zero? }", "ai"),
    ("ai.sort", "ai", "{1}.sort", "ai"),
    ("ai.sort.reverse", "ai", "{1}.sort.reverse", "ai"),
    ("ai.uniq", "ai", "{1}.uniq", "ai"),
    ("ai+ai", "ai", "({1} + {2})", "ai ai"),
    ("ai.first(2)", "ai", "{1}.first(2)", "ai"),
    ("ai.drop(1)", "ai", "{1}.drop(1)", "ai"),
    ("as.map(&:length)", "ai", "{1}.map(&:length)", "as"),
    ("h.values", "ai", "{1}.values", "h"),
    ("ai.each_with_index.map", "ai", "{1}.each_with_index.map { |x, k| x * k }", "ai"),
    ("ai.sort_by", "ai", "{1}.sort_by { |x| -x }", "ai"),
    ("ai.each_slice", "ai", "{1}.each_slice(2).map(&:sum)", "ai"),
    ("ai.take_while", "ai", "{1}.take_while { |x| x > 0 }", "ai"),
    // Array[String]
    ("[s,s]", "as", "[{1}, {2}]", "s s"),
    ("s.split(,)", "as", r#"{1}.split(",")"#, "s"),
    ("s.split( )", "as", r#"{1}.split(" ")"#, "s"),
    ("s.split", "as", "{1}.split", "s"),
    ("s.chars", "as", "{1}.chars", "s"),
    ("as.map(&:upcase)", "as", "{1}.map(&:upcase)", "as"),
    ("as.sort", "as", "{1}.sort", "as"),
    ("as.uniq", "as", "{1}.uniq", "as"),
    ("as.reject(&)", "as", "{1}.reject(&:empty?)", "as"),
    ("ai.map(&:to_s)", "as", "{1}.map(&:to_s)", "ai"),
    ("h.keys", "as", "{1}.keys", "h"),
    ("as.compact_blank", "as", "{1}.compact_blank", "as"),
    // Hash[String, Integer]
    ("{a=>i}", "h", r#"{ "a" => {1} }"#, "i"),
    ("{a,b}", "h", r#"{ "a" => {1}, "b" => {2} }"#, "i i"),
    ("h.merge", "h", "{1}.merge({2})", "h h"),
    ("h.transform_values", "h", "{1}.transform_values { |v| v + 1 }", "h"),
    ("h.select", "h", "{1}.select { |_k, v| v > 0 }", "h"),
    ("h.reject", "h", "{1}.reject { |_k, v| v > 0 }", "h"),
    ("h.except", "h", r#"{1}.except("a")"#, "h"),
    ("h.slice", "h", r#"{1}.slice("a")"#, "h"),
    ("as.tally", "h", "{1}.tally", "as"),
    ("as.index_with", "h", "{1}.index_with { |x| x.length }", "as"),
    // Symbol
    ("s.to_sym", "sy", "{1}.to_sym", "s"),
    ("b?sy:sy", "sy", "({1} ? :a : :b)", "b"),
    // Cells for past fixes the table did not show before, each under the commit that fixed it.
    // 81a884ffc
    ("s.starts_with?", "b", "{1}.starts_with?({2})", "s s"),
    ("s.ends_with?", "b", "{1}.ends_with?({2})", "s s"),
    ("s.ends_with?2", "b", r#"{1}.ends_with?({2}, "x")"#, "s s"),
    // d9a5263fa
    ("sy.presence_in", "sy", "({1}.presence_in([:a, :b]) || :z)", "sy"),
    ("s.presence_in", "ns", r#"{1}.presence_in(["a", "0"])"#, "s"),
    // d3264de15
    ("s.camelize", "s", r#"("user_" + {1}).camelize"#, "s"),
    ("s.camelcase", "s", r#"("user_" + {1}).camelcase"#, "s"),
    ("s.classify", "s", r#"("user_" + {1}).classify"#, "s"),
    ("s.dasherize", "s", r#"("a_" + {1}).dasherize"#, "s"),
    ("s.titlecase", "s", r#"("x_" + {1}).titlecase"#, "s"),
    ("s.deconstantize", "s", r#"("A::B" + {1}).deconstantize"#, "s"),
    ("s.foreign_key", "s", r#"("Post" + {1}).foreign_key"#, "s"),
    ("ns&.camelize", "ns", "{1}&.camelize", "ns"),
    // 64107e7c7
    ("ai[1,2]", "ai", "({1}[1, 2] || [])", "ai"),
    ("ai[0..1]", "ai", "({1}[0..1] || [])", "ai"),
    // dacefa9b8
    ("Integer(i)", "i", "Integer({1})", "i"),
    ("Integer(s)", "i", "Integer({1})", "s"),
    ("Float(i)", "f", "Float({1})", "i"),
    // f93bcc191
    ("s.truncate_bytes", "s", r#"{1}.truncate_bytes(4, omission: "")"#, "s"),
    ("s.truncate_bytes(mb)", "s", r#"("éé" + {1}).truncate_bytes(3, omission: "~")"#, "s"),
    // 64d3c7cea
    ("Range.new.to_a", "ai", "Range.new({1}, {2}).to_a", "i i"),
    ("Range.new(excl).sum", "i", "Range.new({1}, {2}, true).sum", "i i"),
    // c58598536
    ("f*Math::PI", "f", "({1} * Math::PI)", "f"),
    ("f+Math::E", "f", "({1} + Math::E)", "f"),
    ("Date::MONTHNAMES[i]", "ns", "Date::MONTHNAMES[{1}]", "i"),
    ("Date::ABBR_MONTHNAMES[i]", "ns", "Date::ABBR_MONTHNAMES[{1}]", "i"),
    ("Date::DAYNAMES[i]", "ns", "Date::DAYNAMES[{1}]", "i"),
    // 4578e3138
    ("i+IO::SEEK_END", "i", "({1} + IO::SEEK_END)", "i"),
    ("i+Date::ITALY", "i", "({1} + Date::ITALY)", "i"),
    ("f<Date::JULIAN", "b", "({1} < Date::JULIAN)", "f"),
    ("f>Date::GREGORIAN", "b", "({1} > Date::GREGORIAN)", "f"),
    // f212a6efb
    ("AS::JSON.dump(h)", "s", "ActiveSupport::JSON.dump({1})", "h"),
    ("Hash.ruby2_keywords_hash", "h", "Hash.ruby2_keywords_hash({1})", "h"),
    // 09bf2ca72
    ("TimeZone.tzinfo.name", "s", r#"ActiveSupport::TimeZone[{1} ? "Rome" : "Tokyo"].tzinfo.name"#, "b"),
    // 22645df9b
    ("(b?as:nil).dup.present?", "b", "({1} ? {2} : nil).dup.present?", "b as"),
    ("(b?as:nil).clone.present?", "b", "({1} ? {2} : nil).clone.present?", "b as"),
    // 90851fbdb
    ("param-rebind-loop", "i", "({1} = {1} * 2; {1} += 3; fz_k = 0; while {1} > 9 && (fz_k += 1) < 40; {1} /= 2; end; {1})", "i"),
    // 87472458e
    ("as.each_with_object", "h", "{1}.each_with_object({}) { |x, memo| memo[x] = x.length }", "as"),
    ("masgn-lone.first", "i", "(fz_u, fz_w = {1}; fz_u)", "i"),
    ("masgn-lone.second", "ni", "(fz_u, fz_w = {1}; fz_w)", "i"),
    ("masgn-ai.second", "ni", "(fz_u, fz_w = {1}; fz_w)", "ai"),
    // Keys Campfire, Lobsters and Mastodon write that lowering rewrites, written as the apps
    // write them.
    ("i.minutes", "i", "{1}.minutes.to_i", "i"),
    ("i.minute", "i", "{1}.minute.to_i", "i"),
    ("i.hour", "i", "{1}.hour.to_i", "i"),
    ("i.hours", "i", "{1}.hours.to_i", "i"),
    ("i.day", "i", "{1}.day.to_i", "i"),
    ("i.days", "i", "{1}.days.to_i", "i"),
    ("i.week", "i", "{1}.week.to_i", "i"),
    ("i.year", "i", "{1}.year.to_i", "i"),
    ("i.seconds", "i", "{1}.seconds.to_i", "i"),
    ("i.megabytes", "i", "{1}.megabytes", "i"),
    ("i.megabyte", "i", "{1}.megabyte", "i"),
    ("as.to_sentence", "s", "{1}.to_sentence", "as"),
    ("s+s<<s", "s", r#"("<" + {1} << {2})"#, "s s"),
    ("s<<s-shared", "s", "(fz_t = {1}.dup; fz_v = fz_t; fz_t << {2}; fz_v)", "s s"),
    ("(Time|nil).present?", "b", "(Time.at({1}) if {2}).present?", "i b"),
    ("ns.presence", "ns", "{1}.presence", "ns"),
    ("[ns,ns].compact_blank", "as", "[{1}, {2}].compact_blank", "ns ns"),
    ("s.parameterize", "s", "{1}.parameterize", "s"),
    ("%w.index_by", "s", r#"(%w[a b].index_by(&:itself)[{1}] || "-")"#, "s"),
    // `[].push(…)`: an Array whose element the IR leaves open (`Array[?]`), as it does for an
    // app's constants; a local `x = []` takes its element type from its later uses instead.
    ("[].push.index_by", "s", r#"([].push({1}, "b").index_by(&:itself)[{2}] || "-")"#, "s s"),
    ("Time.to_fs", "s", "Time.at({1}).utc.to_fs", "i"),
    ("Time.to_fs(:db)", "s", "Time.at({1}).utc.to_fs(:db)", "i"),
    ("Time.to_fs(:epoch)", "s", "Time.at({1}).utc.to_fs(:epoch)", "i"),
    ("as.second", "ns", "{1}.second", "as"),
    // ActiveSupport-only methods the apps write.
    ("s.html_safe", "s", "{1}.html_safe", "s"),
    ("s.pluralize", "s", "{1}.pluralize", "s"),
    ("s.pluralize(i)", "s", r#""minute".pluralize({1})"#, "i"),
    ("i.kilobytes", "i", "{1}.kilobytes", "i"),
    // View helpers the apps call, called as a model can, through
    // `ActionController::Base.helpers` (roundhouse lowers it to its `ActionView::ViewHelpers`;
    // the oracle then loads ActionView). Spellings that need no controller and no asset
    // pipeline. Kept where the emitted Ruby raises (`tag.span`, `concat`, `simple_format`,
    // `render`): the cell is the evidence.
    ("h.link_to", "s", r#"ActionController::Base.helpers.link_to("<" + {1}, "/b?q=" + {1})"#, "s"),
    ("h.image_tag", "s", r#"ActionController::Base.helpers.image_tag("https://h/x" + {1} + ".png", alt: {1})"#, "s"),
    ("h.tag", "s", r#"ActionController::Base.helpers.tag(:br, class: {1})"#, "s"),
    ("h.tag.span", "s", r#"ActionController::Base.helpers.tag.span({1}, class: "c")"#, "s"),
    ("h.raw", "s", r#"ActionController::Base.helpers.raw("<b>" + {1})"#, "s"),
    ("h.content_tag", "s", r#"ActionController::Base.helpers.content_tag(:span, "<" + {1}, title: {1})"#, "s"),
    ("h.hidden_field_tag", "s", r#"ActionController::Base.helpers.hidden_field_tag("q", {1})"#, "s"),
    ("ERB::Util.h", "s", r#"ERB::Util.h("<" + {1})"#, "s"),
    ("h.word_wrap", "s", r#"ActionController::Base.helpers.word_wrap("aaa " + {1} + " bbb", line_width: 3)"#, "s"),
    ("h.concat", "s", "ActionController::Base.helpers.capture { ActionController::Base.helpers.concat({1}) }.to_s", "s"),
    ("h.image_url", "s", r#"ActionController::Base.helpers.image_url("https://h/x" + {1} + ".png")"#, "s"),
    ("h.number_with_delimiter", "s", "ActionController::Base.helpers.number_with_delimiter({1} * 1000003)", "i"),
    ("h.content_for?", "b", "ActionController::Base.helpers.content_for?({1})", "sy"),
    ("h.capture", "s", "ActionController::Base.helpers.capture { {1} }.to_s", "s"),
    ("h.url_for", "s", r#"ActionController::Base.helpers.url_for("/x?q=" + {1})"#, "s"),
    ("h.link_to_if", "s", r#"ActionController::Base.helpers.link_to_if({1}, "<" + {2}, "/b")"#, "b s"),
    ("h.simple_format", "s", r#"ActionController::Base.helpers.simple_format("a\n\n" + {1})"#, "s"),
    ("h.stylesheet_link_tag", "s", r#"ActionController::Base.helpers.stylesheet_link_tag("https://h/app" + {1} + ".css")"#, "s"),
    ("h.render", "s", "ActionController::Base.helpers.render(html: {1})", "s"),
    // The three the emitted Ruby raises on, called under `rescue`: where Rails answers with HTML,
    // the emitted program answers with the class of what it raised, so the divergence is a wrong
    // answer of the cell (and its kind in the ledger), not a crash of it.
    ("h.render-rescued", "s", r#"(begin; ActionController::Base.helpers.render(html: {1}); rescue StandardError => e; "raised " + e.class.name; end)"#, "s"),
    ("h.concat-rescued", "s", r#"(begin; ActionController::Base.helpers.capture { ActionController::Base.helpers.concat({1}) }.to_s; rescue StandardError => e; "raised " + e.class.name; end)"#, "s"),
    // What a view reaches through its controller, called on a controller instance.
    ("c.controller_name", "s", "(ActionController::Base.new.controller_name + {1})", "s"),
    ("c.params", "s", r#"ActionController::Base.new.tap { |fz_c| fz_c.params = { "q" => {1} } }.params["q"].to_s"#, "s"),
    ("c.request", "s", "(ActionController::Base.new.request.nil?.to_s + {1})", "s"),
    ("h.simple_format-rescued", "s", r#"(begin; ActionController::Base.helpers.simple_format("a\n\n" + {1}); rescue StandardError => e; "raised " + e.class.name; end)"#, "s"),
    // Syntax constructs the apps write, one production each.
    ("**h", "h", r#"{ "z" => 9, **{1} }"#, "h"),
    ("push(*ai)", "ai", "[0].push(*{1})", "ai"),
    ("sym-hash-nested", "i", "{ a: {1}, b: { c: {1} + 1 } }[:b][:c]", "i"),
    ("rescue=>e", "i", "(begin; Integer({1}); rescue ArgumentError => e; e.message.length; end)", "s"),
    ("ensure", "i", "(fz_e = 0; begin; fz_e = {1}; ensure; fz_e += 1; end; fz_e)", "i"),
    ("lambda.call", "i", "->(x) { x * 2 }.call({1})", "i"),
    ("elsif", "s", r#"(if {1} > 5 then "big" elsif {1} > 0 then "pos" else "neg" end)"#, "i"),
    ("interp2", "s", r##""#{{1}}-#{{2}}""##, "s i"),
    ("match?(regexp)", "b", r#"{1}.match?(/\A\d+/)"#, "s"),
    ("next-in-map", "ai", "{1}.map { |x| next 0 if x < 0; x }", "ai"),
    ("break-in-each", "ni", "(fz_r = nil; {1}.each { |x| if x > 2 then fz_r = x; break; end }; fz_r)", "ai"),
    ("&.chain", "ns", "{1}&.strip&.upcase", "ns"),
    ("&blk", "ai", "(fz_b = ->(x) { x * 2 }; {1}.map(&fz_b))", "ai"),
    // `{self}` is the cell's own method: it calls itself with a block, so the `yield` runs.
    ("yield-self", "i", "(block_given? ? yield({1}) : {self}({1}) { |v| v * 3 })", "i"),
    ("super-inline", "i", "Class.new(Struct.new(:v)) { def v = super * 2 }.new({1}).v", "i"),
    // A method `super` can reach without a nested `def` (refused above): `define_method` (the `()` is
    // Ruby's, a zsuper is not allowed there).
    ("super-define_method", "i", "Class.new(Struct.new(:v)) { define_method(:v) { super() * 2 } }.new({1}).v", "i"),
    ("defined?", "s", "defined?({1}).to_s", "i"),
    ("range...", "i", "(0...{1}).sum", "i"),
    ("range-endless", "as", "({1}[1..] || [])", "as"),
    // The parenthesis closes on the line after the terminator: a context's own code never lands on it.
    ("heredoc", "s", "(<<-FZ + {1}\nab\ncd\nFZ\n)", "s"),
    ("h[k]||=", "h", r#"(fz_h = {1}.dup; fz_h["a"] ||= 5; fz_h["z"] = 0; fz_h["z"] += 2; fz_h)"#, "h"),
    ("@x+=", "i", "(@fz_c = 0; @fz_c += {1}; @fz_c)", "i"),
    ("lambda-params", "i", "->(x, y = 2, *r, k: 1, **o) { x + y + k + r.size + o.size }.call({1}, k: 3)", "i"),
    // Other keys the apps call, by receiver.
    // On the table's types.
    ("ns==s", "b", r#"({1} == "q")"#, "ns"),
    ("ns!=s", "b", r#"({1} != "q")"#, "ns"),
    ("i>=i", "b", "({1} >= {2})", "i i"),
    ("i<=i", "b", "({1} <= {2})", "i i"),
    ("i!=i", "b", "({1} != {2})", "i i"),
    ("ni==i", "b", "({1} == 5)", "ni"),
    ("ni+1", "i", "({1} + 1)", "ni"),
    ("i.to_i", "i", "{1}.to_i", "i"),
    ("i.ceil(-1)", "i", "{1}.ceil(-1)", "i"),
    ("i.times", "i", "(fz_s = 0; {1}.times { |k| fz_s += k }; fz_s)", "i"),
    ("f<=f", "b", "({1} <= 2.5)", "f"),
    ("s.scan", "as", "{1}.scan(/[a-z]/)", "s"),
    ("s.chomp", "s", r#"({1} + "\n").chomp"#, "s"),
    ("s.match", "s", r#"{1}.match(/\d+/).to_s"#, "s"),
    ("s.bytesize", "i", "{1}.bytesize", "s"),
    ("s.delete_suffix", "s", r#"{1}.delete_suffix("b")"#, "s"),
    ("s.size", "i", "{1}.size", "s"),
    ("s=~", "ni", "({1} =~ /b/)", "s"),
    ("s.force_encoding", "i", r#"{1}.dup.force_encoding("BINARY").length"#, "s"),
    ("s.freeze", "s", "{1}.freeze", "s"),
    ("ns.gsub", "s", r#"{1}.gsub("q", "x")"#, "ns"),
    ("ns.include?", "b", r#"{1}.include?("q")"#, "ns"),
    ("as.each", "s", r#"(fz_o = ""; {1}.each { |x| fz_o += x }; fz_o)"#, "as"),
    ("as+as", "as", r#"({1} + ["z"])"#, "as"),
    ("as.any?", "b", "{1}.any?", "as"),
    ("as.empty?", "b", "{1}.empty?", "as"),
    ("as|as", "as", r#"({1} | ["b"])"#, "as"),
    ("sy!=sy", "b", "({1} != :a)", "sy"),
    ("(sy|nil)==sy", "b", "(({1} if {2}) == :a)", "sy b"),
    ("nil.nil?", "b", "(nil.nil? && {1})", "b"),
    ("!nil", "b", "(!nil && {1})", "b"),
    ("[ns,ns].join", "s", r#"[{1}, {2}].join(",")"#, "ns ns"),
    ("[ns,ns].compact", "as", "[{1}, {2}].compact", "ns ns"),
    ("[ni,ni].compact", "ai", "[{1}, {2}].compact", "ni ni"),
    ("[ni,ni].uniq", "ai", "[{1}, {2}].uniq.compact", "ni ni"),
    ("[f,f].min", "f", "[{1}, 2.5].min", "f"),
    ("[sy,sy].each", "s", r#"(fz_o = ""; [{1}, :z].each { |x| fz_o += x.to_s }; fz_o)"#, "sy"),
    ("[sy,sy].map", "as", "[{1}, :z].map(&:to_s)", "sy"),
    ("{sym:s}[]", "ns", r#"{ a: {1}, b: "z" }[:a]"#, "s"),
    ("{sym:s}.merge", "ns", r#"{ a: {1} }.merge(b: "z")[:a]"#, "s"),
    // Time, from `Time.at(i)`; `Time?` from `(Time.at(i) if c)`.
    ("Time.to_f", "f", "Time.at({1}).utc.to_f", "i"),
    ("Time.to_i", "i", "Time.at({1}).utc.to_i", "i"),
    ("Time-Time", "i", "(Time.at({1}) - Time.at({2})).to_i", "i i"),
    ("Time>Time", "b", "(Time.at({1}) > Time.at({2}))", "i i"),
    ("Time>=Time", "b", "(Time.at({1}) >= Time.at({2}))", "i i"),
    ("Time.strftime", "s", r#"Time.at({1}).utc.strftime("%Y-%m-%d %H:%M")"#, "i"),
    ("Time.month", "i", "Time.at({1} * 2_000_000).utc.month", "i"),
    ("Time.day", "i", "Time.at({1} * 200_000).utc.day", "i"),
    ("(Time|nil)<Time", "b", "((Time.at({1}) if {2}) < Time.at(5))", "i b"),
    ("(Time|nil)>=Time", "b", "((Time.at({1}) if {2}) >= Time.at(5))", "i b"),
    ("(Time|nil)>Time", "b", "((Time.at({1}) if {2}) > Time.at(5))", "i b"),
    ("(Time|nil)-i", "i", "((Time.at({1}) if {2}) - 60).to_i", "i b"),
    ("(Time|nil)!=Time", "b", "((Time.at({1}) if {2}) != Time.at(0))", "i b"),
    // Class methods.
    ("JSON.parse", "i", r#"JSON.parse("{\"a\": " + {1}.to_s + "}")["a"]"#, "i"),
    ("JSON.generate", "s", r#"JSON.generate({ "a" => {1} })"#, "s"),
    ("SHA256.hexdigest", "s", "Digest::SHA256.hexdigest({1})", "s"),
    ("SHA256.base64digest", "s", "Digest::SHA256.base64digest({1})", "s"),
    ("MD5.hexdigest", "s", "Digest::MD5.hexdigest({1})", "s"),
    ("URI.parse", "s", r#"URI.parse("https://h/" + {1}).path"#, "s"),
    ("URI.join", "s", r#"URI.join("https://h/a/", {1}).to_s"#, "s"),
    ("Base64.urlsafe_decode64", "s", r#"Base64.urlsafe_decode64(Base64.urlsafe_encode64({1})).force_encoding("UTF-8")"#, "s"),
    ("Base64.strict_decode64", "s", r#"Base64.strict_decode64(Base64.strict_encode64({1})).force_encoding("UTF-8")"#, "s"),
    ("Math.sqrt", "f", "Math.sqrt({1}.abs)", "i"),
    ("Array.new", "as", r#"Array.new({1}.abs % 4, "x")"#, "i"),
    ("Hash.new", "i", "Hash.new(7)[{1}]", "s"),
    ("Set.new", "i", "Set.new({1}).size", "ai"),
    ("String.new", "s", r#"(String.new({1}) + "x")"#, "s"),
    // `Array[?]`: `[].push(*a)`, an Array whose element the IR leaves open.
    ("[].push*.freeze", "i", "[].push(*{1}).freeze.size", "ai"),
    ("[]+ai", "i", "([] + {1}).size", "ai"),
    ("[].push*.empty?", "b", "[].push(*{1}).empty?", "ai"),
    ("[].push*.any?", "b", "[].push(*{1}).any?", "ai"),
    ("[].push*.flatten", "ai", "[].push(*{1}, [9]).flatten", "ai"),
    ("[].push*[1]", "ni", "[].push(*{1})[1]", "ai"),
    ("[].push*.sort", "ai", "[].push(*{1}).sort", "ai"),
    ("[].push*.map", "ai", "[].push(*{1}).map { |x| x * 2 }", "ai"),
    ("[].push*<<", "ai", "([].push(*{1}) << 5)", "ai"),
    ("[].push*.each", "i", "(fz_s = 0; [].push(*{1}).each { |x| fz_s += x }; fz_s)", "ai"),
    ("[].push*.uniq", "ai", "[].push(*{1}).uniq", "ai"),
    ("[].push*.first", "ni", "[].push(*{1}).first", "ai"),
    ("[].push*.join", "s", r#"[].push(*{1}).join(",")"#, "ai"),
    ("[].push*.min", "ni", "[].push(*{1}).min", "ai"),
    ("[].push*.pop", "ni", "[].push(*{1}).pop", "ai"),
    ("[].push*.last", "ni", "[].push(*{1}).last", "ai"),
    ("[].push*.reduce", "i", "[].push(*{1}).reduce(0) { |a, x| a + x }", "ai"),
    ("[].push*.unshift", "ai", "[].push(*{1}).unshift(0)", "ai"),
    ("[].push*.sum", "i", "[].push(*{1}).sum", "ai"),
    ("[].push*.shift", "ni", "[].push(*{1}).shift", "ai"),
    // Hashes built from `{}.merge!`, whose types the IR may leave open.
    ("{}.merge!.[]", "ni", r#"{}.merge!({1})["a"]"#, "h"),
    ("{}.merge!.each_value", "i", "(fz_s = 0; {}.merge!({1}).each_value { |v| fz_s += v }; fz_s)", "h"),
    ("{}.merge!.slice", "h", r#"{}.merge!({1}).slice("a")"#, "h"),
    ("{}.merge!.values", "ai", "{}.merge!({1}).values", "h"),
    ("{}.freeze", "i", "({}.freeze.size + {1}.size)", "h"),
    ("{}.merge", "i", "{}.merge({1}).size", "h"),
    ("{sym:?}[]", "ni", "{ a: JSON.parse({1}.to_s) }[:a]", "i"),
    ("regexp.match", "s", r#"/\d+/.match({1}).to_s"#, "s"),
    ("{sym:?}.each", "i", "(fz_s = 0; { a: JSON.parse({1}.to_s) }.each { |k, v| fz_s += v }; fz_s)", "i"),
    ("({s:?}|nil).nil?", "b", r#"({ "a" => JSON.parse({1}.to_s) } if {2}).nil?"#, "i b"),
];

/// A context: given the production's source, its type, and the cell's id,
/// the cell's result type and body lines, or `None` when the context does
/// not apply to that type. A body that tests `c` gets a `bool` parameter `c`.
type Context = fn(&str, Ty, usize) -> Option<(Ty, Vec<String>)>;

pub const CONTEXTS: &[(&str, Context)] = &[
    ("tail", ctx_tail),
    ("local", ctx_local),
    ("if-else", ctx_if_else),
    ("if-no-else", ctx_if_no_else),
    ("return-if", ctx_return_if),
    ("cond", ctx_cond),
    ("if-cond", ctx_if_cond),
    ("unless-cond", ctx_unless_cond),
    ("interp", ctx_interp),
    ("to_s+", ctx_to_s_plus),
    ("or", ctx_or),
    ("and", ctx_and),
    ("||=", ctx_or_assign),
    ("memo", ctx_memo),
    ("block", ctx_block),
    ("each-acc", ctx_each_acc),
    ("case", ctx_case),
];

fn lines(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn ctx_tail(p: &str, t: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    Some((t, lines(&[p])))
}
fn ctx_local(p: &str, t: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    Some((t, vec![format!("x = {p}"), "x".into()]))
}
fn ctx_if_else(p: &str, t: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    Some((t, vec!["if c".into(), format!("  {p}"), "else".into(), format!("  {}", t.alt()), "end".into()]))
}
fn ctx_if_no_else(p: &str, t: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    Some((t.nilable()?, vec!["if c".into(), format!("  {p}"), "end".into()]))
}
fn ctx_return_if(p: &str, t: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    Some((t, vec![format!("return {p} if c"), t.alt().into()]))
}
fn ctx_cond(p: &str, _: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    Some((Ty::S, vec![format!(r#"{p} ? "t" : "f""#)]))
}
fn ctx_if_cond(p: &str, _: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    Some((Ty::S, vec![format!("if {p}"), r#"  "t""#.into(), "else".into(), r#"  "f""#.into(), "end".into()]))
}
fn ctx_unless_cond(p: &str, _: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    Some((Ty::S, vec![format!("unless {p}"), r#"  "t""#.into(), "else".into(), r#"  "f""#.into(), "end".into()]))
}
fn ctx_interp(p: &str, _: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    Some((Ty::S, vec![format!(r##""<#{{{p}}}>""##)]))
}
fn ctx_to_s_plus(p: &str, _: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    // `(…)`: `!a0.to_s` would be `!(a0.to_s)`.
    Some((Ty::S, vec![format!(r#""<" + ({p}).to_s + ">""#)]))
}
fn ctx_or(p: &str, t: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    let base = t.non_nil();
    Some((base, vec![format!("{p} || {}", base.alt())]))
}
fn ctx_and(p: &str, t: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    Some((t, vec![format!("{p} && {}", t.non_nil().alt())]))
}
fn ctx_or_assign(p: &str, t: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    let base = t.non_nil();
    Some((base, vec![format!("x = {p}"), format!("x ||= {}", base.alt()), "x".into()]))
}
fn ctx_memo(p: &str, t: Ty, id: usize) -> Option<(Ty, Vec<String>)> {
    Some((t, vec![format!("@fz_m{id} ||= {p}")]))
}
fn ctx_block(p: &str, t: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    let ret = match t {
        Ty::I => Ty::AI,
        Ty::S => Ty::AS,
        _ => return None,
    };
    Some((ret, vec![format!("[1, 2].map {{ |_k| {p} }}")]))
}
fn ctx_each_acc(p: &str, t: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    (t == Ty::I).then(|| (Ty::I, vec!["acc = 0".into(), format!("[1, 2].each {{ |k| acc += {p} * k }}"), "acc".into()]))
}
fn ctx_case(p: &str, t: Ty, _: usize) -> Option<(Ty, Vec<String>)> {
    matches!(t, Ty::I | Ty::S | Ty::SY).then(|| {
        (Ty::S, vec![format!("case {p}"), format!(r#"when {} then "y""#, t.alt()), r#"else "n""#.into(), "end".into()])
    })
}

/// The encoders: every answer reaches the comparison as a String. They are
/// part of the probe, compiled by the target like the cells: one that does
/// not build fails every cell of its type, named as such, and one that is
/// refused fails the test (no cell of its type would be tested).
pub const ENCODERS: &[(Ty, &str)] = &[
    (Ty::I, "def self.fz_enc_i(v)\n  \"i:\" + v.to_s\nend\n"),
    (Ty::F, "def self.fz_enc_f(v)\n  \"f:\" + v.to_s\nend\n"),
    (Ty::S, "def self.fz_enc_s(v)\n  \"s:\" + v\nend\n"),
    // `to_s`, not `v == true ? …`: a nil or 0 returned for `false` must show.
    (Ty::B, "def self.fz_enc_b(v)\n  \"b:\" + v.to_s\nend\n"),
    (Ty::NI, "def self.fz_enc_ni(v)\n  v.nil? ? \"nil\" : \"i:\" + v.to_s\nend\n"),
    (Ty::NS, "def self.fz_enc_ns(v)\n  v.nil? ? \"nil\" : \"s:\" + v\nend\n"),
    (Ty::SY, "def self.fz_enc_sy(v)\n  \"y:\" + v.to_s\nend\n"),
    (Ty::AI, "def self.fz_enc_ai(v)\n  out = \"ai:\"\n  v.each { |x| out += x.to_s + \";\" }\n  out\nend\n"),
    // The element count first: `["b;a", "b"]` and `["b", "a", "b"]` join to the same text.
    (Ty::AS, "def self.fz_enc_as(v)\n  out = \"as:\" + v.length.to_s + \":\"\n  v.each { |x| out += x + \";\" }\n  out\nend\n"),
    // `keys.each`, not `each_key`: the encoder must be what every target builds, and Go refuses a block on `each_key`.
    (Ty::H, "def self.fz_enc_h(v)\n  out = \"h:\"\n  v.keys.each { |k| out += k + \"=\" + v[k].to_s + \";\" }\n  out\nend\n"),
];

fn encoder_source(t: Ty) -> &'static str {
    ENCODERS.iter().find(|(e, _)| *e == t).map(|(_, s)| *s).expect("an encoder per type")
}

/// One cell of the table.
#[derive(Clone, Debug)]
pub struct Probe {
    pub id: usize,
    /// `<result type>:<production>(<argument types>)#<context>`.
    pub cell: String,
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
    pub body: Vec<String>,
    /// Ruby literals, one per parameter.
    pub tuples: Vec<Vec<String>>,
}

impl Probe {
    pub fn method(&self) -> String {
        let names: Vec<&str> = self.params.iter().map(|(n, _)| n.as_str()).collect();
        let mut src = format!("def self.fz_{}({})\n", self.id, names.join(", "));
        for line in &self.body {
            let _ = writeln!(src, "  {line}");
        }
        src.push_str("end\n");
        src
    }

    /// What the cell runs, for a message: its method, or a view cell's ERB
    /// (`{v}` standing for the value).
    pub fn source(&self) -> String {
        if self.cell.starts_with(VIEW_CELL) { format!("{}\n", self.body.join("\n")) } else { self.method() }
    }

    fn runner(&self, tuples: &[Vec<String>]) -> String {
        let mut src = format!("def self.fz_run_{}\n  out = []\n", self.id);
        for tuple in tuples {
            let _ = writeln!(src, "  out << {}(fz_{}({}))", self.ret.encoder(), self.id, tuple.join(", "));
        }
        src.push_str("  out\nend\n");
        src
    }
}

fn fill(template: &str, args: &[&str]) -> String {
    let mut out = template.to_string();
    for (k, a) in args.iter().enumerate() {
        out = out.replace(&format!("{{{}}}", k + 1), a);
    }
    out
}

/// At most 24 combinations of the parameters' values, spread over the whole
/// product, and then, for every parameter and every one of its values the
/// spread missed, the first combination that has it: a fixed stride over a
/// product aliases with the last parameter's count (a `c` that is always
/// `true`, a condition that is never `0`), so the cover is added explicitly.
fn edge_tuples(params: &[(String, Ty)]) -> Vec<Vec<String>> {
    let mut all: Vec<Vec<String>> = vec![vec![]];
    for (_, t) in params {
        all = all
            .into_iter()
            .flat_map(|prefix| t.values().iter().map(move |v| [prefix.clone(), vec![v.to_string()]].concat()))
            .collect();
    }
    let step = all.len().div_ceil(24).max(1);
    let mut picked: Vec<Vec<String>> = all.iter().step_by(step).cloned().collect();
    for (j, (_, t)) in params.iter().enumerate() {
        for v in t.values() {
            if !picked.iter().any(|tuple| tuple[j] == *v) {
                let first = all.iter().find(|tuple| tuple[j] == *v).expect("the product has every value");
                picked.push(first.clone());
            }
        }
    }
    picked
}

/// `ROUNDHOUSE_PROBES=<substring>[ | <substring>...]`: the substrings a kept cell's name contains.
fn env_filter() -> Option<Vec<String>> {
    std::env::var("ROUNDHOUSE_PROBES").ok().filter(|f| !f.is_empty()).map(|f| f.split(" | ").map(String::from).collect())
}

/// Whether a cell is kept by `filter` (every cell without one).
fn cell_filter_of(filter: Option<Vec<String>>) -> impl Fn(&str) -> bool {
    move |cell: &str| filter.as_ref().is_none_or(|fs| fs.iter().any(|f| cell.contains(f.as_str())))
}

/// Whether `ROUNDHOUSE_PROBES` keeps a cell.
fn cell_filter() -> impl Fn(&str) -> bool {
    cell_filter_of(env_filter())
}

/// The whole table, or the cells whose name contains `ROUNDHOUSE_PROBES`.
pub fn matrix() -> Vec<Probe> {
    matrix_of(env_filter())
}

/// The whole table, whatever `ROUNDHOUSE_PROBES` selects.
pub fn full_matrix() -> Vec<Probe> {
    matrix_of(None)
}

fn matrix_of(filter: Option<Vec<String>>) -> Vec<Probe> {
    let keep = cell_filter_of(filter);
    let mut probes = Vec::new();
    let mut id = 0;
    for &(name, ret, template, args) in PRODUCTIONS {
        let ret = Ty::from_code(ret);
        let args: Vec<&str> = args.split(' ').collect();
        let expansions: Vec<Vec<Ty>> = if args.contains(&"any") {
            Ty::ALL
                .iter()
                .map(|&any| args.iter().map(|a| if *a == "any" { any } else { Ty::from_code(a) }).collect())
                .collect()
        } else {
            vec![args.iter().map(|a| Ty::from_code(a)).collect()]
        };
        for types in expansions {
            let params: Vec<(String, Ty)> = types.iter().enumerate().map(|(k, &t)| (format!("a{k}"), t)).collect();
            let names: Vec<&str> = params.iter().map(|(n, _)| n.as_str()).collect();
            let expr = fill(template, &names);
            let signature: Vec<&str> = types.iter().map(|t| t.code()).collect();
            for &(context, apply) in CONTEXTS {
                // Not with a context that changes the type: the cell's call to itself would answer the wrapped value
                // (`[[3, 3], [3, 3]]` for `block`), which CRuby's type check drops on every target.
                if expr.contains("{self}") && context == "block" {
                    continue;
                }
                let Some((result, body)) = apply(&expr, ret, id) else { continue };
                // `{self}`: the cell's own method, for a production that calls itself.
                let body: Vec<String> = body.into_iter().map(|l| l.replace("{self}", &format!("fz_{id}"))).collect();
                let cell = format!("{}:{name}({})#{context}", ret.code(), signature.join(","));
                if !keep(&cell) {
                    id += 1;
                    continue;
                }
                let mut ps = params.clone();
                // Only the contexts test `c`; a production's parameters are `a0`.., never `c`.
                if body.iter().any(|l| l == "if c" || l.ends_with(" if c")) {
                    ps.push(("c".into(), Ty::B));
                }
                let tuples = edge_tuples(&ps);
                probes.push(Probe { id, cell, params: ps, ret: result, body, tuples });
                id += 1;
            }
        }
    }
    // Every value the table calls the cells with, written in the cells
    // themselves: the value of a method (`<t>:lit[k]`), and the argument of a
    // typed call (`<t>:id(lit[k])`, to the type's control, an identity every
    // run carries). The Ruby target calls the cells from a driver of its own,
    // so these are where its emit writes them. The argument form leaves out
    // `nil`, `[]` and `{}`, as the controls' own calls do: how a target types
    // one passed to a typed parameter is the value form's business.
    for t in Ty::ALL {
        for (k, v) in t.values().iter().enumerate() {
            let mut cells = vec![(format!("{}:lit[{k}]()#tail", t.code()), v.to_string())];
            if !matches!(*v, "nil" | "[]" | "{}") {
                cells.push((format!("{}:id(lit[{k}])()#tail", t.code()), format!("fz_{}({v})", control_id(t))));
            }
            for (cell, line) in cells {
                if keep(&cell) {
                    probes.push(Probe { id, cell, params: vec![], ret: t, body: vec![line], tuples: vec![vec![]] });
                }
                id += 1;
            }
        }
    }
    probes
}

/// What CRuby answers for one cell: the tuples it answers in type, in
/// order, and its encoded answers.
#[derive(Clone, Debug)]
pub struct Expected {
    pub tuples: Vec<Vec<String>>,
    pub answers: Vec<String>,
}

/// The encoders, and the controls the literal cells' argument form calls.
fn helpers_source() -> String {
    let controls = controls().iter().map(Probe::method).collect::<Vec<_>>();
    ENCODERS.iter().map(|(_, s)| s.to_string()).chain(controls).collect::<Vec<_>>().join("\n")
}

/// CRuby's answers, by cell id; `None` once `prerequisite::missing` said
/// why there are none (no `ruby`, no ActiveSupport).
pub fn cruby(probes: &[Probe]) -> Option<BTreeMap<usize, Expected>> {
    let dir = scratch::dir("roundhouse-differential-probes");
    // Each line indented as `compose` writes it into the class: a heredoc's body
    // is text, and CRuby must read the same text the emitted app was given.
    let indented = |src: String| src.lines().map(|l| format!("  {l}\n")).collect::<String>();
    let input = json!({
        "helpers": helpers_source(),
        "probes": probes.iter().map(|p| json!({
            "id": p.id, "ret": p.ret.code(), "src": indented(p.method()), "tuples": p.tuples,
        })).collect::<Vec<_>>(),
    });
    run_oracle(&dir, "differential_probes_oracle.rb", &input)
}

/// An oracle's answers, by cell id: the script (in `tests/support/`) reads
/// `input` from a file in `dir`, which it then removes; `None` once
/// `prerequisite::missing` said why there are none.
fn run_oracle(dir: &Path, script: &str, input: &Value) -> Option<BTreeMap<usize, Expected>> {
    let path = dir.join("probes.json");
    std::fs::write(&path, serde_json::to_vec(input).unwrap()).expect("write probes.json");
    let oracle = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support").join(script);
    let mut command = Command::new("ruby");
    command.arg(&oracle).arg(&path);
    let output = run_within(command, build_limit());
    let _ = std::fs::remove_dir_all(dir);
    let output = output?;
    if output.code == Some(3) {
        prerequisite::missing(output.stderr.trim());
        return None;
    }
    assert!(
        output.success,
        "the oracle {script} {}:\n{}\n{}",
        if output.timed_out { "timed out" } else { "failed" },
        output.stderr,
        tail(&output.stdout)
    );
    let answers: BTreeMap<String, Value> = serde_json::from_str(&output.stdout).expect("oracle JSON");
    let strings = |v: &Value| -> Vec<String> {
        v.as_array().expect("array").iter().map(|s| s.as_str().expect("string").to_string()).collect()
    };
    Some(
        answers
            .into_iter()
            .map(|(id, v)| {
                let tuples = v["tuples"].as_array().expect("tuples").iter().map(strings).collect();
                (id.parse().expect("id"), Expected { tuples, answers: strings(&v["answers"]) })
            })
            .collect(),
    )
}

/// Whose code a line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Probe(usize),
    Encoder(Ty),
}

/// The owner of a method named `fz_<id>`, `fz_run_<id>` or `fz_enc_<type>`,
/// with or without the `Article_` prefix Go gives a class method.
pub fn owner_named(name: &str) -> Option<Owner> {
    let name = name.strip_prefix("Article_").unwrap_or(name);
    if let Some(t) = name.strip_prefix("fz_enc_") {
        return Ty::try_from_code(t).map(Owner::Encoder);
    }
    if let Some(id) = name.strip_prefix("fz_run_") {
        return id.parse().ok().map(Owner::Probe);
    }
    name.strip_prefix("fz_")?.parse().ok().map(Owner::Probe)
}

/// The owner an error message names itself (`undefined: Article_fz_run_12`):
/// checked before the line's position, which can sit in shared code.
pub fn owner_in_text(text: &str) -> Option<Owner> {
    let named = Regex::new(r"fz_(?:enc_(?P<enc>[a-z]+)|(?:run_)?(?P<id>\d+))\b").unwrap();
    let mut encoder = None;
    for c in named.captures_iter(text) {
        if let Some(id) = c.name("id") {
            return id.as_str().parse().ok().map(Owner::Probe);
        }
        if encoder.is_none() {
            encoder = c.name("enc").and_then(|t| Ty::try_from_code(t.as_str())).map(Owner::Encoder);
        }
    }
    encoder
}

/// The owner of line `line` (1-based) of a file: the nearest definition at
/// or above it, of any name, decides; a definition that is not a probe's,
/// a runner's or an encoder's owns its lines, and the answer is `None`.
fn owner_at(lines: &[String], line: usize, definition: &Regex) -> Option<Owner> {
    lines[..line.min(lines.len())]
        .iter()
        .rev()
        .find_map(|l| definition.captures(l).map(|c| c.name("name").map(|m| m.as_str().to_string())))
        .flatten()
        .and_then(|name| owner_named(&name))
}

/// Whether a target takes the cells that did not build out of the emitted
/// source (`take_out_cells`) instead of emitting again: `ROUNDHOUSE_PROBES_PRUNE=0`
/// turns it off.
fn prune() -> bool {
    std::env::var("ROUNDHOUSE_PROBES_PRUNE").map_or(true, |v| v != "0")
}

/// Where an emitted app holds the cells, for `take_out_cells`.
struct Layout {
    /// The model, in the emitted tree.
    model: &'static str,
    /// The names cell `id` defines in the model: its function and its runner.
    names: fn(usize) -> [String; 2],
    /// The model's source without the definitions named and the import lines
    /// given (1-based); `None` when it is not read as expected.
    remove: fn(&str, &std::collections::BTreeSet<String>, &std::collections::BTreeSet<usize>) -> Option<String>,
    /// The controller whose `index` calls every runner (`compose`), and a
    /// runner's call there (its id in group 1), for a target that builds the
    /// controller with the model.
    controller: Option<(&'static str, &'static str)>,
}

const GO_LAYOUT: Layout = Layout {
    model: "app/v2/article.go",
    names: |id| [format!("Article_fz_{id}"), format!("Article_fz_run_{id}")],
    remove: |src, names, unused| without_import_lines(src, unused).and_then(|s| without_go_functions(&s, names)),
    controller: Some(("app/v2/articles_controller.go", r"Article_fz_run_(\d+)\(\)(?:, )?")),
};

/// The driver imports the model alone (`tsx` loads what it imports), so the
/// controller's calls to the runners are never loaded.
const TYPESCRIPT_LAYOUT: Layout = Layout {
    model: "app/models/article.ts",
    names: |id| [format!("fz_{id}"), format!("fz_run_{id}")],
    remove: |src, names, unused| unused.is_empty().then(|| without_typescript_members(src, names)).flatten(),
    controller: None,
};

/// The cells `ids` taken out of an emitted app: their functions and runners
/// in the model, their runners' calls in `ArticlesController#index` (which
/// `compose` makes call every runner); and the model's import lines `unused`.
/// False, with nothing written, when the model is not read as expected.
fn take_out_cells(
    emitted: &Path,
    layout: &Layout,
    ids: &std::collections::BTreeSet<usize>,
    unused: &std::collections::BTreeSet<usize>,
) -> bool {
    let model = emitted.join(layout.model);
    let Ok(source) = std::fs::read_to_string(&model) else { return false };
    let names: std::collections::BTreeSet<String> = ids.iter().flat_map(|&id| (layout.names)(id)).collect();
    let Some(rest) = (layout.remove)(&source, &names, unused) else {
        return false;
    };
    std::fs::write(&model, rest).expect("write the pruned model");
    if let Some((controller, call)) = layout.controller {
        let controller = emitted.join(controller);
        if let Ok(text) = std::fs::read_to_string(&controller) {
            let runner_call = Regex::new(call).unwrap();
            let calls = runner_call.replace_all(&text, |c: &regex::Captures| {
                if c[1].parse().is_ok_and(|id: usize| ids.contains(&id)) { String::new() } else { c[0].to_string() }
            });
            std::fs::write(&controller, calls.replace(", }", "}")).expect("write the pruned controller");
        }
    }
    true
}

/// `src` (an emitted TypeScript class) without its members named in
/// `names`: each from the line that opens it at the class's indentation
/// (`  static fz_1(a0: string): string {`) to the first line that closes it
/// there (`  }`), as the emitter writes a member, or that line alone when it
/// closes on it. Lines, not braces: a regular expression literal such as
/// `/^\d+{/` holds an unbalanced brace. `None` when a member named does not close.
pub fn without_typescript_members(src: &str, names: &std::collections::BTreeSet<String>) -> Option<String> {
    let definition = Regex::new(r"^  (?:static\s+)?(?:async\s+)?([A-Za-z_$][\w$]*)\s*[(<]").unwrap();
    let mut out = String::with_capacity(src.len());
    let mut dropping = false;
    for line in src.split_inclusive('\n') {
        let text = line.trim_end_matches(['\n', '\r']);
        if dropping {
            dropping = text != "  }";
            continue;
        }
        if definition.captures(text).is_some_and(|c| names.contains(&c[1])) {
            dropping = !text.trim_end().ends_with('}');
            continue;
        }
        out.push_str(line);
    }
    (!dropping).then_some(out)
}

/// `src` (Go) without the import specs on `lines` (1-based); `None` when one
/// of those lines is not an import spec.
pub fn without_import_lines(src: &str, lines: &std::collections::BTreeSet<usize>) -> Option<String> {
    let spec = Regex::new(r#"^\s*(?:import\s+)?(?:[\w.]+\s+)?"[^"]+"\s*$"#).unwrap();
    let mut out = String::with_capacity(src.len());
    for (k, line) in src.split_inclusive('\n').enumerate() {
        if lines.contains(&(k + 1)) {
            if !spec.is_match(line.trim_end_matches('\n')) {
                return None;
            }
            continue;
        }
        out.push_str(line);
    }
    Some(out)
}

/// `src` (Go) without its top-level functions named in `names`: each from its
/// `func` line to the line its braces close on (strings, runes, raw strings
/// and comments skipped). `None` when the braces do not close: the source
/// is not what this reading expects.
pub fn without_go_functions(src: &str, names: &std::collections::BTreeSet<String>) -> Option<String> {
    #[derive(Clone, Copy, PartialEq)]
    enum Lex {
        Code,
        Str,
        Raw,
        Rune,
        Block,
    }
    let definition = Regex::new(r"^func (?:\([^)]*\) )?(\w+)\(").unwrap();
    let mut out = String::with_capacity(src.len());
    let (mut depth, mut lex, mut dropping, mut opened, mut removed) = (0i64, Lex::Code, false, false, 0usize);
    for line in src.split_inclusive('\n') {
        if depth == 0 && lex == Lex::Code {
            if let Some(c) = definition.captures(line) {
                dropping = names.contains(&c[1]);
                opened = false;
                removed += usize::from(dropping);
            }
        }
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() {
            match (lex, b[i]) {
                (Lex::Code, b'"') => lex = Lex::Str,
                (Lex::Code, b'`') => lex = Lex::Raw,
                (Lex::Code, b'\'') => lex = Lex::Rune,
                (Lex::Code, b'/') if b.get(i + 1) == Some(&b'/') => break,
                (Lex::Code, b'/') if b.get(i + 1) == Some(&b'*') => {
                    lex = Lex::Block;
                    i += 1;
                }
                (Lex::Code, b'{') => {
                    depth += 1;
                    opened = true;
                }
                (Lex::Code, b'}') => depth -= 1,
                (Lex::Str | Lex::Rune, b'\\') => i += 1,
                (Lex::Str, b'"') | (Lex::Rune, b'\'') | (Lex::Raw, b'`') => lex = Lex::Code,
                (Lex::Block, b'*') if b.get(i + 1) == Some(&b'/') => {
                    lex = Lex::Code;
                    i += 1;
                }
                _ => {}
            }
            i += 1;
        }
        if !dropping {
            out.push_str(line);
        } else if opened && depth == 0 && lex == Lex::Code {
            dropping = false;
        }
    }
    let _ = removed;
    (depth == 0 && lex == Lex::Code && !dropping).then_some(out)
}

/// Errors attributed to their owners — the probe the message names, else the
/// definition the line is in — reading each file once; and the errors no
/// probe owns.
fn attribute(
    mentions: impl Iterator<Item = (std::path::PathBuf, usize, String)>,
    definition: &Regex,
) -> (Vec<(Owner, String)>, Vec<String>) {
    let mut files: BTreeMap<std::path::PathBuf, Vec<String>> = BTreeMap::new();
    let mut owned = Vec::new();
    let mut outside = Vec::new();
    for (path, line, message) in mentions {
        let lines = files
            .entry(path.clone())
            .or_insert_with(|| std::fs::read_to_string(&path).unwrap_or_default().lines().map(String::from).collect());
        match owner_in_text(&message).or_else(|| owner_at(lines, line, definition)) {
            Some(owner) => owned.push((owner, message)),
            None => outside.push(message),
        }
    }
    (owned, outside)
}

const MODEL: &str = "app/models/article.rb";
const ANCHOR: &str = "class Article < ApplicationRecord\n";

/// The blog with these cells in `Article` and their signatures; with
/// `runners`, each cell's runner and a call from `ArticlesController#index`
/// (so every runner is reached). With the overlaid model's line ranges,
/// `(first, last, owner)`, 1-based, each with the blank line after it.
fn compose(
    probes: &[&Probe],
    expected: &BTreeMap<usize, Expected>,
    runners: bool,
) -> (emit_and_run::Overlay, Vec<(usize, usize, Owner)>) {
    let fixture = std::fs::read_to_string(roundhouse::fixtures::real_blog().join(MODEL)).expect("read the blog's Article");
    let at = fixture.find(ANCHOR).expect("the blog's Article opens with its class line");
    let mut line = fixture[..at + ANCHOR.len()].lines().count() + 1;
    let mut code = String::new();
    let mut ranges = Vec::new();
    let mut add = |code: &mut String, src: &str, owner: Owner, line: &mut usize| {
        let n = src.lines().count();
        ranges.push((*line, *line + n, owner));
        for l in src.lines() {
            let _ = writeln!(code, "  {l}");
        }
        code.push('\n');
        *line += n + 1;
    };
    let mut types: Vec<Ty> = probes.iter().map(|p| p.ret).collect();
    types.sort();
    types.dedup();
    for t in &types {
        add(&mut code, encoder_source(*t), Owner::Encoder(*t), &mut line);
    }
    for p in probes {
        add(&mut code, &p.method(), Owner::Probe(p.id), &mut line);
        if runners {
            add(&mut code, &p.runner(&expected[&p.id].tuples), Owner::Probe(p.id), &mut line);
        }
    }
    let mut rbs = String::from("class Article\n");
    for t in &types {
        let _ = writeln!(rbs, "  def self.{}: ({} v) -> String", t.encoder(), t.rbs());
    }
    for p in probes {
        let args: Vec<String> = p.params.iter().map(|(n, t)| format!("{} {n}", t.rbs())).collect();
        let _ = writeln!(rbs, "  def self.fz_{}: ({}) -> {}", p.id, args.join(", "), p.ret.rbs());
        if runners {
            let _ = writeln!(rbs, "  def self.fz_run_{}: () -> Array[String]", p.id);
        }
    }
    rbs.push_str("end\n");
    let mut overlay =
        emit_and_run::real_blog().write("sig/differential_probes.rbs", &rbs).edit(MODEL, ANCHOR, &format!("{ANCHOR}{code}"));
    if runners {
        let calls: Vec<String> = probes.iter().map(|p| format!("Article.fz_run_{}", p.id)).collect();
        overlay = overlay.edit(
            "app/controllers/articles_controller.rb",
            "  def index\n",
            &format!("  def index\n    @differential_probes = [{}]\n", calls.join(", ")),
        );
    }
    (overlay, ranges)
}

/// How long a child may take: a build or an install as a whole
/// (`ROUNDHOUSE_PROBES_TIMEOUT`, 900 s), a run of the probes between two
/// lines of output (`ROUNDHOUSE_PROBES_IDLE`, 120 s), so that a slow run
/// that keeps answering is not cut while a cell that loops forever is.
#[derive(Clone, Copy, Debug)]
pub enum Limit {
    Total(Duration),
    Idle(Duration),
}

fn seconds(var: &str, default: u64) -> Duration {
    match std::env::var(var) {
        Ok(s) if !s.is_empty() => {
            Duration::from_secs(s.parse().unwrap_or_else(|_| panic!("{var}={s:?}: not a number of seconds")))
        }
        _ => Duration::from_secs(default),
    }
}

fn build_limit() -> Limit {
    Limit::Total(seconds("ROUNDHOUSE_PROBES_TIMEOUT", 900))
}

fn run_limit() -> Limit {
    Limit::Idle(seconds("ROUNDHOUSE_PROBES_IDLE", 120))
}

/// A child's output, its exit code, and whether it was killed at its limit.
pub struct Ran {
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
    /// `None` when killed (by the limit or a signal).
    pub code: Option<i32>,
    pub timed_out: bool,
}

/// Run `command` in a process group of its own, so that a limit kills the
/// whole tree (`npx` → `tsx` → `node` keeps the pipes open otherwise); `None`
/// once `prerequisite::missing` said its program is not on `PATH`.
pub fn run_within(mut command: Command, limit: Limit) -> Option<Ran> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            prerequisite::missing(&format!("{} not available on PATH", command.get_program().to_string_lossy()));
            return None;
        }
        Err(error) => panic!("{command:?}: {error}"),
    };
    let start = Instant::now();
    let last = Arc::new(AtomicU64::new(0));
    let reader = |pipe: Option<Box<dyn Read + Send>>| {
        let last = Arc::clone(&last);
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&buffer);
        let handle = std::thread::spawn(move || {
            let Some(pipe) = pipe else { return };
            let mut lines = std::io::BufReader::new(pipe);
            let mut line = Vec::new();
            while lines.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                sink.lock().unwrap().extend_from_slice(&line);
                last.fetch_max(start.elapsed().as_millis() as u64, Ordering::Relaxed);
                line.clear();
            }
        });
        (handle, buffer)
    };
    let (out_handle, out) = reader(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let (err_handle, err) = reader(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait().expect("wait for the child") {
            break (Some(status), false);
        }
        let over = match limit {
            Limit::Total(d) => start.elapsed() > d,
            Limit::Idle(d) => start.elapsed().saturating_sub(Duration::from_millis(last.load(Ordering::Relaxed))) > d,
        };
        if over {
            #[cfg(unix)]
            // SAFETY: a signal to the process group this function created for the child.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            break (None, true);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // The readers end when the last holder of the pipes does; a descendant
    // that left the group could hold them, so they get a bounded wait.
    let waited = Instant::now();
    while !(out_handle.is_finished() && err_handle.is_finished()) && waited.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let drained = out_handle.is_finished() && err_handle.is_finished();
    if !drained {
        #[cfg(unix)]
        // SAFETY: a signal to the process group this function created for the child.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
    }
    let take = |b: &Arc<Mutex<Vec<u8>>>| String::from_utf8_lossy(&b.lock().unwrap()).into_owned();
    Some(Ran {
        stdout: take(&out),
        stderr: take(&err),
        // Output still arriving after the grace is not all of it, whatever the exit code said.
        success: drained && status.is_some_and(|s| s.success()),
        code: status.and_then(|s| s.code()),
        timed_out,
    })
}

/// What one build and run of the emitted program produced.
pub enum Exec {
    /// It ran to its end, once per run asked for: each output holds one
    /// `FZ <id> <JSON array | PANIC message>` line per cell.
    Ran(Vec<String>),
    /// It did not build (or, on Ruby and TypeScript, load; on Go, start):
    /// the errors attributed to the code that has them, and the ones no
    /// probe owns.
    Build { owned: Vec<(Owner, String)>, outside: Vec<String> },
    /// It started, and stopped before its end (a crash, a limit): its output so far.
    Crash { stdout: String, message: String },
    /// It built only once the cells whose code did not build were taken out
    /// of the emitted source (Go and TypeScript, `take_out_cells`): their errors, and what the
    /// program of the other cells then did. One emit settles every build
    /// error, where each wave of the compiler's errors would cost an emit.
    Pruned { built: Vec<(Owner, String)>, then: Box<Exec> },
}

/// What an emit came to, in a few words.
fn describe_attempt(result: &Attempt) -> String {
    let exec = |e: &Exec| -> String {
        match e {
            Exec::Ran(runs) => format!("ran ({} runs)", runs.len()),
            Exec::Build { owned, outside } => format!("build: {} errors owned, {} not", owned.len(), outside.len()),
            Exec::Crash { .. } => "crash".into(),
            Exec::Pruned { .. } => "pruned".into(),
        }
    };
    let after = |e: &Exec| -> String {
        match e {
            Exec::Pruned { built, then } => {
                let cells: std::collections::BTreeSet<_> = built.iter().map(|(o, _)| format!("{o:?}")).collect();
                format!("{} cells pruned for build errors, then {}", cells.len(), exec(then))
            }
            e => exec(e),
        }
    };
    match result {
        Attempt::Refused { owned, outside } => format!("refused: {} errors owned, {} not", owned.len(), outside.len()),
        Attempt::RefusedThen { owned, then } => {
            let cells: std::collections::BTreeSet<_> = owned.iter().map(|(o, _)| format!("{o:?}")).collect();
            format!("{} cells refused and taken out of the tree, then {}", cells.len(), after(then))
        }
        Attempt::Exec(e) => after(e),
    }
}

/// A target: how its emitted program is built and run.
pub trait Target {
    fn name(&self) -> &'static str;
    fn build_target(&self) -> BuildTarget;
    /// Whether the emitted app carries a runner per cell, which calls the
    /// cell on its tuples written as the target's literals. A target whose
    /// driver can write the tuples' Ruby literals itself does without: the
    /// runners are most of the app the emit reads.
    fn runners(&self) -> bool {
        true
    }
    /// `None` once `prerequisite::missing` said why it cannot run here.
    /// `expected` holds each cell's tuples, for a driver without runners.
    fn run(&self, emitted: &Path, probes: &[&Probe], expected: &BTreeMap<usize, Expected>) -> Option<Exec>;
    /// Takes the cells `ids` out of an emitted tree, so that the tree an emit
    /// with refusals wrote can be built without emitting again; false when
    /// this target cannot (the caller then emits again).
    fn take_out(&self, _emitted: &Path, _ids: &std::collections::BTreeSet<usize>) -> bool {
        false
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Ok,
    Refused(String),
    Build(String),
    Panic(String),
    Wrong { want: Vec<String>, got: Vec<String> },
    /// Runs of the same program answered differently.
    Unstable(Vec<Vec<String>>),
}

impl Verdict {
    pub fn kind(&self) -> &'static str {
        match self {
            Verdict::Ok => "ok",
            Verdict::Refused(_) => "refused",
            Verdict::Build(_) => "build",
            Verdict::Panic(_) => "panic",
            Verdict::Wrong { .. } => "wrong",
            Verdict::Unstable(_) => "unstable",
        }
    }

    fn silent(&self) -> bool {
        !matches!(self, Verdict::Ok | Verdict::Refused(_))
    }
}

pub struct Outcome {
    pub probes: Vec<Probe>,
    pub expected: BTreeMap<usize, Expected>,
    pub verdicts: BTreeMap<usize, Verdict>,
    /// Cells the oracle answered on no tuple (CRuby in type; ActionView, for
    /// the view cells, without raising): not tested.
    pub dropped: Vec<String>,
}

/// One emit, build and run of these cells.
enum Attempt {
    /// Analysis or emit reported errors: owned by cells, and the ones no cell owns.
    Refused { owned: Vec<(Owner, String)>, outside: Vec<String> },
    /// Refused cells only, taken out of the tree the emit wrote (`Target::take_out`),
    /// and what the program of the other cells then did.
    RefusedThen { owned: Vec<(Owner, String)>, then: Exec },
    Exec(Exec),
}

fn attempt(
    target: &dyn Target,
    active: &[&Probe],
    expected: &BTreeMap<usize, Expected>,
    budget: &mut usize,
) -> Option<Attempt> {
    assert!(
        *budget > 0,
        "{}: ROUNDHOUSE_PROBES_ATTEMPTS emits used up; {} cells were still being settled",
        target.name(),
        active.len()
    );
    *budget -= 1;
    let (overlay, ranges) = timed("compose", || compose(active, expected, target.runners()));
    let (emitted, app, errors) = timed("emit", || overlay.emit_with_app(target.build_target()));
    if !errors.is_empty() {
        let article = Regex::new(r"app/models/article\.rb:(\d+):").unwrap();
        let mut owned = Vec::new();
        let mut outside = Vec::new();
        for d in &errors {
            let rendered = d.render(&app.sources);
            let owner = article.captures(&rendered).and_then(|c| {
                let line: usize = c[1].parse().unwrap();
                ranges.iter().find(|(a, b, _)| (*a..=*b).contains(&line)).map(|(_, _, o)| *o)
            });
            match owner {
                Some(owner) => owned.push((owner, rendered)),
                None => outside.push(rendered),
            }
        }
        let ids: std::collections::BTreeSet<usize> =
            owned.iter().filter_map(|(o, _)| if let Owner::Probe(id) = o { Some(*id) } else { None }).collect();
        let cells_only = !owned.is_empty()
            && outside.is_empty()
            && owned.iter().all(|(o, _)| matches!(o, Owner::Probe(_)));
        if cells_only && target.take_out(&emitted, &ids) {
            let rest: Vec<&Probe> = active.iter().filter(|p| !ids.contains(&p.id)).copied().collect();
            let then = timed("target", || target.run(&emitted, &rest, expected))?;
            let result = Attempt::RefusedThen { owned, then };
            if times_on() {
                ATTEMPTS.lock().unwrap().push(format!("{} cells: {}", active.len(), describe_attempt(&result)));
            }
            return Some(result);
        }
        let result = Attempt::Refused { owned, outside };
        if times_on() {
            ATTEMPTS.lock().unwrap().push(format!("{} cells: {}", active.len(), describe_attempt(&result)));
        }
        return Some(result);
    }
    let result = timed("target", || target.run(&emitted, active, expected)).map(Attempt::Exec)?;
    if times_on() {
        ATTEMPTS.lock().unwrap().push(format!("{} cells: {}", active.len(), describe_attempt(&result)));
    }
    Some(result)
}

/// Verdicts for owned errors: a cell's own, or every active cell of the
/// type whose encoder has the error.
fn blame(owned: Vec<(Owner, String)>, active: &[&Probe], make: fn(String) -> Verdict) -> Vec<(usize, Verdict)> {
    let mut out = Vec::new();
    for (owner, message) in owned {
        match owner {
            Owner::Probe(id) => out.push((id, make(message))),
            Owner::Encoder(t) => {
                for p in active.iter().filter(|p| p.ret == t) {
                    out.push((p.id, make(format!("encoder fz_enc_{}: {message}", t.code()))));
                }
            }
        }
    }
    out
}

fn printed_answers(stdout: &str) -> BTreeMap<usize, String> {
    let mut printed = BTreeMap::new();
    for line in stdout.lines() {
        let Some(rest) = line.strip_prefix("FZ ") else { continue };
        let Some((id, answer)) = rest.split_once(' ') else { continue };
        if let Ok(id) = id.parse() {
            printed.insert(id, answer.to_string());
        }
    }
    printed
}

/// What the failure of `set` attributes to cells; an error no cell owns is
/// found by halving the set until one cell carries it alone. `None` once a
/// prerequisite went missing midway (`prerequisite::missing` said which).
fn failures(
    target: &dyn Target,
    set: &[&Probe],
    expected: &BTreeMap<usize, Expected>,
    result: Attempt,
    budget: &mut usize,
) -> Option<Vec<(usize, Verdict)>> {
    let (owned, outside, make): (_, _, fn(String) -> Verdict) = match result {
        Attempt::Exec(Exec::Pruned { built, .. }) => return Some(blame(built, set, Verdict::Build)),
        Attempt::RefusedThen { owned, .. } => return Some(blame(owned, set, Verdict::Refused)),
        Attempt::Refused { owned, outside } => (owned, outside, Verdict::Refused),
        Attempt::Exec(Exec::Build { owned, outside }) => (owned, outside, Verdict::Build),
        Attempt::Exec(Exec::Crash { stdout, message }) => {
            let printed = printed_answers(&stdout);
            let Some(culprit) = set.iter().find(|p| !printed.contains_key(&p.id)) else {
                panic!("{}: the program crashed after every cell of this set answered: {message}", target.name())
            };
            return Some(vec![(culprit.id, Verdict::Panic(format!("the program stopped here: {message}")))]);
        }
        Attempt::Exec(Exec::Ran(_)) => return Some(Vec::new()),
    };
    if !owned.is_empty() {
        return Some(blame(owned, set, make));
    }
    let message = outside.join("\n");
    if set.len() == 1 {
        return Some(vec![(set[0].id, make(format!("no cell owns the error; this cell alone has it: {message}")))]);
    }
    let (left, right) = set.split_at(set.len() / 2);
    for half in [left, right] {
        let result = attempt(target, half, expected, budget)?;
        if !matches!(result, Attempt::Exec(Exec::Ran(_))) {
            return failures(target, half, expected, result, budget);
        }
    }
    let cells: Vec<&str> = set.iter().map(|p| p.cell.as_str()).collect();
    panic!(
        "{}: these {} cells fail together and each half passes alone:\n{}\n\n{message}",
        target.name(),
        cells.len(),
        cells.join("\n")
    );
}

/// One cell per type that only returns its parameter: the scaffold (the
/// encoders, a runner, the signatures, the controller call, the driver) with
/// nothing else in it. If these do not build and answer, no verdict on a real
/// cell would mean anything. They are called with the type's values
/// other than `nil`, `[]` and `{}`: how a target types an empty literal or a
/// nil argument is the table's business (Go does not build it), not the
/// scaffold's.
fn controls() -> Vec<Probe> {
    Ty::ALL
        .iter()
        .map(|&t| Probe {
            id: control_id(t),
            cell: format!("control:{}", t.code()),
            params: vec![("a0".into(), t)],
            ret: t,
            body: vec!["a0".into()],
            tuples: t
                .values()
                .iter()
                .filter(|v| !matches!(**v, "nil" | "[]" | "{}"))
                .map(|v| vec![v.to_string()])
                .collect(),
        })
        .collect()
}

/// The id of the control of type `t` (`controls`), which the literal cells'
/// argument form calls.
fn control_id(t: Ty) -> usize {
    1_000_000 + Ty::ALL.iter().position(|&x| x == t).expect("a type of the table")
}

/// Run the table on `target`: CRuby first; then emit, drop the cells that are
/// refused, do not build or crash, and again, until the program runs to its
/// end; then compare. The scaffold's controls run with the cells (an emit of
/// their own would cost a whole emit), and must all have answered at the end.
pub fn run(target: &dyn Target) -> Option<Outcome> {
    let mut probes = matrix();
    // A filter that selects only view cells is the view test's (`run_views`).
    if probes.is_empty() && !view_matrix().is_empty() {
        return None;
    }
    assert!(!probes.is_empty(), "ROUNDHOUSE_PROBES matches no cell of the table");
    let controls = controls();
    let expected = timed("oracle", || cruby(&[probes.clone(), controls.clone()].concat()))?;
    // A control is an identity, so CRuby answers every one of its values: a
    // value it drops is an encoder (ENCODERS) or a type's values gone wrong,
    // and would leave every cell of that type without that value, unseen.
    let unanswered: Vec<String> = controls
        .iter()
        .filter(|c| expected.get(&c.id).is_none_or(|e| e.tuples.len() != c.tuples.len()))
        .map(|c| format!("{} (answered {:?})", c.cell, expected.get(&c.id).map(|e| &e.tuples)))
        .collect();
    assert!(
        unanswered.is_empty(),
        "CRuby does not answer every value of these controls: an encoder (ENCODERS) or a type's values are broken:\n{}",
        unanswered.join("\n")
    );
    let dropped: Vec<String> =
        probes.iter().filter(|p| !expected.contains_key(&p.id)).map(|p| p.cell.clone()).collect();
    probes.retain(|p| expected.contains_key(&p.id));
    let mut budget = match std::env::var("ROUNDHOUSE_PROBES_ATTEMPTS") {
        Ok(s) if !s.is_empty() => s.parse().unwrap_or_else(|_| panic!("ROUNDHOUSE_PROBES_ATTEMPTS={s:?}: not a number")),
        _ => 400,
    };
    probes.extend(controls.iter().cloned());
    let mut verdicts: BTreeMap<usize, Verdict> = BTreeMap::new();
    // Each round settles at least one cell, so the loop ends; `budget` bounds the emits.
    loop {
        let mut active: Vec<&Probe> = probes.iter().filter(|p| !verdicts.contains_key(&p.id)).collect();
        if active.is_empty() {
            break;
        }
        let mut result = attempt(target, &active, &expected, &mut budget)?;
        // The cells refused, then those pruned for build errors, are settled; the rest ran.
        if let Attempt::RefusedThen { owned, then } = result {
            for (id, v) in blame(owned, &active, Verdict::Refused) {
                verdicts.entry(id).or_insert(v);
            }
            active.retain(|p| !verdicts.contains_key(&p.id));
            result = Attempt::Exec(then);
        }
        if let Attempt::Exec(Exec::Pruned { built, then }) = result {
            for (id, v) in blame(built, &active, Verdict::Build) {
                verdicts.entry(id).or_insert(v);
            }
            active.retain(|p| !verdicts.contains_key(&p.id));
            result = Attempt::Exec(*then);
        }
        let outputs = match result {
            Attempt::Exec(Exec::Ran(outputs)) => outputs,
            other => {
                // `None`: a prerequisite went missing midway, as for `attempt` above.
                let settled = failures(target, &active, &expected, other, &mut budget)?;
                assert!(!settled.is_empty(), "{}: a failed round settled no cell", target.name());
                for (id, v) in settled {
                    verdicts.entry(id).or_insert(v);
                }
                continue;
            }
        };
        verdicts.extend(compare(&active, &expected, &outputs));
        break;
    }
    // Every control answered (right or wrong: a wrong identity is a finding of
    // the table, as Go's nil for "" in a String? is); one that was refused, did
    // not build or panicked is the scaffold broken, and no verdict would mean
    // anything.
    let broken: Vec<String> = controls
        .iter()
        .filter(|c| !matches!(verdicts[&c.id], Verdict::Ok | Verdict::Wrong { .. } | Verdict::Unstable(_)))
        .map(|c| format!("{}: {:?}", c.cell, verdicts[&c.id]))
        .collect();
    assert!(broken.is_empty(), "{}: the probe scaffold does not answer:\n{}", target.name(), broken.join("\n"));
    probes.retain(|p| p.id < 1_000_000);
    verdicts.retain(|id, _| *id < 1_000_000);
    Some(Outcome { probes, expected, verdicts, dropped })
}

/// Whether two encoded answers agree: as Strings, or, for a Float (`f:`), as
/// the numbers they print, so that a cell of Float arithmetic is judged on
/// its value and `Float#to_s` on the cells that print it (`any.to_s(f)`,
/// `interp(f)`).
fn same_answer(want: &str, got: &str) -> bool {
    if want == got {
        return true;
    }
    match (want.strip_prefix("f:"), got.strip_prefix("f:")) {
        (Some(w), Some(g)) => matches!((w.parse::<f64>(), g.parse::<f64>()), (Ok(w), Ok(g)) if w == g),
        _ => false,
    }
}

/// Each answer the same as CRuby's but for the order of its entries (`h:b=0;a=-2;` for `h:a=-2;b=0;`): what a target
/// that leaves the order undefined may answer, where a changed value may not.
pub fn same_up_to_order(want: &[String], got: &[String]) -> bool {
    let entries = |a: &str| -> Option<(String, Vec<String>)> {
        let (kind, rest) = a.split_once(':')?;
        let mut parts: Vec<String> = rest.split(';').map(String::from).collect();
        parts.sort();
        Some((kind.to_string(), parts))
    };
    want.len() == got.len()
        && want.iter().zip(got).all(|(w, g)| same_answer(w, g) || entries(w).is_some_and(|e| Some(e) == entries(g)))
}

fn compare(active: &[&Probe], expected: &BTreeMap<usize, Expected>, outputs: &[String]) -> BTreeMap<usize, Verdict> {
    let runs: Vec<BTreeMap<usize, String>> = outputs.iter().map(|o| printed_answers(o)).collect();
    let mut out = BTreeMap::new();
    for p in active {
        let want = &expected[&p.id].answers;
        let seen: Vec<Option<&String>> = runs.iter().map(|r| r.get(&p.id)).collect();
        let failed = seen.iter().find(|a| a.is_none_or(|a| a.starts_with("PANIC")));
        let verdict = if let Some(&failed) = failed.filter(|_| seen.windows(2).any(|w| w[0] != w[1])) {
            // A run that panicked is a panic even when the others answered: `varying` accepts only answers.
            Verdict::Panic(failed.cloned().unwrap_or_else(|| "no answer printed on one run".into()))
        } else if seen.windows(2).any(|w| w[0] != w[1]) {
            Verdict::Unstable(seen.iter().map(|a| vec![a.cloned().unwrap_or_else(|| "-".into())]).collect())
        } else {
            match seen.first().copied().flatten() {
                None => Verdict::Panic("no answer printed".into()),
                Some(a) if a.starts_with("PANIC") => Verdict::Panic(a.clone()),
                Some(a) => match serde_json::from_str::<Vec<String>>(a) {
                    Ok(got) if got.len() == want.len() && want.iter().zip(&got).all(|(w, g)| same_answer(w, g)) => {
                        Verdict::Ok
                    }
                    Ok(got) => Verdict::Wrong { want: want.clone(), got },
                    Err(_) => Verdict::Wrong { want: want.clone(), got: vec![a.clone()] },
                },
            }
        };
        out.insert(p.id, verdict);
    }
    out
}

/// A family of failing cells (`*` matches any run of characters) and why it
/// fails: the reason every silent line of the ledger must have.
pub struct Known {
    pub cells: &'static str,
    pub why: &'static str,
}

pub const fn known(cells: &'static str, why: &'static str) -> Known {
    Known { cells, why }
}

/// `*` matches any run of characters; nothing else is special.
pub fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if text.len() < first.len() + last.len() || !text.starts_with(first) || !text.ends_with(last) {
        return false;
    }
    let mut rest = &text[first.len()..text.len() - last.len()];
    for middle in &parts[1..parts.len() - 1] {
        match rest.find(middle) {
            Some(at) => rest = &rest[at + middle.len()..],
            None => return false,
        }
    }
    true
}

fn ledger_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/differential_probes/{name}.ledger"))
}

const LEDGER_HEADER: &str = "\
# Every cell of tests/differential_probes.rs that does not answer as CRuby on this target,
# one per line: <kind>\\t<cell>, and for `wrong` \\t<the tuples it answers wrong on>.
# Kinds: refused (an error diagnostic: the honest boundary), build, panic, wrong, unstable
# (runs answered differently), varying (an order the target leaves undefined: a wrong or
# unstable answer accepted, a build, panic or refusal not), dropped (CRuby answered on no
# tuple: not tested). Rewritten by ROUNDHOUSE_PROBES_BLESS=1 on a run of the whole table;
# a change here is a change in what this target does with Ruby.
";

/// The test: run the table on `target`, compare every cell that is not ok
/// with the target's ledger (`tests/differential_probes/<target>.ledger`),
/// and require a reason in `known` for every cell that fails silently.
/// `varying` names cells whose order the target leaves undefined.
pub fn check(target: &dyn Target, known: &[Known], varying: &[&str]) {
    let start = Instant::now();
    let Some(outcome) = run(target) else { return };
    print_times(target.name(), start.elapsed());
    judge(target.name(), LEDGER_HEADER, &outcome, known, varying);
}

/// A run's verdicts held to the ledger `tests/differential_probes/<name>.ledger`
/// (`header` heads it when blessed), with a reason in `known` for every cell
/// that fails silently.
fn judge(name: &str, header: &str, outcome: &Outcome, known: &[Known], varying: &[&str]) {
    report(name, outcome);
    let filtered = std::env::var("ROUNDHOUSE_PROBES").is_ok_and(|f| !f.is_empty());
    let by_id: BTreeMap<usize, &Probe> = outcome.probes.iter().map(|p| (p.id, p)).collect();
    // cell -> (kind, detail); the detail of `wrong` is the tuples it answers wrong on.
    let mut actual: BTreeMap<String, (&str, String)> = BTreeMap::new();
    for (id, verdict) in &outcome.verdicts {
        let cell = &by_id[id].cell;
        let order_only = match verdict {
            Verdict::Ok => true,
            Verdict::Wrong { want, got } => same_up_to_order(want, got),
            Verdict::Unstable(runs) => runs.iter().all(|run| {
                run.first()
                    .and_then(|a| serde_json::from_str::<Vec<String>>(a).ok())
                    .is_some_and(|got| same_up_to_order(&outcome.expected[id].answers, &got))
            }),
            _ => false,
        };
        let entry = if order_only && varying.iter().any(|v| glob(v, cell)) {
            ("varying", String::new())
        } else if let Verdict::Wrong { want, got } = verdict {
            ("wrong", wrong_tuples(&outcome.expected[id].tuples, want, got))
        } else {
            (verdict.kind(), String::new())
        };
        if entry.0 != "ok" {
            actual.insert(cell.clone(), entry);
        }
    }
    for cell in &outcome.dropped {
        actual.insert(cell.clone(), ("dropped", String::new()));
    }
    let path = ledger_path(name);
    if std::env::var("ROUNDHOUSE_PROBES_BLESS").is_ok_and(|b| b == "1") {
        assert!(!filtered, "ROUNDHOUSE_PROBES_BLESS rewrites the whole ledger: unset ROUNDHOUSE_PROBES");
        let mut text = String::from(header);
        for (cell, (kind, detail)) in &actual {
            match detail.is_empty() {
                true => writeln!(text, "{kind}\t{cell}"),
                false => writeln!(text, "{kind}\t{cell}\t{detail}"),
            }
            .unwrap();
        }
        std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir tests/differential_probes");
        std::fs::write(&path, text).expect("write the ledger");
        return;
    }
    let ran: std::collections::BTreeSet<&str> =
        outcome.probes.iter().map(|p| p.cell.as_str()).chain(outcome.dropped.iter().map(|c| c.as_str())).collect();
    let describe_cell = |cell: &str, kind: &str| {
        by_id
            .values()
            .find(|p| p.cell == cell)
            .filter(|_| kind != "dropped" && kind != "refused")
            .map(|p| describe(p, &outcome.expected[&p.id], &outcome.verdicts[&p.id]))
            .unwrap_or_default()
    };
    let changed =
        ledger_differences(&actual, &std::fs::read_to_string(&path).unwrap_or_default(), &ran, filtered, &describe_cell);
    let silent: Vec<&String> =
        actual.iter().filter(|(_, (k, _))| !matches!(*k, "refused" | "dropped")).map(|(c, _)| c).collect();
    let unexplained: Vec<&String> = silent.iter().copied().filter(|c| !known.iter().any(|k| glob(k.cells, c))).collect();
    let stale: Vec<&str> = if filtered {
        Vec::new()
    } else {
        known.iter().filter(|k| !silent.iter().any(|c| glob(k.cells, c))).map(|k| k.cells).collect()
    };
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (kind, _) in actual.values() {
        *counts.entry(*kind).or_default() += 1;
    }
    let shown: Vec<&String> = changed.iter().take(40).collect();
    assert!(
        changed.is_empty() && unexplained.is_empty() && stale.is_empty(),
        "{}: {counts:?} of {} cells\n\n\
         {} cell(s) differ from {} (first {}):\n{}\n\n\
         failing cells with no reason in KNOWN ({}): {}\nKNOWN lines that would cover them:\n{}\n\n\
         KNOWN entries with no failing cell left (remove them):\n{}\n\n\
         A change that is intended: ROUNDHOUSE_PROBES_BLESS=1 on the whole table rewrites the ledger.",
        name,
        ran.len(),
        changed.len(),
        path.display(),
        shown.len(),
        shown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n"),
        unexplained.len(),
        unexplained.iter().take(10).map(|c| c.as_str()).collect::<Vec<_>>().join(", "),
        suggest(outcome, &unexplained).join("\n"),
        stale.join("\n"),
    );
}

/// How a run differs from its ledger, one entry per difference; none when they
/// agree. `actual` maps every cell that is not ok to its kind and, for `wrong`,
/// the tuples it answers wrong on; `ran` holds every cell of the run. Under a
/// filter, a ledger line for a cell outside the run is no difference.
/// `describe_cell(cell, kind)` adds what the run saw to a changed cell.
pub fn ledger_differences(
    actual: &BTreeMap<String, (&str, String)>,
    ledger: &str,
    ran: &std::collections::BTreeSet<&str>,
    filtered: bool,
    describe_cell: &dyn Fn(&str, &str) -> String,
) -> Vec<String> {
    let mut changed = Vec::new();
    let mut recorded: BTreeMap<String, (String, String)> = BTreeMap::new();
    for line in ledger.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.splitn(3, '\t');
        let (Some(kind), Some(cell)) = (fields.next(), fields.next()) else {
            changed.push(format!("a ledger line without a tab: {line:?}"));
            continue;
        };
        let detail = fields.next().unwrap_or("").to_string();
        if !ran.contains(cell) {
            if !filtered {
                changed.push(format!("a ledger line for no cell of the table: {line:?}"));
            }
            continue;
        }
        if recorded.insert(cell.to_string(), (kind.to_string(), detail)).is_some() {
            changed.push(format!("a cell twice in the ledger: {cell}"));
        }
    }
    let show = |(kind, detail): (&str, &str)| if detail.is_empty() { kind.to_string() } else { format!("{kind} on {detail}") };
    for (cell, (kind, detail)) in actual {
        match recorded.get(cell) {
            Some((k, d)) if k.as_str() == *kind && d == detail => {}
            was => {
                let was = was.map_or("ok".to_string(), |(k, d)| show((k.as_str(), d.as_str())));
                let description = describe_cell(cell, kind);
                changed.push(format!("{was} -> {}: {cell}\n{description}", show((*kind, detail.as_str()))));
            }
        }
    }
    for (cell, (kind, detail)) in &recorded {
        if !actual.contains_key(cell) {
            changed.push(format!("{} -> ok: {cell}", show((kind.as_str(), detail.as_str()))));
        }
    }
    changed
}

/// `known` lines for `cells`, as few as can be: a greedy cover by
/// `<production>#*`, `<type>:*#<context>`, `<type>:*` and `*#<context>`, each
/// allowed only where every cell it matches that is not refused fails; then
/// the cells no such line covers, one by one.
fn suggest(outcome: &Outcome, cells: &[&String]) -> Vec<String> {
    let live: Vec<(&str, bool, bool)> = outcome
        .probes
        .iter()
        .filter_map(|p| match outcome.verdicts.get(&p.id) {
            Some(Verdict::Refused(_)) | None => None,
            Some(v) => Some((p.cell.as_str(), v.silent(), cells.iter().any(|c| c.as_str() == p.cell))),
        })
        .collect();
    let mut candidates: Vec<String> = Vec::new();
    for (cell, _, _) in &live {
        let ty = cell.split(':').next().unwrap_or("");
        let (production, context) = cell.rsplit_once('#').unwrap_or((cell, ""));
        candidates.extend([format!("{production}#*"), format!("{ty}:*#{context}"), format!("{ty}:*"), format!("*#{context}")]);
    }
    candidates.sort();
    candidates.dedup();
    let scored: Vec<(String, Vec<usize>)> = candidates
        .into_iter()
        .filter_map(|pattern| {
            let matched: Vec<usize> = (0..live.len()).filter(|&i| glob(&pattern, live[i].0)).collect();
            (!matched.is_empty() && matched.iter().all(|&i| live[i].1)).then_some((pattern, matched))
        })
        .collect();
    let mut uncovered: Vec<bool> = live.iter().map(|(_, _, wanted)| *wanted).collect();
    let mut lines = Vec::new();
    loop {
        let best = scored
            .iter()
            .map(|(pattern, matched)| (pattern, matched, matched.iter().filter(|&&i| uncovered[i]).count()))
            .filter(|(_, _, gain)| *gain > 0)
            .max_by_key(|(_, matched, gain)| (*gain, std::cmp::Reverse(matched.len())));
        let Some((pattern, matched, gain)) = best else { break };
        lines.push(format!("    known({pattern:?}, \"…\"), // {gain} cell(s)"));
        for &i in matched {
            uncovered[i] = false;
        }
    }
    lines.extend(live.iter().zip(&uncovered).filter(|(_, u)| **u).map(|((cell, _, _), _)| format!("    known({cell:?}, \"…\"),")));
    lines
}

/// The tuples a `wrong` cell answers wrong on, `(a, b) | (c, d)`; `*` when the
/// target answered another number of values than CRuby.
fn wrong_tuples(tuples: &[Vec<String>], want: &[String], got: &[String]) -> String {
    if want.len() != got.len() {
        return "*".into();
    }
    tuples
        .iter()
        .zip(want.iter().zip(got))
        .filter(|(_, (w, g))| !same_answer(w, g))
        .map(|(t, _)| format!("({})", t.join(", ")))
        .collect::<Vec<_>>()
        .join(" | ")
}

fn describe(probe: &Probe, expected: &Expected, verdict: &Verdict) -> String {
    let oracle = if probe.cell.starts_with(VIEW_CELL) { "ActionView" } else { "CRuby" };
    let detail = match verdict {
        Verdict::Wrong { want, got } if want.len() == got.len() => expected
            .tuples
            .iter()
            .zip(want.iter().zip(got))
            .filter(|(_, (w, g))| !same_answer(w, g))
            .map(|(t, (w, g))| format!("    ({}) {oracle} {w:?}, target {g:?}", t.join(", ")))
            .collect::<Vec<_>>()
            .join("\n"),
        Verdict::Wrong { want, got } => format!("    {oracle} {want:?}\n    target {got:?}"),
        Verdict::Unstable(runs) => format!("    runs answered {runs:?}"),
        Verdict::Build(m) | Verdict::Panic(m) | Verdict::Refused(m) => format!("    {}", m.lines().next().unwrap_or("")),
        Verdict::Ok => String::new(),
    };
    format!("{} [{}]\n{}{}", probe.cell, verdict.kind(), indent(&probe.source()), detail)
}

fn indent(src: &str) -> String {
    src.lines().map(|l| format!("    {l}\n")).collect()
}

/// `ROUNDHOUSE_PROBES_REPORT=<file>`: every cell as JSON. A `{target}` in
/// the name is replaced by the target's; otherwise the target's name goes
/// before the extension, so the three tests do not write one file.
fn report(name: &str, outcome: &Outcome) {
    let Some(path) = std::env::var("ROUNDHOUSE_PROBES_REPORT").ok().filter(|p| !p.is_empty()) else { return };
    let path = if path.contains("{target}") {
        path.replace("{target}", name)
    } else {
        match path.rsplit_once('.') {
            Some((stem, ext)) if !ext.contains('/') => format!("{stem}.{name}.{ext}"),
            _ => format!("{path}.{name}"),
        }
    };
    let cells: Vec<Value> = outcome
        .probes
        .iter()
        .map(|p| {
            let v = outcome.verdicts.get(&p.id);
            let e = &outcome.expected[&p.id];
            let (detail, got) = match v {
                Some(Verdict::Wrong { got, .. }) => (Value::Null, json!(got)),
                Some(Verdict::Unstable(runs)) => (Value::Null, json!(runs)),
                Some(Verdict::Build(m) | Verdict::Panic(m) | Verdict::Refused(m)) => (json!(m), Value::Null),
                _ => (Value::Null, Value::Null),
            };
            json!({
                "cell": p.cell, "verdict": v.map(|v| v.kind()), "src": p.source(),
                "tuples": e.tuples, "want": e.answers, "got": got, "detail": detail,
            })
        })
        .collect();
    let doc = json!({ "target": name, "cells": cells, "dropped_by_cruby": outcome.dropped });
    std::fs::write(&path, serde_json::to_vec_pretty(&doc).unwrap()).expect("write ROUNDHOUSE_PROBES_REPORT");
}

/// The last lines of a process's output, for a message.
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(5)..].join("\n")
}

/// The driver printed its last line and the process then exited cleanly: a shutdown that fails or hangs after
/// `FZ-DONE` is a crash of the run, not an answer.
fn finished(ran: &Ran) -> bool {
    ran.success && !ran.timed_out && ran.stdout.lines().any(|l| l == "FZ-DONE")
}

fn ran_or_timed_out(ran: &Ran, what: &str) {
    assert!(ran.success, "{what}{}:\n{}", if ran.timed_out { " timed out" } else { " failed" }, tail(&ran.stderr));
}

/// The Ruby target: the emitted tree booted as `emit_and_run::run_ruby`
/// boots it. A tree that does not load is a build failure: every syntax
/// error Prism finds in the emitted model, or the model's frame a load
/// error names. The driver is CRuby running the emitted app, so it calls
/// each cell on its tuples itself, in Ruby literals: the app carries no
/// runners.
pub struct Ruby;

impl Target for Ruby {
    fn name(&self) -> &'static str {
        "ruby"
    }

    fn build_target(&self) -> BuildTarget {
        BuildTarget::Ruby
    }

    fn runners(&self) -> bool {
        false
    }

    fn run(&self, emitted: &Path, probes: &[&Probe], expected: &BTreeMap<usize, Expected>) -> Option<Exec> {
        // A cell's calls in order, as its runner makes them: the first that
        // raises makes the cell a panic.
        let mut driver = String::from(
            "# encoding: utf-8\n$stdout.sync = true\nrequire File.expand_path(\"main\", Dir.pwd)\nMain.configure_default_adapter!\n\
             require \"json\"\nputs \"FZ-LOADED\"\n\
             def fz_cell(id)\n  puts \"FZ #{id} #{JSON.generate(yield)}\"\n\
             rescue Exception => e\n  puts \"FZ #{id} PANIC #{e.class}: #{e.message[0, 200].inspect}\"\nend\n",
        );
        for p in probes {
            let calls: Vec<String> = expected[&p.id]
                .tuples
                .iter()
                .map(|t| format!("Article.{}(Article.fz_{}({}))", p.ret.encoder(), p.id, t.join(", ")))
                .collect();
            let _ = writeln!(driver, "fz_cell({}) {{ [{}] }}", p.id, calls.join(", "));
        }
        driver.push_str("puts \"FZ-DONE\"\n");
        std::fs::write(emitted.join("differential_probes.rb"), driver).expect("write the Ruby driver");
        let mut command = emit_and_run::ruby();
        command.args(["-W0", "differential_probes.rb"]).current_dir(emitted).env("BLOG_DB", ":memory:");
        let ran = timed("ruby run", || run_within(command, run_limit()))?;
        if finished(&ran) {
            return Some(Exec::Ran(vec![ran.stdout]));
        }
        if ran.stdout.lines().any(|l| l == "FZ-LOADED") {
            let message = if ran.timed_out { "no output within the idle limit".to_string() } else { tail(&ran.stderr) };
            return Some(Exec::Crash { stdout: ran.stdout, message });
        }
        let model = emitted.join(MODEL);
        let definition = Regex::new(r"^\s*def\s+(?:self\.)?(?P<name>\w+[?!=]?)").unwrap();
        let mut prism = emit_and_run::ruby();
        prism
            .args(["-rprism", "-e", "Prism.parse_file(ARGV[0]).errors.each { |e| puts \"#{e.location.start_line}\\t#{e.message}\" }"])
            .arg(&model);
        let syntax = timed("ruby prism", || run_within(prism, build_limit()))?;
        let mut mentions: Vec<(std::path::PathBuf, usize, String)> = syntax
            .stdout
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .filter_map(|(line, message)| Some((model.clone(), line.parse().ok()?, format!("article.rb:{line}: {message}"))))
            .collect();
        if mentions.is_empty() {
            let frame = Regex::new(r"(?m)^.*app/models/article\.rb:(\d+):in.*$").unwrap();
            if let Some(c) = frame.captures(&ran.stderr) {
                mentions.push((model.clone(), c[1].parse().unwrap(), c[0].trim().to_string()));
            }
        }
        let (owned, mut outside) = attribute(mentions.into_iter(), &definition);
        if owned.is_empty() && outside.is_empty() {
            outside.push(if ran.timed_out { "timed out while loading".into() } else { tail(&ran.stderr) });
        }
        Some(Exec::Build { owned, outside })
    }
}

/// Go: a test file beside the emitted package calls each runner. Go leaves
/// a map's iteration order undefined and varies it per run, so the test
/// binary runs three times and a cell whose answers differ is unstable.
pub struct Go;

impl Target for Go {
    fn name(&self) -> &'static str {
        "go"
    }

    fn build_target(&self) -> BuildTarget {
        BuildTarget::Go
    }

    fn take_out(&self, emitted: &Path, ids: &std::collections::BTreeSet<usize>) -> bool {
        prune() && take_out_cells(emitted, &GO_LAYOUT, ids, &std::collections::BTreeSet::new())
    }

    fn run(&self, emitted: &Path, probes: &[&Probe], _expected: &BTreeMap<usize, Expected>) -> Option<Exec> {
        let write_driver = |probes: &[&Probe]| {
            let mut cases = String::new();
            for p in probes {
                let _ = writeln!(cases, "\t\t{{{0}, func() interface{{}} {{ return Article_fz_run_{0}() }}}},", p.id);
            }
            let driver = format!(
            "package v2\n\nimport (\n\t\"encoding/json\"\n\t\"fmt\"\n\t\"testing\"\n)\n\n\
             func TestDifferentialProbes(t *testing.T) {{\n\tfmt.Println(\"FZ-LOADED\")\n\
             \tcases := []struct {{\n\t\tid  int\n\t\trun func() interface{{}}\n\t}}{{\n{cases}\t}}\n\
             \tfor _, c := range cases {{\n\t\tfunc() {{\n\t\t\tdefer func() {{\n\t\t\t\tif r := recover(); r != nil {{\n\
             \t\t\t\t\tfmt.Printf(\"FZ %d PANIC %q\\n\", c.id, fmt.Sprint(r))\n\t\t\t\t}}\n\t\t\t}}()\n\
             \t\t\tb, err := json.Marshal(c.run())\n\t\t\tif err != nil {{\n\t\t\t\tfmt.Printf(\"FZ %d PANIC %q\\n\", c.id, err.Error())\n\t\t\t\treturn\n\t\t\t}}\n\
             \t\t\tfmt.Printf(\"FZ %d %s\\n\", c.id, b)\n\t\t}}()\n\t}}\n\tfmt.Println(\"FZ-DONE\")\n}}\n"
            );
            std::fs::write(emitted.join("app/v2/differential_probes_test.go"), driver).expect("write the Go driver");
        };
        write_driver(probes);
        let mut tidy = Command::new("go");
        tidy.args(["mod", "tidy"]).current_dir(emitted);
        ran_or_timed_out(&timed("go mod tidy", || run_within(tidy, build_limit()))?, "go mod tidy");
        let error = Regex::new(r"(?m)^\s*(?:\S*?/)?app/v2/([\w.]+\.go):(\d+)(?::\d+)?:?\s?(.*)$").unwrap();
        let definition = Regex::new(r"^func (?:\([^)]*\) )?(?P<name>\w+)\(").unwrap();
        let attribute_go = |text: &str| {
            let mentions = error.captures_iter(text).map(|c| {
                (emitted.join("app/v2").join(&c[1]), c[2].parse().unwrap(), format!("{}:{}: {}", &c[1], &c[2], &c[3]))
            });
            attribute(mentions, &definition)
        };
        // The compiler reports in waves (syntax, then types, then `go test`'s
        // vet), each wave a new emit if the cells it names left by emitting
        // again. Instead their functions leave the emitted source, and it is
        // built again; anything else (an error no cell owns, an encoder's)
        // ends the pruning, and the round settles as a plain build failure.
        // `ROUNDHOUSE_PROBES_PRUNE=0` emits again after every wave.
        let prune = prune();
        let unused_import = Regex::new(r#"^article\.go:(\d+): "[^"]+" imported (?:as \w+ )?and not used$"#).unwrap();
        let mut live: Vec<&Probe> = probes.to_vec();
        let mut pruned: Vec<(Owner, String)> = Vec::new();
        loop {
            // `-gcflags=-e`: every compile error, not the first ten.
            let mut build = Command::new("go");
            build.args(["test", "-c", "-gcflags=-e", "-o", "differential_probes.test", "./app/v2/"]).current_dir(emitted);
            let built = timed("go test -c", || run_within(build, build_limit()))?;
            if built.success {
                break;
            }
            let all = format!("{}\n{}", built.stdout, built.stderr);
            let (owned, mut outside) = attribute_go(&all);
            if owned.is_empty() && outside.is_empty() {
                outside.push(if built.timed_out { "go build timed out".into() } else { tail(&all) });
            }
            let ids: std::collections::BTreeSet<usize> =
                owned.iter().filter_map(|(o, _)| if let Owner::Probe(id) = o { Some(*id) } else { None }).collect();
            // An import the model no longer uses (its only users were cells whose code
            // did not parse, or are gone) is no cell's error: its line leaves too.
            let unused: std::collections::BTreeSet<usize> =
                outside.iter().filter_map(|m| unused_import.captures(m).and_then(|c| c[1].parse().ok())).collect();
            let others = outside.iter().filter(|m| !unused_import.is_match(m)).count();
            // Only cells' errors, and each pass takes something out.
            let cells_only = owned.iter().all(|(o, _)| matches!(o, Owner::Probe(_)));
            let progress = live.iter().any(|p| ids.contains(&p.id)) || !unused.is_empty();
            let attempted = prune && others == 0 && cells_only && progress;
            let taken = attempted && take_out_cells(emitted, &GO_LAYOUT, &ids, &unused);
            if !taken && prune && times_on() {
                ATTEMPTS.lock().unwrap().push(format!(
                    "  (pruning stops: {} errors owned, cells only {cells_only}, {others} not owned, {} unused imports, progress {progress}, \
                     source not read as expected {}; first not owned: {:?})",
                    owned.len(),
                    unused.len(),
                    attempted,
                    outside.iter().find(|m| !unused_import.is_match(m)).map(|m| m.chars().take(200).collect::<String>()),
                ));
            }
            pruned.extend(owned);
            if !taken {
                return Some(Exec::Build { owned: pruned, outside });
            }
            live.retain(|p| !ids.contains(&p.id));
            write_driver(&live);
        }
        let wrap = |exec: Exec, pruned: Vec<(Owner, String)>| {
            if pruned.is_empty() { exec } else { Exec::Pruned { built: pruned, then: Box::new(exec) } }
        };
        let mut outputs = Vec::new();
        for _ in 0..3 {
            let mut test = Command::new(emitted.join("differential_probes.test"));
            test.args(["-test.run", "^TestDifferentialProbes$", "-test.v"]).current_dir(emitted.join("app/v2"));
            let ran = timed("go run", || run_within(test, run_limit()))?;
            if finished(&ran) {
                outputs.push(ran.stdout);
                continue;
            }
            let all = format!("{}\n{}", ran.stdout, ran.stderr);
            if ran.stdout.lines().any(|l| l == "FZ-LOADED") {
                let message = if ran.timed_out { "no output within the idle limit".to_string() } else { tail(&all) };
                return Some(wrap(Exec::Crash { stdout: ran.stdout, message }, pruned));
            }
            // Stopped before the test started: package initialisation (a
            // module constant, say). Its frames name the code.
            let (owned, mut outside) = attribute_go(&all);
            if owned.is_empty() && outside.is_empty() {
                outside.push(tail(&all));
            }
            return Some(wrap(Exec::Build { owned, outside }, pruned));
        }
        Some(wrap(Exec::Ran(outputs), pruned))
    }
}

/// TypeScript: `tsx` strips the types without checking them, so what the
/// emitted JavaScript computes is what is compared. A module that does not
/// load is a build failure, at each `article.ts:<line>` its error names.
pub struct TypeScript;

impl Target for TypeScript {
    fn name(&self) -> &'static str {
        "typescript"
    }

    fn build_target(&self) -> BuildTarget {
        BuildTarget::Typescript
    }

    fn take_out(&self, emitted: &Path, ids: &std::collections::BTreeSet<usize>) -> bool {
        prune() && typescript_take_out(emitted, ids)
    }

    fn run(&self, emitted: &Path, probes: &[&Probe], _expected: &BTreeMap<usize, Expected>) -> Option<Exec> {
        link_node_modules(emitted)?;
        let write_driver = |probes: &[&Probe]| {
            let mut driver =
                String::from("import { Article } from \"./app/models/article.js\";\nconsole.log(\"FZ-LOADED\");\n");
            for p in probes {
                let _ = writeln!(
                    driver,
                    "try {{ console.log(`FZ {0} ${{JSON.stringify(Article.fz_run_{0}())}}`) }} catch (e) {{ console.log(`FZ {0} PANIC ${{JSON.stringify(String(e).slice(0, 200))}}`) }}",
                    p.id
                );
            }
            driver.push_str("console.log(\"FZ-DONE\");\n");
            std::fs::write(emitted.join("differential_probes.ts"), driver).expect("write the TypeScript driver");
        };
        let model = emitted.join(TYPESCRIPT_LAYOUT.model);
        let error = Regex::new(r"(?m)^.*app/models/article\.ts:(\d+):\d+.*$").unwrap();
        // A class member at the class's indentation, or a function at the top.
        let definition =
            Regex::new(r"^(?:  (?:static\s+)?(?:async\s+)?(?:get\s+|set\s+)?|(?:export\s+)?function\s+)(?P<name>[A-Za-z_$][\w$]*)\s*[(<]")
                .unwrap();
        let at = Regex::new(r"\[ERROR\] ([^\n]*)\n\s*\n\s*(?:\S*/)?app/models/article\.ts:(\d+):\d+:").unwrap();
        // A module that does not load names its cells' errors in waves, each wave
        // an emit if those cells left by emitting again. Instead their methods
        // leave the emitted model, and it is loaded again; anything else (an
        // error no cell owns, an encoder's) ends the pruning, and the round
        // settles as a plain build failure, as on Go.
        let mut live: Vec<&Probe> = probes.to_vec();
        let mut pruned: Vec<(Owner, String)> = Vec::new();
        let wrap = |exec: Exec, pruned: Vec<(Owner, String)>| {
            if pruned.is_empty() { exec } else { Exec::Pruned { built: pruned, then: Box::new(exec) } }
        };
        loop {
            write_driver(&live);
            let mut run = Command::new("npx");
            run.args(["tsx", "differential_probes.ts"]).current_dir(emitted);
            let ran = timed("tsx run", || run_within(run, run_limit()))?;
            if finished(&ran) {
                return Some(wrap(Exec::Ran(vec![ran.stdout]), pruned));
            }
            if ran.stdout.lines().any(|l| l == "FZ-LOADED") {
                let message = if ran.timed_out { "no output within the idle limit".to_string() } else { tail(&ran.stderr) };
                return Some(wrap(Exec::Crash { stdout: ran.stdout, message }, pruned));
            }
            // tsx shows the first five errors of a module that does not load, so each
            // wave of five cost an emit (25 emits, 494 s, on 7,309 cells). esbuild itself,
            // with no log limit, shows them all. Its errors name `article.ts:<line>` on
            // the line after the message.
            let mut esbuild = Command::new(emitted.join("node_modules/.bin/esbuild"));
            esbuild.args(["app/models/article.ts", "--log-limit=0", "--color=false", "--outfile=/dev/null"]).current_dir(emitted);
            let wave = timed("esbuild", || run_within(esbuild, build_limit()))
                .map(|r| {
                    at.captures_iter(&format!("{}\n{}", r.stdout, r.stderr))
                        .map(|c| (model.clone(), c[2].parse::<usize>().unwrap(), format!("article.ts:{}: {}", &c[2], &c[1])))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let (owned, mut outside) = if wave.is_empty() {
                let mentions = error
                    .captures_iter(&ran.stderr)
                    .map(|c| (model.clone(), c[1].parse().unwrap(), c[0].trim().to_string()));
                attribute(mentions, &definition)
            } else {
                attribute(wave.into_iter(), &definition)
            };
            if owned.is_empty() && outside.is_empty() {
                outside.push(if ran.timed_out { "timed out while loading".into() } else { tail(&ran.stderr) });
            }
            let ids: std::collections::BTreeSet<usize> =
                owned.iter().filter_map(|(o, _)| if let Owner::Probe(id) = o { Some(*id) } else { None }).collect();
            let cells_only = outside.is_empty() && owned.iter().all(|(o, _)| matches!(o, Owner::Probe(_)));
            let progress = live.iter().any(|p| ids.contains(&p.id));
            let taken = prune() && cells_only && progress && take_out_cells(emitted, &TYPESCRIPT_LAYOUT, &ids, &Default::default());
            pruned.extend(owned);
            if !taken {
                return Some(Exec::Build { owned: pruned, outside });
            }
            live.retain(|p| !ids.contains(&p.id));
        }
    }
}

/// The cells `ids` taken out of an emitted TypeScript tree
/// (`take_out_cells`), whatever `ROUNDHOUSE_PROBES_PRUNE` says.
pub fn typescript_take_out(emitted: &Path, ids: &std::collections::BTreeSet<usize>) -> bool {
    take_out_cells(emitted, &TYPESCRIPT_LAYOUT, ids, &std::collections::BTreeSet::new())
}

/// `node_modules` for an emitted TypeScript tree: installed once per
/// process, in a directory of its own that outlives the trees, and linked
/// into each (every emit writes the same `package.json`; one that differs is
/// installed again), where a run that emits 20 times installed 19 times.
fn link_node_modules(emitted: &Path) -> Option<()> {
    static INSTALLED: Mutex<Option<(String, std::path::PathBuf)>> = Mutex::new(None);
    let package = std::fs::read_to_string(emitted.join("package.json")).expect("the emitted package.json");
    let mut installed = INSTALLED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if installed.as_ref().is_none_or(|(p, _)| *p != package) {
        let dir = scratch::dir("differential-probes-node");
        std::fs::write(dir.join("package.json"), &package).expect("write package.json");
        let mut install = Command::new("npm");
        install.args(["install", "--silent", "--no-audit", "--no-fund"]).current_dir(&dir);
        ran_or_timed_out(&timed("npm install", || run_within(install, build_limit()))?, "npm install");
        *installed = Some((package, dir));
    }
    let (_, dir) = installed.as_ref().unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("node_modules"), emitted.join("node_modules")).expect("link node_modules");
    #[cfg(not(unix))]
    panic!("the TypeScript probes link node_modules, which needs a Unix symlink");
    Some(())
}

// View probes: view helpers the apps call, written in an ERB view of the blog,
// compiled to Ruby, served in process, and compared with what ActionView
// writes for the same view under `load_defaults 8.1`.

/// A view cell's name begins so: `html:<production>(s)#<position>`.
pub const VIEW_CELL: &str = "html:";

/// View helpers that two or more of Campfire, Lobsters and Mastodon call, each
/// written in an ERB view: `(production, the helper it calls, an ERB expression
/// over the String a0)`; a block form (`do |f| %>…<% end`) spans tags.
/// `button_to` and `form_with` have a production for each spelling probed. A
/// literal `<` goes where text is escaped, so that the escaping shows. A form's
/// URL is ASCII: Rails raises on any other (`URI must be ascii only`, reading the
/// action for its per-form token). `message` and `url` are not helpers: they
/// are the partial locals the apps read under those names (Campfire's
/// `messages/_actions`).
pub const VIEW_PRODUCTIONS: &[(&str, &str, &str)] = &[
    ("button_to", "button_to", r#"button_to("Go" + a0, "/b")"#),
    ("button_to(url)", "button_to", r#"button_to("Go" + a0, "/b?n=" + a0.length.to_s)"#),
    ("button_to-do", "button_to", r#"button_to("/b") do %>Go<%= a0 %><% end"#),
    ("capture", "capture", r#"capture { "<" + a0 }"#),
    ("concat", "concat", r#"capture { concat("<" + a0) }"#),
    ("content_for?", "content_for?", "content_for?(:fz).to_s + a0"),
    ("content_tag", "content_tag", r#"content_tag(:span, "<" + a0, title: a0)"#),
    ("controller_name", "controller_name", "controller_name + a0"),
    ("csrf_meta_tags", "csrf_meta_tags", "content_tag(:div, csrf_meta_tags, title: a0)"),
    ("form_with", "form_with", r#"form_with(url: "/b") do |f| %><%= f.text_field(:q, value: a0) %><% end"#),
    ("form_with{}", "form_with", r#"form_with(url: "/b") { |f| f.text_field(:q, value: a0) }"#),
    ("h", "h", r#"h("<" + a0)"#),
    ("hidden_field_tag", "hidden_field_tag", r#"hidden_field_tag("q", a0)"#),
    ("image_tag", "image_tag", r#"image_tag("https://h/x" + a0 + ".png", alt: a0)"#),
    ("image_url", "image_url", r#"image_url("https://h/x" + a0 + ".png")"#),
    ("link_to", "link_to", r#"link_to("<" + a0, "/b?q=" + a0)"#),
    ("link_to_if", "link_to_if", r#"link_to_if(a0.empty?, "<" + a0, "/b")"#),
    ("number_with_delimiter", "number_with_delimiter", "number_with_delimiter(a0.length * 1000003)"),
    ("params", "params", "params[:q].to_s + a0"),
    ("raw", "raw", r#"raw("<b>" + a0)"#),
    ("render", "render", r#"render(partial: "fz/message", locals: { message: "<" + a0 })"#),
    ("request", "request", "request.path + a0"),
    ("simple_format", "simple_format", r#"simple_format("a\n\n" + a0)"#),
    ("stylesheet_link_tag", "stylesheet_link_tag", r#"stylesheet_link_tag("https://h/app" + a0 + ".css")"#),
    ("tag", "tag", "tag(:br, class: a0)"),
    ("tag.span", "tag", r#"tag.span(a0, class: "c")"#),
    ("url_for", "url_for", r#"url_for("/x?q=" + a0)"#),
    ("word_wrap", "word_wrap", r#"word_wrap("aaa " + a0 + " bbb", line_width: 3)"#),
    ("message", "message", r#"render(partial: "fz/message", locals: { message: a0 })"#),
    ("url", "url", r#"render(partial: "fz/url", locals: { url: "/b?q=" + a0 })"#),
];

/// The partials the productions render, by their path under `app/views`.
pub const VIEW_PARTIALS: &[(&str, &str)] =
    &[("fz/_message.html.erb", "<i><%= message %></i>"), ("fz/_url.html.erb", "<%= link_to \"u\", url %>")];

/// Where in the view the expression stands (`{e}`), the value (`{v}`, a Ruby
/// literal) reaching it as a local, or as the parameter of a block the view
/// iterates.
pub const VIEW_POSITIONS: &[(&str, &str)] = &[
    ("tag", "<% a0 = {v} %><%= {e} %>"),
    ("attr", "<% a0 = {v} %><b title=\"<%= {e} %>\"></b>"),
    ("block", "<% [{v}].each do |a0| %><%= {e} %><% end %>"),
];

/// The request every view cell is served on: a query `params` reads, with a
/// character to escape, and a browser `allow_browser` lets through.
const VIEW_QUERY: &str = "q=p%3Cq";
const VIEW_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36";

/// The view cells' ids, and their controls'.
const VIEW_ID: usize = 2_000_000;
const VIEW_CONTROL_ID: usize = 2_900_000;

const VIEW_LEDGER_HEADER: &str = "\
# Every view cell of tests/differential_probes.rs that the emitted Ruby does not render as
# ActionView 8.1.4 under load_defaults 8.1, one per line: <kind>\\t<cell>, and for `wrong`
# \\t<the values it renders otherwise on>. Kinds as in ruby.ledger; dropped: ActionView
# rendered it on no value. Rewritten by ROUNDHOUSE_PROBES_BLESS=1 on a run of the whole table.
";

fn view_cell(id: usize, cell: String, pattern: &str, expr: &str) -> Probe {
    Probe {
        id,
        cell,
        params: vec![("a0".into(), Ty::S)],
        ret: Ty::S,
        body: vec![pattern.replace("{e}", expr)],
        tuples: Ty::S.values().iter().map(|v| vec![v.to_string()]).collect(),
    }
}

/// A view cell's ERB on one tuple.
fn view_fragment(probe: &Probe, tuple: &[String]) -> String {
    probe.body[0].replace("{v}", &tuple[0])
}

/// The cells of `productions` (as `VIEW_PRODUCTIONS`) in `positions`, on every
/// String edge value, numbered from `first_id`.
pub fn view_cells(productions: &[(&str, &str, &str)], positions: &[(&str, &str)], first_id: usize) -> Vec<Probe> {
    let mut probes = Vec::new();
    for (k, &(production, _, expr)) in productions.iter().enumerate() {
        for (j, &(position, pattern)) in positions.iter().enumerate() {
            let cell = format!("{VIEW_CELL}{production}(s)#{position}");
            probes.push(view_cell(first_id + k * positions.len() + j, cell, pattern, expr));
        }
    }
    probes
}

/// Every production in every position, on every String edge value; under
/// `ROUNDHOUSE_PROBES`, the cells whose name contains it.
pub fn view_matrix() -> Vec<Probe> {
    let keep = cell_filter();
    view_cells(VIEW_PRODUCTIONS, VIEW_POSITIONS, VIEW_ID).into_iter().filter(|p| keep(&p.cell)).collect()
}

/// The value itself in each position: the scaffold (route, action, template,
/// driver) with nothing in it.
pub fn view_controls() -> Vec<Probe> {
    VIEW_POSITIONS
        .iter()
        .enumerate()
        .map(|(j, &(position, pattern))| view_cell(VIEW_CONTROL_ID + j, format!("{VIEW_CELL}control#{position}"), pattern, "a0"))
        .collect()
}

/// What ActionView writes for each view cell, by id, its tokens masked
/// (`differential_probes_view_oracle.rb`); `None` once `prerequisite::missing`
/// said why there is nothing.
pub fn actionview(probes: &[Probe]) -> Option<BTreeMap<usize, Expected>> {
    let dir = scratch::dir("roundhouse-differential-probes-views");
    let partials: serde_json::Map<String, Value> = VIEW_PARTIALS.iter().map(|(p, erb)| (p.to_string(), json!(erb))).collect();
    let input = json!({
        "partials": partials, "query": VIEW_QUERY, "user_agent": VIEW_USER_AGENT,
        "cells": probes.iter().map(|p| json!({
            "id": p.id, "path": format!("/fz/c{}", p.id), "tuples": p.tuples,
            "fragments": p.tuples.iter().map(|t| view_fragment(p, t)).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    });
    let mut expected = run_oracle(&dir, "differential_probes_view_oracle.rb", &input)?;
    for e in expected.values_mut() {
        e.answers = e.answers.iter().map(|a| mask_tokens(a)).collect();
    }
    Some(expected)
}

/// The blog with a controller of its own serving each view cell at
/// `/fz/c<id>`, from a template that holds the cell's ERB on each of its
/// tuples between markers (`view_fragments` reads them back).
fn compose_views(probes: &[&Probe], expected: &BTreeMap<usize, Expected>) -> emit_and_run::Overlay {
    let mut controller = String::from("class FzController < ActionController::Base\n  layout false\n");
    let mut routes = String::new();
    let mut overlay = emit_and_run::real_blog();
    for p in probes {
        let _ = write!(controller, "\n  def c{}\n  end\n", p.id);
        let _ = writeln!(routes, "  get \"/fz/c{0}\" => \"fz#c{0}\"", p.id);
        let template: String = expected[&p.id]
            .tuples
            .iter()
            .enumerate()
            .map(|(k, t)| format!("<!--fz {k}-->{}<!--/fz-->\n", view_fragment(p, t)))
            .collect();
        overlay = overlay.write(&format!("app/views/fz/c{}.html.erb", p.id), &template);
    }
    controller.push_str("end\n");
    for (path, erb) in VIEW_PARTIALS {
        overlay = overlay.write(&format!("app/views/{path}"), erb);
    }
    let draw = "Rails.application.routes.draw do\n";
    overlay.write("app/controllers/fz_controller.rb", &controller).edit("config/routes.rb", draw, &format!("{draw}{routes}"))
}

/// The fragments of a cell's page, read from their markers
/// (`<!--fz <k>-->…<!--/fz-->`) in order, up to the first one missing.
pub fn view_fragments(html: &str) -> Vec<String> {
    let marker = Regex::new(r"(?s)<!--fz (\d+)-->(.*?)<!--/fz-->").unwrap();
    let mut out = Vec::new();
    for c in marker.captures_iter(html) {
        if c[1].parse::<usize>().ok() != Some(out.len()) {
            break;
        }
        out.push(c[2].to_string());
    }
    out
}

/// A cell's page as answers: its fragments when the page is exactly them,
/// each marked and followed by a newline, as `compose_views` writes the
/// template (`layout false`); otherwise the whole page, one answer, so that
/// anything rendered outside a fragment, twice or out of order shows.
pub fn view_page(html: &str) -> Vec<String> {
    let fragments = view_fragments(html);
    let rebuilt: String = fragments.iter().enumerate().map(|(k, f)| format!("<!--fz {k}-->{f}<!--/fz-->\n")).collect();
    if rebuilt == html { fragments } else { vec![html.to_string()] }
}

/// `html` with the value of each authenticity token hidden: an `<input>`
/// named `authenticity_token`, a `<meta>` named `csrf-token`. A token is
/// random per session and per form; its name, its place and everything around
/// it stay compared, and an empty token stays as it is. (In a cell that
/// already differs, a token gone missing would not change the ledger, which
/// keeps the values a cell differs on, not how.)
pub fn mask_tokens(html: &str) -> String {
    let tag = Regex::new(r"<(?:input|meta)\b[^>]*>").unwrap();
    // The attribute itself, after a space (not `data-value=`), and only a value that is there.
    let value = Regex::new(r#"(\s)(value|content)="[^"]+""#).unwrap();
    tag.replace_all(html, |c: &regex::Captures| {
        let t = &c[0];
        if t.contains(r#"name="authenticity_token""#) || t.contains(r#"name="csrf-token""#) {
            value.replace_all(t, r#"$1$2="TOKEN""#).into_owned()
        } else {
            t.to_string()
        }
    })
    .into_owned()
}

/// The driver's output as `compare` reads it: each page read back into its
/// answers (`view_page`), tokens masked (`FZ <id> <JSON array>`); a `PANIC`
/// as it is.
fn view_answers(stdout: &str) -> String {
    let mut out = String::new();
    for (id, answer) in printed_answers(stdout) {
        let answer = match serde_json::from_str::<String>(&answer) {
            Ok(html) => serde_json::to_string(&view_page(&html).iter().map(|f| mask_tokens(f)).collect::<Vec<_>>()).unwrap(),
            Err(_) => answer,
        };
        let _ = writeln!(out, "FZ {id} {answer}");
    }
    out
}

/// The emitted blog asked for each cell's page in process (`Main.run_rack`):
/// `FZ <id> <the body, JSON>`, or `FZ <id> PANIC <what was raised>` when the
/// request raised or answered other than 200.
fn run_view_driver(emitted: &Path, probes: &[&Probe]) -> Option<Ran> {
    let mut driver = format!(
        "# encoding: utf-8\n$stdout.sync = true\nrequire File.expand_path(\"main\", Dir.pwd)\nMain.configure_default_adapter!\n\
         require \"json\"\nrequire \"stringio\"\nputs \"FZ-LOADED\"\nQUERY = {VIEW_QUERY:?}\nAGENT = {VIEW_USER_AGENT:?}\n\
         def fz_view(id)\n  status, _headers, body = Main.run_rack(\"REQUEST_METHOD\" => \"GET\", \"PATH_INFO\" => \"/fz/c#{{id}}\",\n\
         \x20   \"QUERY_STRING\" => QUERY, \"HTTP_USER_AGENT\" => AGENT, \"rack.input\" => StringIO.new(\"\"))\n\
         \x20 html = +\"\"\n  body.each {{ |part| html << part }}\n\
         \x20 raise \"answered #{{status}}: #{{html[0, 200]}}\" unless status == 200\n\
         \x20 puts \"FZ #{{id}} #{{JSON.generate(html)}}\"\n\
         rescue Exception => e\n  puts \"FZ #{{id}} PANIC #{{e.class}}: #{{e.message[0, 200].inspect}}\"\nend\n"
    );
    for p in probes {
        let _ = writeln!(driver, "fz_view({})", p.id);
    }
    driver.push_str("puts \"FZ-DONE\"\n");
    std::fs::write(emitted.join("differential_probes_views.rb"), driver).expect("write the view driver");
    let mut command = emit_and_run::ruby();
    command.args(["-W0", "differential_probes_views.rb"]).current_dir(emitted).env("BLOG_DB", ":memory:");
    timed("ruby run", || run_within(command, run_limit()))
}

/// The cells whose emitted view does not load: Prism's syntax errors in each
/// cell's view, else the view a load error's frame names.
fn view_load_errors(emitted: &Path, active: &[&Probe], ran: &Ran) -> Vec<(usize, String)> {
    let view = Regex::new(r"app/views/fz/c(\d+)\.rb").unwrap();
    let mut out = Vec::new();
    let mut prism = emit_and_run::ruby();
    prism.args(["-rprism", "-e", "ARGV.each { |f| Prism.parse_file(f).errors.each { |e| puts \"#{f}:#{e.location.start_line}: #{e.message}\" } }"]);
    for p in active {
        prism.arg(emitted.join(format!("app/views/fz/c{}.rb", p.id)));
    }
    let syntax = run_within(prism, build_limit()).map(|r| r.stdout).unwrap_or_default();
    let frames = Regex::new(r"(?m)^.*app/views/fz/c\d+\.rb:\d+.*$").unwrap();
    let mentions: Vec<&str> = if syntax.trim().is_empty() {
        frames.find_iter(&ran.stderr).map(|m| m.as_str()).take(1).collect()
    } else {
        syntax.lines().collect()
    };
    for m in mentions {
        if let Some(id) = view.captures(m).and_then(|c| c[1].parse().ok()) {
            out.push((id, m.trim().to_string()));
        }
    }
    out
}

/// Run the table's view cells (`run_views_of`); `None` when `ROUNDHOUSE_PROBES`
/// selects none of them.
pub fn run_views() -> Option<Outcome> {
    let probes = view_matrix();
    if probes.is_empty() {
        return None;
    }
    run_views_of(probes)
}

/// Run view cells on the Ruby target: ActionView first; then emit the blog
/// with every cell's view, drop the cells refused, the cell the program
/// stopped at, and those whose view does not load, and again, until the app
/// serves every cell; then compare. The controls are served first, and must
/// all have answered. `None` once `prerequisite::missing` said why.
pub fn run_views_of(probes: Vec<Probe>) -> Option<Outcome> {
    let expected = timed("oracle", || actionview(&[probes.clone(), view_controls()].concat()))?;
    settle_views(probes, expected)
}

/// `run_views_of` past the oracle, with ActionView's answers given.
pub fn settle_views(probes: Vec<Probe>, expected: BTreeMap<usize, Expected>) -> Option<Outcome> {
    let mut probes = probes;
    let controls = view_controls();
    let unanswered: Vec<&str> = controls
        .iter()
        .filter(|c| expected.get(&c.id).is_none_or(|e| e.tuples.len() != c.tuples.len()))
        .map(|c| c.cell.as_str())
        .collect();
    assert!(unanswered.is_empty(), "ActionView does not render every value of these controls: {unanswered:?}");
    let dropped: Vec<String> = probes.iter().filter(|p| !expected.contains_key(&p.id)).map(|p| p.cell.clone()).collect();
    probes.retain(|p| expected.contains_key(&p.id));
    // The controls first: a scaffold that does not answer stops at a control, not at a cell.
    let mut probes: Vec<Probe> = controls.iter().cloned().chain(probes).collect();
    let owner = Regex::new(r"app/views/fz/c(\d+)\.").unwrap();
    let action = Regex::new(r"app/controllers/fz_controller\.rb:(\d+)").unwrap();
    let mut verdicts: BTreeMap<usize, Verdict> = BTreeMap::new();
    let mut emits = 0;
    loop {
        let active: Vec<&Probe> = probes.iter().filter(|p| !verdicts.contains_key(&p.id)).collect();
        if active.is_empty() {
            break;
        }
        emits += 1;
        assert!(emits <= 20, "view probes: 20 emits used up; {} cells were still being settled", active.len());
        let overlay = timed("compose", || compose_views(&active, &expected));
        let (emitted, app, errors) = timed("emit", || overlay.emit_with_app(BuildTarget::Ruby));
        if !errors.is_empty() {
            // An error in a cell's view, or in its action: `compose_views` writes two
            // lines, then three per action (a blank line, `def c<id>`, `end`).
            let owner_of = |text: &str| -> Option<usize> {
                if let Some(c) = owner.captures(text) {
                    return c[1].parse().ok();
                }
                let line: usize = action.captures(text)?[1].parse().ok()?;
                active.get(line.checked_sub(3)? / 3).map(|p| p.id)
            };
            let mut outside = Vec::new();
            for d in &errors {
                let rendered = d.render(&app.sources);
                match owner_of(&rendered).filter(|id| active.iter().any(|p| p.id == *id)) {
                    Some(id) => {
                        verdicts.entry(id).or_insert(Verdict::Refused(rendered));
                    }
                    None => outside.push(rendered),
                }
            }
            assert!(outside.is_empty(), "view probes: errors no cell owns:\n{}", outside.join("\n"));
            continue;
        }
        let ran = timed("target", || run_view_driver(&emitted, &active))?;
        // A run counts once its process has also exited cleanly: a shutdown that fails or
        // hangs after the last line is no answer.
        let done = ran.stdout.lines().any(|l| l == "FZ-DONE");
        if done && ran.success && !ran.timed_out {
            verdicts.extend(compare(&active, &expected, &[view_answers(&ran.stdout)]));
            break;
        }
        assert!(!done, "view probes: every cell answered, then the process did not exit cleanly:\n{}", tail(&ran.stderr));
        if ran.stdout.lines().any(|l| l == "FZ-LOADED") {
            let printed = printed_answers(&ran.stdout);
            let message = if ran.timed_out { "no output within the idle limit".to_string() } else { tail(&ran.stderr) };
            let Some(culprit) = active.iter().find(|p| !printed.contains_key(&p.id)) else {
                panic!("view probes: every cell answered, then the program stopped before its end:\n{message}")
            };
            assert!(culprit.id < VIEW_CONTROL_ID, "the view probe scaffold does not answer: {} stopped the program:\n{message}", culprit.cell);
            verdicts.insert(culprit.id, Verdict::Panic(format!("the program stopped here: {message}")));
            continue;
        }
        let built = view_load_errors(&emitted, &active, &ran);
        assert!(!built.is_empty(), "view probes: the emitted blog does not load, and no cell's view is named:\n{}", tail(&ran.stderr));
        for (id, message) in built {
            verdicts.entry(id).or_insert(Verdict::Build(message));
        }
    }
    let broken: Vec<String> = controls
        .iter()
        .filter(|c| !matches!(verdicts[&c.id], Verdict::Ok | Verdict::Wrong { .. }))
        .map(|c| format!("{}: {:?}", c.cell, verdicts[&c.id]))
        .collect();
    assert!(broken.is_empty(), "the view probe scaffold does not answer:\n{}", broken.join("\n"));
    probes.retain(|p| p.id < VIEW_CONTROL_ID);
    verdicts.retain(|id, _| *id < VIEW_CONTROL_ID);
    Some(Outcome { probes, expected, verdicts, dropped })
}

/// The view test: run the view cells, say what they covered, and hold them to
/// `tests/differential_probes/ruby-view.ledger`.
pub fn check_views(known: &[Known]) {
    let start = Instant::now();
    let Some(outcome) = run_views() else { return };
    print_times("ruby-view", start.elapsed());
    let helpers: std::collections::BTreeSet<&str> = VIEW_PRODUCTIONS
        .iter()
        .filter(|(production, _, _)| outcome.probes.iter().any(|p| p.cell.starts_with(&format!("{VIEW_CELL}{production}("))))
        .map(|(_, helper, _)| *helper)
        .collect();
    let locals = ["message", "url"];
    let values: usize = outcome.expected.iter().filter(|(id, _)| **id < VIEW_CONTROL_ID).map(|(_, e)| e.tuples.len()).sum();
    // Written past the test harness's capture, so a passing run says what it covered.
    let summary = format!(
        "view probes, ruby: {} cells ({} renders) of {} helpers and {} partial locals: {}\n",
        outcome.probes.len(),
        values,
        helpers.iter().filter(|h| !locals.contains(h)).count(),
        helpers.iter().filter(|h| locals.contains(h)).count(),
        helpers.iter().copied().collect::<Vec<_>>().join(" "),
    );
    let _ = std::io::Write::write_all(&mut std::io::stderr(), summary.as_bytes());
    judge("ruby-view", VIEW_LEDGER_HEADER, &outcome, known, &[]);
}
