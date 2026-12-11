//! Ruby 4.0's instance methods of `Object` and the core values, generated from Ruby itself
//! (`Class#public_instance_methods`, `#private_instance_methods`), each list sorted.
//!
//! One list per class and visibility. A caller asks the question it means with a function below, rather than
//! keeping its own list: whether every object answers a name, whether a call with no receiver reaches it, and
//! whether it does once the standard library is loaded.

/// `Hash`'s public instance methods, `Object`'s among them: what an instance of a subclass answers without
/// `method_missing`. `ARRAY` and `STRING` likewise.
pub(crate) const HASH: &[&str] = &[
    "!", "!=", "!~", "<", "<=", "<=>", "==", "===",
    ">", ">=", "[]", "[]=", "__id__", "__send__", "all?", "any?",
    "assoc", "chain", "chunk", "chunk_while", "class", "clear", "clone", "collect",
    "collect_concat", "compact", "compact!", "compare_by_identity", "compare_by_identity?", "count", "cycle", "deconstruct_keys",
    "default", "default=", "default_proc", "default_proc=", "define_singleton_method", "delete", "delete_if", "detect",
    "dig", "display", "drop", "drop_while", "dup", "each", "each_cons", "each_entry",
    "each_key", "each_pair", "each_slice", "each_value", "each_with_index", "each_with_object", "empty?", "entries",
    "enum_for", "eql?", "equal?", "except", "extend", "fetch", "fetch_values", "filter",
    "filter!", "filter_map", "find", "find_all", "find_index", "first", "flat_map", "flatten",
    "freeze", "frozen?", "grep", "grep_v", "group_by", "has_key?", "has_value?", "hash",
    "include?", "inject", "inspect", "instance_eval", "instance_exec", "instance_of?", "instance_variable_defined?", "instance_variable_get",
    "instance_variable_set", "instance_variables", "invert", "is_a?", "itself", "keep_if", "key", "key?",
    "keys", "kind_of?", "lazy", "length", "map", "max", "max_by", "member?",
    "merge", "merge!", "method", "methods", "min", "min_by", "minmax", "minmax_by",
    "nil?", "none?", "object_id", "one?", "partition", "private_methods", "protected_methods", "public_method",
    "public_methods", "public_send", "rassoc", "reduce", "rehash", "reject", "reject!", "remove_instance_variable",
    "replace", "respond_to?", "reverse_each", "select", "select!", "send", "shift", "singleton_class",
    "singleton_method", "singleton_methods", "size", "slice", "slice_after", "slice_before", "slice_when", "sort",
    "sort_by", "store", "sum", "take", "take_while", "tally", "tap", "then",
    "to_a", "to_enum", "to_h", "to_hash", "to_proc", "to_s", "to_set", "transform_keys",
    "transform_keys!", "transform_values", "transform_values!", "uniq", "update", "value?", "values", "values_at",
    "yield_self", "zip",
];

pub(crate) const ARRAY: &[&str] = &[
    "!", "!=", "!~", "&", "*", "+", "-", "<<",
    "<=>", "==", "===", "[]", "[]=", "__id__", "__send__", "all?",
    "any?", "append", "assoc", "at", "bsearch", "bsearch_index", "chain", "chunk",
    "chunk_while", "class", "clear", "clone", "collect", "collect!", "collect_concat", "combination",
    "compact", "compact!", "concat", "count", "cycle", "deconstruct", "define_singleton_method", "delete",
    "delete_at", "delete_if", "detect", "difference", "dig", "display", "drop", "drop_while",
    "dup", "each", "each_cons", "each_entry", "each_index", "each_slice", "each_with_index", "each_with_object",
    "empty?", "entries", "enum_for", "eql?", "equal?", "extend", "fetch", "fetch_values",
    "fill", "filter", "filter!", "filter_map", "find", "find_all", "find_index", "first",
    "flat_map", "flatten", "flatten!", "freeze", "frozen?", "grep", "grep_v", "group_by",
    "hash", "include?", "index", "inject", "insert", "inspect", "instance_eval", "instance_exec",
    "instance_of?", "instance_variable_defined?", "instance_variable_get", "instance_variable_set", "instance_variables", "intersect?", "intersection", "is_a?",
    "itself", "join", "keep_if", "kind_of?", "last", "lazy", "length", "map",
    "map!", "max", "max_by", "member?", "method", "methods", "min", "min_by",
    "minmax", "minmax_by", "nil?", "none?", "object_id", "one?", "pack", "partition",
    "permutation", "pop", "prepend", "private_methods", "product", "protected_methods", "public_method", "public_methods",
    "public_send", "push", "rassoc", "reduce", "reject", "reject!", "remove_instance_variable", "repeated_combination",
    "repeated_permutation", "replace", "respond_to?", "reverse", "reverse!", "reverse_each", "rfind", "rindex",
    "rotate", "rotate!", "sample", "select", "select!", "send", "shift", "shuffle",
    "shuffle!", "singleton_class", "singleton_method", "singleton_methods", "size", "slice", "slice!", "slice_after",
    "slice_before", "slice_when", "sort", "sort!", "sort_by", "sort_by!", "sum", "take",
    "take_while", "tally", "tap", "then", "to_a", "to_ary", "to_enum", "to_h",
    "to_s", "to_set", "transpose", "union", "uniq", "uniq!", "unshift", "values_at",
    "yield_self", "zip", "|",
];

pub(crate) const STRING: &[&str] = &[
    "!", "!=", "!~", "%", "*", "+", "+@", "-@",
    "<", "<<", "<=", "<=>", "==", "===", "=~", ">",
    ">=", "[]", "[]=", "__id__", "__send__", "append_as_bytes", "ascii_only?", "b",
    "between?", "byteindex", "byterindex", "bytes", "bytesize", "byteslice", "bytesplice", "capitalize",
    "capitalize!", "casecmp", "casecmp?", "center", "chars", "chomp", "chomp!", "chop",
    "chop!", "chr", "clamp", "class", "clear", "clone", "codepoints", "concat",
    "count", "crypt", "dedup", "define_singleton_method", "delete", "delete!", "delete_prefix", "delete_prefix!",
    "delete_suffix", "delete_suffix!", "display", "downcase", "downcase!", "dump", "dup", "each_byte",
    "each_char", "each_codepoint", "each_grapheme_cluster", "each_line", "empty?", "encode", "encode!", "encoding",
    "end_with?", "enum_for", "eql?", "equal?", "extend", "force_encoding", "freeze", "frozen?",
    "getbyte", "grapheme_clusters", "gsub", "gsub!", "hash", "hex", "include?", "index",
    "insert", "inspect", "instance_eval", "instance_exec", "instance_of?", "instance_variable_defined?", "instance_variable_get", "instance_variable_set",
    "instance_variables", "intern", "is_a?", "itself", "kind_of?", "length", "lines", "ljust",
    "lstrip", "lstrip!", "match", "match?", "method", "methods", "next", "next!",
    "nil?", "object_id", "oct", "ord", "partition", "prepend", "private_methods", "protected_methods",
    "public_method", "public_methods", "public_send", "remove_instance_variable", "replace", "respond_to?", "reverse", "reverse!",
    "rindex", "rjust", "rpartition", "rstrip", "rstrip!", "scan", "scrub", "scrub!",
    "send", "setbyte", "singleton_class", "singleton_method", "singleton_methods", "size", "slice", "slice!",
    "split", "squeeze", "squeeze!", "start_with?", "strip", "strip!", "sub", "sub!",
    "succ", "succ!", "sum", "swapcase", "swapcase!", "tap", "then", "to_c",
    "to_enum", "to_f", "to_i", "to_r", "to_s", "to_str", "to_sym", "tr",
    "tr!", "tr_s", "tr_s!", "undump", "unicode_normalize", "unicode_normalize!", "unicode_normalized?", "unpack",
    "unpack1", "upcase", "upcase!", "upto", "valid_encoding?", "yield_self",
];

/// `Object`'s public instance methods: what every object answers, and what `respond_to?` says of it.
pub(crate) const OBJECT: &[&str] = &[
    "!", "!=", "!~", "<=>", "==", "===", "__id__", "__send__",
    "class", "clone", "define_singleton_method", "display", "dup", "enum_for", "eql?", "equal?",
    "extend", "freeze", "frozen?", "hash", "inspect", "instance_eval", "instance_exec", "instance_of?",
    "instance_variable_defined?", "instance_variable_get", "instance_variable_set", "instance_variables", "is_a?", "itself", "kind_of?", "method",
    "methods", "nil?", "object_id", "private_methods", "protected_methods", "public_method", "public_methods", "public_send",
    "remove_instance_variable", "respond_to?", "send", "singleton_class", "singleton_method", "singleton_methods", "tap", "then",
    "to_enum", "to_s", "yield_self",
];

/// `Enumerable`'s public instance methods: what a class including it answers without `method_missing`.
pub(crate) const ENUMERABLE: &[&str] = &[
    "all?", "any?", "chain", "chunk", "chunk_while", "collect", "collect_concat", "compact",
    "count", "cycle", "detect", "drop", "drop_while", "each_cons", "each_entry", "each_slice",
    "each_with_index", "each_with_object", "entries", "filter", "filter_map", "find", "find_all", "find_index",
    "first", "flat_map", "grep", "grep_v", "group_by", "include?", "inject", "lazy",
    "map", "max", "max_by", "member?", "min", "min_by", "minmax", "minmax_by",
    "none?", "one?", "partition", "reduce", "reject", "reverse_each", "select", "slice_after",
    "slice_before", "slice_when", "sort", "sort_by", "sum", "take", "take_while", "tally",
    "to_a", "to_h", "to_set", "uniq", "zip",
];

/// `Comparable`'s.
pub(crate) const COMPARABLE: &[&str] = &[
    "<", "<=", "==", ">", ">=", "between?", "clamp",
];

/// `Object`'s private instance methods, `Kernel`'s and `BasicObject`'s: what a receiverless call reaches without
/// `method_missing` (`block_given?`, `puts`), and what a class can `alias`. RubyGems' two are among them (`gem`,
/// `gem_original_require`), as a Ruby started without `--disable-gems` has them.
pub(crate) const OBJECT_PRIVATE: &[&str] = &[
    "Array", "Complex", "Float", "Hash", "Integer", "Pathname", "Rational", "String",
    "__callee__", "__dir__", "__method__", "`", "abort", "at_exit", "autoload", "autoload?",
    "binding", "block_given?", "caller", "caller_locations", "catch", "eval", "exec", "exit",
    "exit!", "fail", "fork", "format", "gem", "gem_original_require", "gets", "global_variables",
    "initialize", "initialize_clone", "initialize_copy", "initialize_dup", "instance_variables_to_inspect", "iterator?", "lambda", "load",
    "local_variables", "loop", "method_missing", "open", "p", "pp", "print", "printf",
    "proc", "putc", "puts", "raise", "rand", "readline", "readlines", "require",
    "require_relative", "respond_to_missing?", "select", "set_trace_func", "singleton_method_added", "singleton_method_removed", "singleton_method_undefined", "sleep",
    "spawn", "sprintf", "srand", "syscall", "system", "test", "throw", "trace_var",
    "trap", "untrace_var", "warn",
];

/// `Symbol`'s public instance methods that `Object` does not have.
const SYMBOL: &[&str] = &[
    "<", "<=", "=~", ">", ">=", "[]", "between?", "capitalize",
    "casecmp", "casecmp?", "clamp", "downcase", "empty?", "encoding", "end_with?", "id2name",
    "intern", "length", "match", "match?", "name", "next", "size", "slice",
    "start_with?", "succ", "swapcase", "to_proc", "to_sym", "upcase",
];

/// `Integer`'s, likewise.
const INTEGER: &[&str] = &[
    "%", "&", "*", "**", "+", "+@", "-", "-@",
    "/", "<", "<<", "<=", ">", ">=", ">>", "[]",
    "^", "abs", "abs2", "allbits?", "angle", "anybits?", "arg", "between?",
    "bit_length", "ceil", "ceildiv", "chr", "clamp", "coerce", "conj", "conjugate",
    "denominator", "digits", "div", "divmod", "downto", "even?", "fdiv", "finite?",
    "floor", "gcd", "gcdlcm", "i", "imag", "imaginary", "infinite?", "integer?",
    "lcm", "magnitude", "modulo", "negative?", "next", "nobits?", "nonzero?", "numerator",
    "odd?", "ord", "phase", "polar", "positive?", "pow", "pred", "quo",
    "rationalize", "real", "real?", "rect", "rectangular", "remainder", "round", "singleton_method_added",
    "size", "step", "succ", "times", "to_c", "to_f", "to_i", "to_int",
    "to_r", "truncate", "upto", "zero?", "|", "~",
];

/// `Float`'s, likewise.
const FLOAT: &[&str] = &[
    "%", "*", "**", "+", "+@", "-", "-@", "/",
    "<", "<=", ">", ">=", "abs", "abs2", "angle", "arg",
    "between?", "ceil", "clamp", "coerce", "conj", "conjugate", "denominator", "div",
    "divmod", "fdiv", "finite?", "floor", "i", "imag", "imaginary", "infinite?",
    "integer?", "magnitude", "modulo", "nan?", "negative?", "next_float", "nonzero?", "numerator",
    "phase", "polar", "positive?", "prev_float", "quo", "rationalize", "real", "real?",
    "rect", "rectangular", "remainder", "round", "singleton_method_added", "step", "to_c", "to_f",
    "to_i", "to_int", "to_r", "truncate", "zero?",
];

/// What the standard library adds to `Object` in an app that loads it: `json`, `bigdecimal`, `csv`, `uri`,
/// `digest`, `yaml` and `delegate`.
const STDLIB_OBJECT: &[&str] = &[
    "BigDecimal", "CSV", "DelegateClass", "Digest", "JSON", "URI", "to_json", "to_yaml",
];

const CORE_VALUE_CLASSES: &[(&str, &[&str])] =
    &[("Hash", HASH), ("Array", ARRAY), ("String", STRING), ("Symbol", SYMBOL), ("Integer", INTEGER), ("Float", FLOAT)];

/// Does every object answer `name`? Public methods only, as `respond_to?` and `try` see them.
pub(crate) fn object_answers(name: &str) -> bool {
    OBJECT.binary_search(&name).is_ok()
}

/// Does a call to `name` with no receiver reach a method of `Object`'s, public or private?
pub(crate) fn object_reaches(name: &str) -> bool {
    object_answers(name) || OBJECT_PRIVATE.binary_search(&name).is_ok()
}

/// [`object_reaches`], in an app that has loaded the standard library (`to_json`, `BigDecimal(...)`).
pub(crate) fn object_reaches_with_stdlib(name: &str) -> bool {
    object_reaches(name) || STDLIB_OBJECT.binary_search(&name).is_ok()
}

/// The core value classes that define `name` themselves, where `Object` does not.
pub(crate) fn core_value_definers(name: &str) -> Vec<&'static str> {
    if object_answers(name) {
        return Vec::new();
    }
    CORE_VALUE_CLASSES.iter().filter(|(_, methods)| methods.binary_search(&name).is_ok()).map(|(class, _)| *class).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_list_is_sorted_for_binary_search() {
        for list in [HASH, ARRAY, STRING, OBJECT, ENUMERABLE, COMPARABLE, OBJECT_PRIVATE, SYMBOL, INTEGER, FLOAT, STDLIB_OBJECT] {
            assert!(list.windows(2).all(|pair| pair[0] < pair[1]));
        }
    }

    #[test]
    fn a_method_is_public_or_private_never_both() {
        assert!(OBJECT.iter().all(|name| OBJECT_PRIVATE.binary_search(name).is_err()));
        assert!(STDLIB_OBJECT.iter().all(|name| !object_reaches(name)));
    }

    #[test]
    fn each_question_has_its_own_answer() {
        for (name, answers, reaches, with_stdlib) in [
            ("to_s", true, true, true),
            ("respond_to?", true, true, true),
            ("puts", false, true, true),
            ("block_given?", false, true, true),
            ("initialize", false, true, true),
            ("method_missing", false, true, true),
            ("gem", false, true, true),
            ("instance_variables_to_inspect", false, true, true),
            ("to_json", false, false, true),
            ("BigDecimal", false, false, true),
            ("each", false, false, false),
            ("present?", false, false, false),
        ] {
            assert_eq!(object_answers(name), answers, "{name}");
            assert_eq!(object_reaches(name), reaches, "{name}");
            assert_eq!(object_reaches_with_stdlib(name), with_stdlib, "{name}");
        }
    }

    #[test]
    fn a_core_value_defines_what_object_does_not() {
        assert_eq!(core_value_definers("upcase"), ["String", "Symbol"]);
        assert_eq!(core_value_definers("rfind"), ["Array"]);
        assert_eq!(core_value_definers("fetch"), ["Hash", "Array"]);
        assert!(core_value_definers("to_s").is_empty());
        assert!(core_value_definers("frobnicate").is_empty());
    }
}
