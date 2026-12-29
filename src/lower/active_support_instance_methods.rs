//! What ActiveSupport adds to the classes of Ruby's core values.
//!
//! `x.try(:m)` asks whether `x` answers `m`, and in a Rails app a String answers `truncate` and every object
//! answers `presence`. Ruby's own lists ([`crate::ruby_core::instance_methods`]) hold neither.
//!
//! Each list is the public instance methods `require "active_support/all"` adds to the class (activesupport
//! 8.1.4 on Ruby 4.0), sorted for binary search. A class's list leaves out what [`OBJECT`] already holds.

/// Added to every object.
const OBJECT: &[&str] = &[
    "acts_like?", "as_json", "blank?", "class_eval", "deep_dup", "duplicable?", "html_safe?", "in?",
    "instance_values", "instance_variable_names", "presence", "presence_in", "present?", "to_json", "to_param",
    "to_query", "to_yaml", "try", "try!", "with", "with_options",
];

/// The names of [`OBJECT`] the emitted Ruby gives every object: what the Ruby target's overlay
/// (`runtime/spinel/scaffold/ruby_overlay/runtime/active_support_core_ext.rb`) defines on `Object`. A call of one
/// of the others on a core value has nothing to dispatch to (`7.duplicable?` raises there), so the `try` guard does
/// not count them. Nor what `active_support_core_ext_cruby.rb` adds (`duplicable?`): one guard is written for every
/// Ruby tree, and Spinel's has no such file. A test holds this list to the overlay.
const OBJECT_IN_EMITTED_RUBY: &[&str] =
    &["blank?", "deep_dup", "html_safe?", "presence", "present?", "to_param", "try", "try!", "with_options"];

/// Added to `Hash`, beyond [`OBJECT`].
const HASH: &[&str] = &[
    "assert_valid_keys", "compact_blank", "compact_blank!", "deep_merge", "deep_merge!", "deep_merge?",
    "deep_stringify_keys", "deep_stringify_keys!", "deep_symbolize_keys", "deep_symbolize_keys!",
    "deep_transform_keys", "deep_transform_keys!", "deep_transform_values", "deep_transform_values!", "except!",
    "exclude?", "excluding", "extract!", "extractable_options?", "in_order_of", "including", "index_by",
    "index_with", "many?", "maximum", "minimum", "nested_under_indifferent_access", "pick", "pluck",
    "reverse_merge", "reverse_merge!", "reverse_update", "slice!", "sole", "stringify_keys", "stringify_keys!",
    "symbolize_keys", "symbolize_keys!", "to_options", "to_options!", "to_xml", "with_defaults", "with_defaults!",
    "with_indifferent_access", "without",
];

/// Whether `name` is one that ActiveSupport adds to a Hash, or one it adds to every object that reads a Hash's entries.
pub(super) fn reads_hash_entries(name: &str) -> bool {
    HASH.contains(&name) || matches!(name, "as_json" | "deep_dup" | "in?" | "to_json" | "to_param" | "to_query" | "to_yaml" | "with")
}

/// Added to `Array`, beyond [`OBJECT`].
const ARRAY: &[&str] = &[
    "compact_blank", "compact_blank!", "exclude?", "excluding", "extract!", "extract_options!", "fifth",
    "forty_two", "fourth", "from", "in_groups", "in_groups_of", "in_order_of", "including", "index_by",
    "index_with", "inquiry", "many?", "maximum", "minimum", "pick", "pluck", "second", "second_to_last", "sole",
    "split", "third", "third_to_last", "to", "to_formatted_s", "to_fs", "to_sentence", "to_xml", "without",
];

/// Added to `String`, beyond [`OBJECT`].
const STRING: &[&str] = &[
    "acts_like_string?", "at", "camelcase", "camelize", "classify", "constantize", "dasherize", "deconstantize",
    "demodulize", "downcase_first", "ends_with?", "exclude?", "first", "foreign_key", "from", "html_safe",
    "humanize", "in_time_zone", "indent", "indent!", "inquiry", "is_utf8?", "last", "mb_chars", "parameterize",
    "pluralize", "remove", "remove!", "safe_constantize", "singularize", "squish", "squish!", "starts_with?",
    "strip_heredoc", "tableize", "titlecase", "titleize", "to", "to_d", "to_date", "to_datetime", "to_time",
    "truncate", "truncate_bytes", "truncate_words", "underscore", "upcase_first",
];

/// Added to `Symbol`, beyond [`OBJECT`].
const SYMBOL: &[&str] = &[
    "ends_with?", "starts_with?",
];

/// Added to `Integer`, beyond [`OBJECT`].
const INTEGER: &[&str] = &[
    "byte", "bytes", "day", "days", "exabyte", "exabytes", "fortnight", "fortnights", "gigabyte", "gigabytes",
    "hour", "hours", "in_milliseconds", "kilobyte", "kilobytes", "megabyte", "megabytes", "minute", "minutes",
    "month", "months", "multiple_of?", "ordinal", "ordinalize", "petabyte", "petabytes", "second", "seconds",
    "terabyte", "terabytes", "to_bn", "to_d", "to_formatted_s", "to_fs", "week", "weeks", "year", "years",
    "zettabyte", "zettabytes",
];

/// Added to `Float`, beyond [`OBJECT`].
const FLOAT: &[&str] = &[
    "byte", "bytes", "day", "days", "exabyte", "exabytes", "fortnight", "fortnights", "gigabyte", "gigabytes",
    "hour", "hours", "in_milliseconds", "kilobyte", "kilobytes", "megabyte", "megabytes", "minute", "minutes",
    "petabyte", "petabytes", "second", "seconds", "terabyte", "terabytes", "to_d", "to_formatted_s", "to_fs",
    "week", "weeks", "zettabyte", "zettabytes",
];

const CORE_VALUE_CLASSES: &[(&str, &[&str])] =
    &[("Hash", HASH), ("Array", ARRAY), ("String", STRING), ("Symbol", SYMBOL), ("Integer", INTEGER), ("Float", FLOAT)];

/// Does ActiveSupport make every object answer `name`?
#[cfg(test)]
fn object_answers(name: &str) -> bool {
    OBJECT.binary_search(&name).is_ok()
}

/// Does every object answer `name` in the emitted Ruby, as ActiveSupport makes it in Rails?
pub(crate) fn emitted_object_answers(name: &str) -> bool {
    OBJECT_IN_EMITTED_RUBY.binary_search(&name).is_ok()
}

/// The core value classes ActiveSupport gives `name` to, where it does not give it to every object.
pub(crate) fn core_value_definers(name: &str) -> Vec<&'static str> {
    CORE_VALUE_CLASSES.iter().filter(|(_, methods)| methods.binary_search(&name).is_ok()).map(|(class, _)| *class).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_list_is_sorted_for_binary_search() {
        let object_lists = [("Object", OBJECT), ("Object in the emitted Ruby", OBJECT_IN_EMITTED_RUBY)];
        for (class, methods) in CORE_VALUE_CLASSES.iter().copied().chain(object_lists) {
            assert!(methods.windows(2).all(|pair| pair[0] < pair[1]), "{class}");
        }
    }

    #[test]
    fn a_class_list_repeats_nothing_every_object_has() {
        for (class, methods) in CORE_VALUE_CLASSES {
            for name in *methods {
                assert!(!object_answers(name), "{class}#{name}");
                assert!(!crate::ruby_core::instance_methods::object_answers(name), "{class}#{name}");
            }
        }
    }

    #[test]
    fn the_additions_are_not_already_rubys() {
        for name in OBJECT {
            assert!(!crate::ruby_core::instance_methods::object_answers(name), "{name}");
        }
        for (class, methods) in CORE_VALUE_CLASSES {
            for name in *methods {
                assert!(!crate::ruby_core::instance_methods::core_value_definers(name).contains(class), "{class}#{name}");
            }
        }
    }

    /// The methods the overlay's `class Object` bodies define, read off its source, and the module it includes there.
    fn overlay_object_methods() -> Vec<String> {
        let path = "runtime/spinel/scaffold/ruby_overlay/runtime/active_support_core_ext.rb";
        let source = crate::runtime_files::read_to_string(path).expect("the overlay is embedded");
        let mut names = Vec::new();
        let mut body_indent = None;
        for line in source.lines() {
            let indent = line.len() - line.trim_start().len();
            let text = line.trim();
            match body_indent {
                None if matches!(text, "class Object" | "module ActiveSupport::Tryable") => body_indent = Some(indent + 2),
                Some(body) if indent + 2 == body && text == "end" => body_indent = None,
                Some(body) if indent == body => {
                    if let Some(rest) = text.strip_prefix("def ") {
                        let name = rest.split(|c: char| c == '(' || c.is_whitespace()).next().unwrap_or_default();
                        names.push(name.to_string());
                    }
                }
                _ => {}
            }
        }
        names.sort();
        names
    }

    #[test]
    fn the_emitted_list_is_what_the_overlay_defines_on_object() {
        assert_eq!(OBJECT_IN_EMITTED_RUBY, overlay_object_methods());
        for name in OBJECT_IN_EMITTED_RUBY {
            assert!(object_answers(name), "{name} is not one of ActiveSupport's");
        }
    }

    #[test]
    fn a_name_is_found_on_the_classes_that_gain_it() {
        assert!(object_answers("presence"));
        assert!(emitted_object_answers("presence"));
        assert!(object_answers("duplicable?"));
        assert!(!emitted_object_answers("duplicable?"));
        assert!(!object_answers("truncate"));
        assert_eq!(core_value_definers("truncate"), ["String"]);
        assert_eq!(core_value_definers("pluck"), ["Hash", "Array"]);
        assert_eq!(core_value_definers("bytes"), ["Integer", "Float"]);
        assert!(core_value_definers("presence").is_empty());
    }
}
