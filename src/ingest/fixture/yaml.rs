//! Fixture YAML values with last-key-wins maps and fresh anchor identities.
//! Parse structure before resolving aliases: text inside scalars is never syntax.

use crate::det::HashMap;

use serde_yaml_ng::{Mapping, Value};
use yaml_rust2::parser::{Event, Parser, Tag};
use yaml_rust2::scanner::TScalarStyle;

pub(super) fn parse(source: &str) -> Result<Value, String> {
    read(source, false)
}

/// [`parse`], but with a plain scalar as Psych reads it: `yes` is true, and one it reads as another number, a date or a
/// Symbol (`012`, `10:30`, `:a`) is tagged [`READ_BY_PSYCH`]. One that holds an ERB slot is tagged by where it stands:
/// [`ERB_PLAIN`], [`ERB_IN_FLOW`], [`ERB_IN_SINGLE`] or [`ERB_IN_DOUBLE`].
pub(super) fn parse_as_psych(source: &str) -> Result<Value, String> {
    read(source, true)
}

pub(super) const READ_BY_PSYCH: &str = "roundhouse/read-by-psych";
pub(super) const ERB_PLAIN: &str = "roundhouse/erb-plain";
/// Plain inside `{ }` or `[ ]`, where a comma or a bracket ends a scalar.
pub(super) const ERB_IN_FLOW: &str = "roundhouse/erb-in-flow";
pub(super) const ERB_IN_SINGLE: &str = "roundhouse/erb-in-single";
pub(super) const ERB_IN_DOUBLE: &str = "roundhouse/erb-in-double";

fn read(source: &str, as_psych: bool) -> Result<Value, String> {
    let mut reader = Reader {
        parser: Parser::new_from_str(source),
        anchors: HashMap::default(),
        as_psych,
        chars: source.chars().collect(),
        flow_depth: 0,
    };
    reader.expect(Event::StreamStart)?;
    match reader.next()?.0 {
        Event::StreamEnd => return Ok(Value::Null),
        Event::DocumentStart => {}
        other => return Err(format!("expected document start, got {other:?}")),
    }
    let value = reader.value(None, 0)?;
    reader.expect(Event::DocumentEnd)?;
    reader.expect(Event::StreamEnd)?;
    Ok(value)
}

struct Reader<'a> {
    parser: Parser<std::str::Chars<'a>>,
    anchors: HashMap<usize, Value>,
    as_psych: bool,
    chars: Vec<char>,
    /// How many flow collections the reader is in.
    flow_depth: usize,
}

impl Reader<'_> {
    /// The next event, and the character it starts at.
    fn next(&mut self) -> Result<(Event, Option<char>), String> {
        let (event, mark) = self.parser.next_token().map_err(|e| e.to_string())?;
        Ok((event, self.chars.get(mark.index()).copied()))
    }

    fn expect(&mut self, expected: Event) -> Result<(), String> {
        let actual = self.next()?.0;
        if actual == expected {
            Ok(())
        } else {
            Err(format!("expected {expected:?}, got {actual:?}"))
        }
    }

    fn value(&mut self, merge_owner: Option<usize>, depth: usize) -> Result<Value, String> {
        if depth > 128 {
            return Err("fixture YAML nesting limit exceeded".to_string());
        }
        let (event, first) = self.next()?;
        let (value, anchor) = match event {
            Event::Scalar(text, style, anchor, tag) => {
                let value = if let Some(tag) = tag {
                    // Let the existing scalar resolver retain its tag and number
                    // semantics; JSON string escaping is also valid YAML quoting.
                    let quoted = serde_json::to_string(&text).map_err(|e| e.to_string())?;
                    serde_yaml_ng::from_str(&format!("!<{}{}> {quoted}", tag.handle, tag.suffix))
                        .map_err(|e| e.to_string())?
                } else if let Some(place) = self.erb_place(&text, style) {
                    marked(place, text)
                } else if style == TScalarStyle::Plain {
                    if self.as_psych { psych_scalar(text) } else { plain_scalar(text) }
                } else {
                    Value::String(text)
                };
                (value, anchor)
            }
            Event::MappingStart(anchor, tag) => {
                let flow = usize::from(first == Some('{'));
                self.flow_depth += flow;
                let mut map = Mapping::new();
                while self.parser.peek().map_err(|e| e.to_string())?.0 != Event::MappingEnd {
                    let mut key = self.value(None, depth + 1)?;
                    let owner = (anchor != 0 && key.as_str() == Some("<<")).then_some(anchor);
                    let value = self.value(owner, depth + 1)?;
                    // Each `<<` of a mapping merges, and a key given again after one wins over what it merged: both keep
                    // their place until then. Without a `<<` between, a key's last value stands.
                    if map.contains_key(&key) && map.contains_key("<<") {
                        key = again(map.len(), key);
                    }
                    map.insert(key, value);
                }
                self.expect(Event::MappingEnd)?;
                self.flow_depth -= flow;
                (tagged(Value::Mapping(map), tag), anchor)
            }
            Event::SequenceStart(anchor, tag) => {
                let flow = usize::from(first == Some('['));
                self.flow_depth += flow;
                let mut sequence = Vec::new();
                while self.parser.peek().map_err(|e| e.to_string())?.0 != Event::SequenceEnd {
                    sequence.push(self.value(merge_owner, depth + 1)?);
                }
                self.expect(Event::SequenceEnd)?;
                self.flow_depth -= flow;
                (tagged(Value::Sequence(sequence), tag), anchor)
            }
            Event::Alias(id) => {
                if merge_owner == Some(id) {
                    // Merging a mapping into itself adds no keys. Other cycles
                    // cannot be represented as fixture values, so reject them.
                    return Ok(Value::Mapping(Mapping::new()));
                }
                return self.anchors.get(&id).cloned().ok_or_else(|| {
                    "recursive fixture YAML alias outside a self-merge".to_string()
                });
            }
            other => return Err(format!("expected fixture value, got {other:?}")),
        };
        if anchor != 0 {
            self.anchors.insert(anchor, value.clone());
        }
        Ok(value)
    }

    /// Where a scalar with an ERB slot in it stands, read as Psych. Not a block scalar's, whose lines the text would change.
    fn erb_place(&self, text: &str, style: TScalarStyle) -> Option<&'static str> {
        if !self.as_psych || !text.contains(super::ERB_SLOT) {
            return None;
        }
        match style {
            TScalarStyle::Plain if self.flow_depth > 0 => Some(ERB_IN_FLOW),
            TScalarStyle::Plain => Some(ERB_PLAIN),
            TScalarStyle::SingleQuoted => Some(ERB_IN_SINGLE),
            TScalarStyle::DoubleQuoted => Some(ERB_IN_DOUBLE),
            _ => None,
        }
    }
}

fn marked(tag: &str, text: String) -> Value {
    Value::Tagged(Box::new(serde_yaml_ng::value::TaggedValue { tag: serde_yaml_ng::value::Tag::new(tag), value: Value::String(text) }))
}

const AGAIN: &str = "roundhouse/again-";

/// A key its mapping already has, told apart by its place.
fn again(place: usize, key: Value) -> Value {
    Value::Tagged(Box::new(serde_yaml_ng::value::TaggedValue { tag: serde_yaml_ng::value::Tag::new(format!("{AGAIN}{place}")), value: key }))
}

/// The key as the source has it, without the mark of one given again.
pub(super) fn unmarked_key(key: Value) -> Value {
    match key {
        Value::Tagged(tagged) if tagged.tag.to_string().trim_start_matches('!').starts_with(AGAIN) => tagged.value,
        key => key,
    }
}

fn plain_scalar(text: String) -> Value {
    // Resolve scalar types without parsing another YAML document: `---` and
    // `...` can be ordinary mapping values, and must remain strings here.
    match text.as_str() {
        "" | "~" | "null" | "Null" | "NULL" => Value::Null,
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        _ => text
            .parse::<serde_yaml_ng::Number>()
            .map(Value::Number)
            .unwrap_or(Value::String(text)),
    }
}

pub(super) fn psych_scalar(text: String) -> Value {
    use std::sync::LazyLock;
    static NUMBER: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\A[-+]?(0|[1-9][0-9]*)(\.[0-9]+)?\z").unwrap());
    // Its other numbers, dates, times and Symbols.
    static OTHER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?xi)\A(?: :. | [-+]?0[xb][0-9a-f_,]+\z
            | [-+]?[0-9][0-9_,]*(?::[0-5]?[0-9])*(?:\.[0-9_]*(?:e[-+][0-9]+)?)?\z
            | [-+]?\.(?:[0-9]+(?:e[-+][0-9]+)?|inf|nan)\z
            | -?[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}(?:[t\s]|\z) )",
        )
        .unwrap()
    });
    match text.to_ascii_lowercase().as_str() {
        "" | "~" | "null" => return Value::Null,
        "yes" | "on" | "true" => return Value::Bool(true),
        "no" | "off" | "false" => return Value::Bool(false),
        _ => {}
    }
    if !OTHER.is_match(&text) {
        return Value::String(text);
    }
    let whole = !text.contains('.');
    match text.parse::<serde_yaml_ng::Number>() {
        Ok(number) if NUMBER.is_match(&text) && !(whole && number.is_f64()) => Value::Number(number),
        // `1.0e+15`, as Ruby writes it.
        Ok(number) if number.as_f64().is_some_and(|float| crate::ingest::schema::ruby_float(float) == text) => Value::Number(number),
        _ => marked(READ_BY_PSYCH, text),
    }
}

fn tagged(value: Value, tag: Option<Tag>) -> Value {
    match tag {
        None => value,
        Some(tag) if tag.handle == "tag:yaml.org,2002:" => value,
        Some(tag) => Value::Tagged(Box::new(serde_yaml_ng::value::TaggedValue {
            tag: serde_yaml_ng::value::Tag::new(format!("{}{}", tag.handle, tag.suffix)),
            value,
        })),
    }
}
