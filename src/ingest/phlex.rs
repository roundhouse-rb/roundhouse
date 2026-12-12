//! Phlex components - classes that render through `Phlex::HTML`,
//! directly or through an app base class.
//!
//! Phlex cannot be compiled from its source for an ahead-of-time
//! target: its element methods are defined while a class loads
//! (`register_element def div(...)`), and its compiler (refract)
//! rewrites `view_template` at run time. So `phlex` and `phlex-rails`
//! are modeled gems and never compiled with the app
//! (`ingest::auto_source_gems`). Instead, a component's methods are
//! rewritten here, before inference, the way `representable.rs` expands
//! a decorator: each element call becomes appends to an output buffer,
//!
//! ```ruby
//! h2(class: "title") { @title }
//! ```
//!
//! becomes
//!
//! ```ruby
//! @__phlex_out << "<h2 class=\"title\">"
//! __phlex_len_1 = @__phlex_out.length
//! __phlex_value_1 = begin
//!   @title
//! end
//! __phlex_text__(__phlex_value_1) if @__phlex_out.length == __phlex_len_1
//! @__phlex_out << "</h2>"
//! ```
//!
//! so a block's value is written only when the block wrote nothing
//! itself, as Phlex's `__yield_content__` does. The component keeps
//! `Phlex::HTML` as its parent; that class, and `Phlex::SGML` above it,
//! are synthesized here as plain Ruby (`call`, the template hooks and
//! the text writer), so `super` in a hook and `is_a?(Phlex::HTML)` keep
//! working without the gem.
//!
//! Attributes are serialized while rewriting, so only literal values
//! are supported for now: Strings, Symbols, Integers, `true`, `false`,
//! `nil`, nested Hashes (`data:`, `aria:`) and token Arrays. Phlex 3
//! escapes `<` and `>` in an attribute value as well as `"`; the locked
//! version decides.
//!
//! STRICT, like representable: a construct outside the subset refuses
//! the whole component, never a partial rewrite. Strict ingest fails
//! at the first; survey mode records each and keeps going.

use crate::det::{HashMap, HashSet};

use crate::expr::Expr;
use crate::ident::{ClassId, Symbol};
use crate::span::{SourceFile, Span};

use super::prism_api::PrismLocation;
use super::util::{class_name_path, constant_id_str, find_all_classes_with_scope};
use super::{IngestError, IngestResult};

/// The Phlex classes a component renders through.
const ROOTS: &[&str] = &["Phlex::HTML", "Phlex::SVG", "Phlex::SGML", "Phlex::CSV"];

/// The roots whose components are rewritten; the others are refused.
const LOWERED_ROOT: &str = "Phlex::HTML";

/// `Phlex::HTML::StandardElements`, identical in Phlex 2.4 and 3.0.
const ELEMENTS: &[&str] = &[
    "a", "abbr", "address", "article", "aside", "audio", "b", "bdi", "bdo", "blockquote", "body", "button",
    "canvas", "caption", "cite", "code", "colgroup", "data", "datalist", "dd", "del", "details", "dfn", "dialog",
    "div", "dl", "dt", "em", "fencedframe", "fieldset", "figcaption", "figure", "footer", "form", "h1", "h2",
    "h3", "h4", "h5", "h6", "head", "header", "hgroup", "html", "i", "iframe", "ins", "kbd", "label", "legend",
    "li", "main", "map", "mark", "menu", "meter", "nav", "noscript", "object", "ol", "optgroup", "option",
    "output", "p", "picture", "pre", "progress", "q", "rp", "rt", "ruby", "s", "samp", "script", "search",
    "section", "select", "selectedcontent", "slot", "small", "span", "strong", "style", "sub", "summary", "sup",
    "table", "tbody", "td", "template", "textarea", "tfoot", "th", "thead", "time", "title", "tr", "u",
    "ul", "var", "video", "wbr",
];

/// `Phlex::HTML::VoidElements`, identical in Phlex 2.4 and 3.0.
const VOID_ELEMENTS: &[&str] =
    &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track"];

/// Phlex methods this rewrite does not support yet. A receiverless call
/// to one refuses the component rather than leaving a call to a method
/// nothing defines.
const UNSUPPORTED: &[&str] = &[
    "svg", "tag", "capture", "fragment", "cache", "low_level_cache", "flush", "vanish", "unsafe_raw", "safe",
    "json_escape", "around_template",
];

/// Phlex's `UNSAFE_ATTRIBUTES`, the same in 2.4 and 3.0.
const UNSAFE_ATTRIBUTES: &[&str] = &["srcdoc", "sandbox", "http-equiv"];
/// Phlex 2.4's `REF_ATTRIBUTES`: a `javascript:` value is dropped.
const REF_ATTRIBUTES_2: &[&str] =
    &["href", "src", "action", "formaction", "lowsrc", "dynsrc", "background", "ping", "xlinkhref"];
/// Phlex 3's: SVG animation's `to`, `from`, `by` and `values` too, and
/// `values` (`REF_LIST_ATTRIBUTES`) is checked entry by entry.
const REF_ATTRIBUTES_3: &[&str] = &[
    "href", "src", "action", "formaction", "lowsrc", "dynsrc", "background", "ping", "xlinkhref", "to", "from", "by",
    "values",
];

/// The synthesized `Phlex::SGML` and `Phlex::HTML`: what a rewritten
/// component calls, in plain Ruby.
const BASE: &str = r##"module Phlex
  class SGML
    def call(&content)
      __phlex_render__(String.new, &content)
    end

    # As Phlex's `internal_call`: with a content block, `view_template`
    # gets a block that writes it (`yield`, `yield(x)`, `block.call`), and
    # without one it gets none, so `block_given?` reads as in Phlex.
    def __phlex_render__(out, &content)
      @__phlex_out = out
      return out unless render?
      if content
        before_template(&content)
        view_template do |*args|
          if args.length > 0
            __phlex_yield_args__(content, args)
          else
            __phlex_yield__(content)
          end
        end
        after_template(&content)
      else
        before_template
        view_template
        after_template
      end
      out
    end

    def render?
      true
    end

    # Phlex's `__yield_content__`: the block gets the component, and its
    # value is written only when it wrote nothing itself.
    def __phlex_yield__(content)
      length = @__phlex_out.length
      value = content.call(self)
      __phlex_text__(value) if @__phlex_out.length == length
      nil
    end

    def __phlex_yield_args__(content, args)
      length = @__phlex_out.length
      value = content.call(*args)
      __phlex_text__(value) if @__phlex_out.length == length
      nil
    end

    def before_template
      nil
    end

    def after_template
      nil
    end

    def view_template
      yield if block_given?
      nil
    end

    def __phlex_text__(content)
      if content.is_a?(String)
        @__phlex_out << ActionView::ViewHelpers.html_escape(content)
      elsif content.is_a?(Symbol)
        @__phlex_out << ActionView::ViewHelpers.html_escape(content.to_s)
      elsif content.is_a?(Integer)
        @__phlex_out << content.to_s
      elsif content.is_a?(Float)
        @__phlex_out << content.to_s
      end
      nil
    end

    # An attribute whose value is known only at run time: its name, and
    # whether it is a reference, were checked while rewriting.
    # `reference`: 0 none, 1 a reference, 2 a list of references, 3 `data`.
    def __phlex_attr__(name, value, reference)
      return nil unless value
      checked = reference == 1 || reference == 2
      if checked && value.is_a?(Hash)
        raise ArgumentError, "Invalid attribute value for #{name}: #{value.inspect}."
      end
      text = __phlex_attr_value__(name, value)
      if text.nil?
        if checked && !value.is_a?(Hash)
          raise ArgumentError, "Invalid attribute value for #{name}: #{value.inspect}."
        end
        return nil
      end
      if text == true
        @__phlex_out << " " << name
        return nil
      end
      if reference > 0 && __phlex_unsafe_reference__(text, reference == 2)
        return nil
      end
      @__phlex_out << " " << name << "=\"" << text << "\""
      nil
    end

    # The serialized value: a String, true, or nil when there is nothing
    # more to write (a Hash written as nested attributes, empty tokens).
    def __phlex_attr_value__(name, value)
      if value == true
        true
      elsif value.is_a?(String)
        __phlex_attr_escape__(value)
      elsif value.is_a?(Symbol)
        __phlex_attr_escape__(value.to_s.tr("_", "-"))
      elsif value.is_a?(Integer) || value.is_a?(Float)
        value.to_s
      elsif value.is_a?(Hash)
        __phlex_nested__(value, name + "-")
        nil
      elsif value.is_a?(Array)
        __phlex_tokens__(value)
      elsif value.is_a?(Time)
        value.respond_to?(:iso8601) ? value.iso8601 : value.strftime("%Y-%m-%dT%H:%M:%S%:z")
      elsif value.respond_to?(:iso8601)
        value.iso8601
      elsif value.respond_to?(:to_h)
        __phlex_nested__(value.to_h, name + "-")
        nil
      else
        raise ArgumentError, "Invalid attribute value for #{name}: #{value.inspect}."
      end
    end

    def __phlex_nested__(hash, base)
      hash.each do |key, value|
        next unless value
        if key == :_
          prefix = base.end_with?("-") ? base[0, base.length - 1] : base
          name = ""
        else
          if key.is_a?(Symbol)
            name = key.to_s.tr("_", "-")
          elsif key.is_a?(String)
            name = key
          else
            raise ArgumentError, "Attribute keys should be Strings or Symbols"
          end
          if __phlex_unsafe_name__(name)
            raise ArgumentError, "Unsafe attribute name detected: #{key}."
          end
          prefix = base
        end
        full = prefix + name
        if value.is_a?(Hash)
          __phlex_nested__(value, full + "-")
        else
          text = __phlex_nested_value__(full, value)
          unless text.nil?
            __PHLEX_NESTED_NAME_CHECK__
            if text == true
              @__phlex_out << " " << full
            else
              @__phlex_out << " " << full << "=\"" << text << "\""
            end
          end
        end
      end
      nil
    end

    def __phlex_nested_value__(full, value)
      if value == true
        true
      elsif value.is_a?(String)
        __phlex_attr_escape__(value)
      elsif value.is_a?(Symbol)
        __phlex_attr_escape__(value.to_s.tr("_", "-"))
      elsif value.is_a?(Integer) || value.is_a?(Float)
        value.to_s
      elsif value.is_a?(Array)
        __phlex_tokens__(value)
__PHLEX_NESTED_VALUE_MORE__
      else
        raise ArgumentError, "Invalid attribute value #{value.inspect}."
      end
    end

    def __phlex_tokens__(items)
      buffer = String.new
      i = 0
      while i < items.length
        token = items[i]
        text = nil
        if token.is_a?(String)
          text = token
        elsif token.is_a?(Symbol)
          text = token.to_s.tr("_", "-")
        elsif token.is_a?(Integer) || token.is_a?(Float)
          text = token.to_s
        elsif token.is_a?(Array)
          text = token.length > 0 ? __phlex_tokens__(token) : nil
        elsif token.nil?
          text = nil
__PHLEX_FALSE_TOKEN__
        else
          raise ArgumentError, "Invalid token type: #{token.class}."
        end
        unless text.nil?
          buffer << " " if __PHLEX_TOKEN_SEPARATE__
          buffer << text
        end
        i += 1
      end
      return nil if buffer.empty?
      __phlex_attr_escape__(buffer)
    end

    def __phlex_attr_escape__(text)
      __PHLEX_ESCAPE__
    end

    # Phlex's `UNSAFE_ATTRIBUTE_NAME_CHARS`.
    def __phlex_unsafe_name__(name)
      name.each_char do |c|
        return true if c == "<" || c == ">" || c == "&" || c == "\"" || c == "'" || c == "/" || c == "="
        return true if c == " " || c == "\t" || c == "\n" || c == "\r" || c == "\f" || c == "\v" || c == "\0"
      end
      false
    end

    # Whether a reference's escaped value decodes to `javascript:`, as
    # Phlex decodes it: hexadecimal, decimal, then named references.
    def __phlex_unsafe_reference__(value, list)
      decoded = __phlex_decode_named__(__phlex_decode_numeric__(__phlex_decode_numeric__(value, 16), 10))
      kept = String.new
      decoded.downcase.each_char do |c|
        kept << c if (c >= "a" && c <= "z") || c == ":"
      end
      list ? kept.include?("javascript:") : kept.start_with?("javascript:")
    end

    def __phlex_decode_numeric__(value, radix)
      chars = value.chars
      out = String.new
      i = 0
      while i < chars.length
        start = -1
        if chars[i] == "&" && i + 1 < chars.length && chars[i + 1] == "#"
          if radix == 10
            start = i + 2
          elsif i + 2 < chars.length && (chars[i + 2] == "x" || chars[i + 2] == "X")
            start = i + 3
          end
        end
        if start >= 0
          stop = start
          number = 0
          significant = 0
          while stop < chars.length && __phlex_digit__(chars[stop], radix) >= 0
            digit = __phlex_digit__(chars[stop], radix)
            significant += 1 if significant > 0 || digit > 0
            number = number * radix + digit if number <= 2147483647
            stop += 1
          end
          if stop > start
            out << __phlex_code_point__(number, significant, radix)
            stop += 1 if stop < chars.length && chars[stop] == ";"
            i = stop
            next
          end
        end
        out << chars[i]
        i += 1
      end
      out
    end

    def __phlex_decode_named__(value)
      chars = value.chars
      out = String.new
      i = 0
      while i < chars.length
        if chars[i] == "&" && i + 1 < chars.length && __phlex_letter__(chars[i + 1])
          stop = i + 2
          while stop < chars.length && (__phlex_letter__(chars[stop]) || __phlex_digit__(chars[stop], 10) >= 0)
            stop += 1
          end
          if stop - i - 1 >= 2
            name = chars[(i + 1)...stop].join.downcase
            if name == "colon"
              out << ":"
            elsif name == "tab"
              out << "\t"
            elsif name == "newline"
              out << "\n"
__PHLEX_SEMI__
            end
            stop += 1 if stop < chars.length && chars[stop] == ";"
            i = stop
            next
          end
        end
        out << chars[i]
        i += 1
      end
      out
    end

    def __phlex_letter__(c)
      (c >= "a" && c <= "z") || (c >= "A" && c <= "Z")
    end

    def __phlex_digit__(c, radix)
      if c >= "0" && c <= "9"
        c.ord - 48
      elsif radix == 16 && c >= "a" && c <= "f"
        c.ord - 87
      elsif radix == 16 && c >= "A" && c <= "F"
        c.ord - 55
      else
        -1
      end
    end

    def __phlex_code_point__(number, significant, radix)
__PHLEX_CODE_POINT__
    end

    # Only what the check keeps matters: ASCII, and the two characters
    # whose lowercase is ASCII (U+0130, U+212A). Any other character is
    # dropped by the check, so it stands in as U+FFFD.
    def __phlex_char__(number)
      if number < 128
        number.chr
      elsif number == 0x130
        "i"
      elsif number == 0x212A
        "k"
      else
        "\u{FFFD}"
      end
    end
__PHLEX_V3_HELPERS__
  end

  class HTML < Phlex::SGML
  end
end
"##;

/// The synthesized base for the locked Phlex version.
fn base_source(v3: bool) -> String {
    let pick = |two: &str, three: &str| if v3 { three.to_string() } else { two.to_string() };
    BASE.replace(
        "__PHLEX_NESTED_NAME_CHECK__",
        &pick("nil", "__phlex_check_nested_name__(full)"),
    )
    .replace(
        "__PHLEX_NESTED_VALUE_MORE__",
        &pick(
            "",
            "      elsif value.is_a?(Time)\n        value.respond_to?(:iso8601) ? value.iso8601 : value.strftime(\"%Y-%m-%dT%H:%M:%S%:z\")\n      elsif value.respond_to?(:iso8601)\n        value.iso8601\n      elsif value.respond_to?(:to_h)\n        __phlex_nested__(value.to_h, full + \"-\")\n        nil",
        ),
    )
    .replace("__PHLEX_FALSE_TOKEN__", &pick("", "        elsif token == false\n          text = nil"))
    .replace("__PHLEX_TOKEN_SEPARATE__", &pick("i > 0", "!buffer.empty?"))
    .replace(
        "__PHLEX_ESCAPE__",
        &pick(
            "text.gsub(\"\\\"\", \"&quot;\")",
            "text.gsub(\"\\\"\", \"&quot;\").gsub(\"<\", \"&lt;\").gsub(\">\", \"&gt;\")",
        ),
    )
    .replace("__PHLEX_SEMI__", &pick("", "            elsif name == \"semi\"\n              out << \";\""))
    .replace(
        "__PHLEX_CODE_POINT__",
        &pick(
            "      return \"\" if number > 2147483647\n      if number > 0x10FFFF || (number >= 0xD800 && number <= 0xDFFF)\n        raise ArgumentError, \"invalid byte sequence in UTF-8\"\n      end\n      __phlex_char__(number)",
            "      return \"\\u{FFFD}\" if significant > (radix == 16 ? 6 : 7)\n      return \"\\u{FFFD}\" if number > 0x10FFFF || (number >= 0xD800 && number <= 0xDFFF)\n      __phlex_char__(number)",
        ),
    )
    .replace(
        "__PHLEX_V3_HELPERS__",
        &pick(
        "",
        r#"
    # Phlex 3's `checked_nested_name`.
    def __phlex_check_nested_name__(full)
      lower = full.downcase
      if ["srcdoc", "sandbox", "http-equiv"].include?(__phlex_normalize_name__(lower))
        raise ArgumentError, "Unsafe attribute name detected: #{full}."
      end
      if full.include?(":")
        local = __phlex_normalize_name__(lower[(lower.rindex(":") + 1)..])
        if ["href", "src", "action", "formaction", "lowsrc", "dynsrc", "background", "ping", "xlinkhref", "to", "from", "by", "values"].include?(local)
          raise ArgumentError, "Unsafe attribute name detected: #{full}."
        end
      end
      nil
    end

    def __phlex_normalize_name__(name)
      out = String.new
      name.each_char do |c|
        out << c if (c >= "a" && c <= "z") || c == "-"
      end
      out
    end
"#,
    ),
    )
}

/// The app's classes, a test file's own included: those join
/// `library_classes` only later, for analysis.
fn classes(app: &crate::App) -> impl Iterator<Item = &crate::dialect::LibraryClass> {
    app.library_classes.iter().chain(app.test_modules.iter().flat_map(|tm| tm.inner_classes.iter()))
}

/// A class's superclass as Ruby finds it: the written name looked up from
/// the class's namespace outward (`Base` in `Views::Card` is `Views::Base`
/// when that is declared), the first that names a declared class or a
/// Phlex root. A library class's parent is resolved by now
/// (`written_names`), a test file's class's is still as written.
fn resolved_parent(class: &crate::dialect::LibraryClass, declared: &HashSet<&str>) -> Option<String> {
    let written = class.parent.as_ref()?.0.as_str();
    if let Some(absolute) = written.strip_prefix("::") {
        return Some(absolute.to_string());
    }
    let mut namespace: Vec<&str> = class.name.0.as_str().split("::").collect();
    namespace.pop();
    while !namespace.is_empty() {
        let candidate = format!("{}::{written}", namespace.join("::"));
        if declared.contains(candidate.as_str()) || ROOTS.contains(&candidate.as_str()) {
            return Some(candidate);
        }
        namespace.pop();
    }
    Some(written.to_string())
}

/// The opening of a class that names its superclass: a reopening in
/// another file (`class Card` with no `<`) is an entry of its own.
fn declaration<'a>(app: &'a crate::App, id: &ClassId) -> Option<&'a crate::dialect::LibraryClass> {
    classes(app).find(|c| &c.name == id && c.parent.is_some())
}

/// Every app class that renders through a Phlex root, an app base class
/// in between included.
pub(crate) fn components(app: &crate::App) -> HashSet<ClassId> {
    let declared: HashSet<&str> = classes(app).map(|c| c.name.0.as_str()).collect();
    let mut found: HashSet<ClassId> = HashSet::default();
    loop {
        let before = found.len();
        for class in classes(app) {
            if ROOTS.contains(&class.name.0.as_str()) {
                continue;
            }
            let Some(parent) = resolved_parent(class, &declared) else { continue };
            if ROOTS.contains(&parent.as_str()) || found.contains(&ClassId(Symbol::from(parent.as_str()))) {
                found.insert(class.name.clone());
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

/// The Phlex root a component renders through, following app base classes.
fn root_of(app: &crate::App, id: &ClassId) -> Option<String> {
    let mut current = id.clone();
    for _ in 0..64 {
        let parent = declaration(app, &current)?.parent.as_ref()?;
        if ROOTS.contains(&parent.0.as_str()) {
            return Some(parent.0.as_str().to_string());
        }
        current = parent.clone();
    }
    None
}

/// The method names a component and its app ancestors define: a call to
/// one is the component's own method, even when it is named like an
/// element (`def title`).
fn own_methods(app: &crate::App, id: &ClassId) -> HashSet<String> {
    let mut names: HashSet<String> = HashSet::default();
    let mut current = Some(id.clone());
    for _ in 0..64 {
        let Some(name) = current else { break };
        for class in classes(app).filter(|c| c.name == name) {
            names.extend(class.methods.iter().map(|m| m.name.as_str().to_string()));
        }
        current = declaration(app, &name).and_then(|c| c.parent.clone()).filter(|p| !ROOTS.contains(&p.0.as_str()));
    }
    names
}

pub(super) fn lower_components(app: &mut crate::App, sources: &[SourceFile]) -> IngestResult<()> {
    let selected = components(app);
    if selected.is_empty() {
        return Ok(());
    }
    let v3 = app
        .gem_lock
        .as_ref()
        .and_then(|lock| lock.version_of("phlex"))
        .is_some_and(|v| v.starts_with("3."));
    let mut rewritten: HashMap<ClassId, Vec<RewrittenDef>> = HashMap::default();
    let mut refused: Vec<(ClassId, IngestError)> = Vec::new();
    // Refused before any rewrite: a component whose methods are not all
    // in the one opening the rewrite reads, or one a test file holds.
    for id in &selected {
        let Some(class) = declaration(app, id) else { continue };
        let reason = if classes(app).filter(|c| &c.name == id).count() > 1 {
            format!("`{}` is opened in more than one place, and such a component is not lowered yet", id.0)
        } else if app.test_modules.iter().any(|tm| tm.inner_classes.iter().any(|c| &c.name == id)) {
            format!("`{}` is declared in a test file, and a component there is not lowered yet", id.0)
        } else {
            continue;
        };
        let reason = reason.as_str();
        let source = sources.iter().find(|s| super::sources::file_id(&s.path) == class.parent_span.file);
        let error = match source {
            Some(source) => refuse(source, class.parent_span.start as usize, reason),
            None => IngestError::Unsupported { file: "<phlex>".into(), message: format!("Phlex component: {reason}") },
        };
        refused.push((id.clone(), error));
    }
    let files: HashSet<crate::span::FileId> = classes(app)
        .filter(|c| selected.contains(&c.name) && !refused.iter().any(|(r, _)| r == &c.name))
        .map(|c| c.parent_span.file)
        .collect();
    for source in sources {
        if !files.contains(&super::sources::file_id(&source.path)) {
            continue;
        }
        let parsed = super::prism::parse_silent(source.text.as_bytes());
        for (scope, class) in find_all_classes_with_scope(&parsed.node()) {
            let Some(path) = class_name_path(&class) else { continue };
            let id = ClassId(Symbol::from(scope.iter().chain(path.iter()).cloned().collect::<Vec<_>>().join("::")));
            if !selected.contains(&id) || refused.iter().any(|(r, _)| r == &id) {
                continue;
            }
            let offset = class.location().start_offset();
            if root_of(app, &id).as_deref() != Some(LOWERED_ROOT) {
                let root = root_of(app, &id).unwrap_or_default();
                refused.push((id, refuse(source, offset, &format!("a component that renders through `{root}` is not lowered yet"))));
                continue;
            }
            if rewritten.contains_key(&id) {
                refused.push((id, refuse(source, offset, "a component opened in more than one place is not lowered yet")));
                continue;
            }
            let mut rewriter = Rewriter { source, v3, own: own_methods(app, &id), next: 0, touched: false };
            match rewriter.rewrite_class(&class) {
                Ok(defs) => {
                    rewritten.insert(id, defs);
                }
                Err(e) => refused.push((id, e)),
            }
        }
    }
    for id in &selected {
        if !rewritten.contains_key(id) && !refused.iter().any(|(r, _)| r == id) {
            refused.push((
                id.clone(),
                IngestError::Unsupported {
                    file: "<phlex>".into(),
                    message: format!("Phlex component: cannot find the source of {}", id.0),
                },
            ));
        }
    }
    if !refused.is_empty() {
        refused.sort_by(|a, b| a.0 .0.as_str().cmp(b.0 .0.as_str()));
        // Strict ingest stops at the first refusal; survey mode records
        // each and leaves the class as it was, so the rest of the app is
        // analyzed.
        if !super::survey::is_active() {
            return Err(refused.swap_remove(0).1);
        }
        for (id, error) in &refused {
            rewritten.remove(id);
            super::survey::record(error);
        }
    }
    if rewritten.is_empty() {
        return Ok(());
    }
    synthesize_base(app, v3)?;
    for class in &mut app.library_classes {
        if let Some(defs) = rewritten.get(&class.name) {
            splice(class, defs)?;
        }
    }
    Ok(())
}

/// One instance method of a component, rewritten.
struct RewrittenDef {
    name: String,
    source: String,
    span: Span,
}

fn synthesize_base(app: &mut crate::App, v3: bool) -> IngestResult<()> {
    if app.library_classes.iter().any(|c| c.name.0.as_str() == LOWERED_ROOT) {
        return Ok(());
    }
    let source = base_source(v3);
    let (parsed, diags) = super::prism::scope(|| super::ingest_library_classes(source.as_bytes(), "<phlex>"));
    let parsed = parsed?;
    if !diags.is_empty() || parsed.is_empty() {
        return Err(IngestError::Parse { file: "<phlex>".into(), message: format!("invalid Phlex base: {diags:?}") });
    }
    for mut class in parsed {
        for method in &mut class.methods {
            mark(&mut method.body, Span::synthetic());
        }
        app.library_classes.push(class);
    }
    Ok(())
}

/// Replace the component's instance methods with their rewritten bodies.
fn splice(class: &mut crate::dialect::LibraryClass, defs: &[RewrittenDef]) -> IngestResult<()> {
    let mut src = format!("class {}\n", class.name.0);
    for def in defs {
        src.push_str(&def.source);
        src.push('\n');
    }
    src.push_str("end\n");
    let (parsed, diags) = super::prism::scope(|| super::ingest_library_classes(src.as_bytes(), "<phlex>"));
    let mut parsed = parsed?;
    if !diags.is_empty() || parsed.is_empty() {
        return Err(IngestError::Parse {
            file: "<phlex>".into(),
            message: format!("invalid rewritten Phlex component {}: {diags:?}\n{src}", class.name.0),
        });
    }
    for mut method in parsed.remove(0).methods {
        let Some(def) = defs.iter().find(|d| d.name == method.name.as_str()) else { continue };
        mark(&mut method.body, def.span);
        method.name_span = def.span;
        if let Some(slot) = class.methods.iter_mut().find(|m| m.name == method.name && m.receiver == method.receiver) {
            *slot = method;
        }
    }
    Ok(())
}

/// Every generated node points at the method it came from, except
/// constants: the analyzer resolves a constant with a source position by
/// looking it up in the source index there, so a generated one takes a
/// synthetic position and resolves by name (as in `representable.rs`).
fn mark(expr: &mut Expr, span: Span) {
    expr.span = if matches!(&*expr.node, crate::expr::ExprNode::Const { .. }) { Span::synthetic() } else { span };
    expr.node.for_each_child_mut(&mut |child| mark(child, span));
}

struct Rewriter<'s> {
    source: &'s SourceFile,
    v3: bool,
    own: HashSet<String>,
    next: usize,
    /// Whether the method being rewritten held a Phlex call: one that
    /// held none keeps its ingested body and spans.
    touched: bool,
}

/// What a receiverless call in a component is, for the rewrite.
enum Call {
    Element,
    Void,
    Phlex,
    Other,
}

impl<'s> Rewriter<'s> {
    fn text(&self, start: usize, end: usize) -> &'s str {
        &self.source.text[start..end]
    }

    fn fail(&self, offset: usize, reason: &str) -> IngestError {
        refuse(self.source, offset, reason)
    }

    fn kind(&self, call: &ruby_prism::CallNode<'_>) -> Call {
        if call.receiver().is_some() {
            return Call::Other;
        }
        let name = constant_id_str(&call.name());
        if self.own.contains(name) {
            return Call::Other;
        }
        if ELEMENTS.contains(&name) {
            Call::Element
        } else if VOID_ELEMENTS.contains(&name) {
            Call::Void
        } else if matches!(name, "plain" | "whitespace" | "comment" | "doctype" | "raw" | "render") || UNSUPPORTED.contains(&name) {
            Call::Phlex
        } else {
            Call::Other
        }
    }

    fn rewrite_class(&mut self, class: &ruby_prism::ClassNode<'_>) -> IngestResult<Vec<RewrittenDef>> {
        let mut defs = Vec::new();
        let Some(body) = class.body() else { return Ok(defs) };
        let Some(statements) = body.as_statements_node() else {
            return Err(self.fail(body.location().start_offset(), "a component body with `rescue` or `ensure` is not lowered yet"));
        };
        for stmt in statements.body().iter() {
            let Some(def) = stmt.as_def_node() else { continue };
            if def.receiver().is_some() {
                continue;
            }
            let name = constant_id_str(&def.name()).to_string();
            self.touched = false;
            let source = self.rewrite_def(&def)?;
            if !self.touched {
                continue;
            }
            let span = super::util::def_name_span(&def, &self.source.path);
            defs.push(RewrittenDef { name, source, span });
        }
        Ok(defs)
    }

    fn rewrite_def(&mut self, def: &ruby_prism::DefNode<'_>) -> IngestResult<String> {
        let name = constant_id_str(&def.name());
        let params = def.parameters().map(|p| {
            let l = p.location();
            self.text(l.start_offset(), l.end_offset()).to_string()
        });
        let body = match def.body() {
            None => String::new(),
            Some(body) => {
                if let Some(statements) = body.as_statements_node() {
                    self.statements(&statements)?
                } else if body.as_begin_node().is_some() {
                    return Err(self.fail(body.location().start_offset(), "a method with `rescue` or `ensure` is not lowered yet"));
                } else if let Some(call) = body.as_call_node().filter(|c| !matches!(self.kind(c), Call::Other)) {
                    // An endless method whose body is one Phlex call.
                    self.phlex_call(&call)?
                } else {
                    self.node(&body)?
                }
            }
        };
        Ok(match params {
            Some(params) => format!("def {name}({params})\n{body}\nend"),
            None => format!("def {name}\n{body}\nend"),
        })
    }

    /// A statements node, each Phlex call in statement position rewritten.
    fn statements(&mut self, statements: &ruby_prism::StatementsNode<'_>) -> IngestResult<String> {
        let mut out = String::new();
        for stmt in statements.body().iter() {
            let text = match stmt.as_call_node().filter(|c| !matches!(self.kind(c), Call::Other)) {
                Some(call) => self.phlex_call(&call)?,
                None => self.node(&stmt)?,
            };
            out.push_str(&text);
            out.push('\n');
        }
        Ok(out)
    }

    /// A node's source, each statements node inside it rewritten. A Phlex
    /// call anywhere but in statement position is refused: its value is
    /// what Ruby would use, and the rewrite has none.
    fn node(&mut self, node: &ruby_prism::Node<'_>) -> IngestResult<String> {
        let mut finder = Finder { rewriter: self, statements: Vec::new(), error: None };
        ruby_prism::Visit::visit(&mut finder, node);
        let Finder { statements: mut rewritten, error, .. } = finder;
        if let Some(error) = error {
            return Err(error);
        }
        // Source order: a modifier `if` visits its predicate first.
        rewritten.sort_by_key(|(start, _, _)| *start);
        let loc = node.location();
        let (start, end) = (loc.start_offset(), loc.end_offset());
        let mut out = String::new();
        let mut at = start;
        for (s, e, text) in rewritten {
            out.push_str(self.text(at, s));
            // Several lines where the source had one statements node: in
            // parentheses, so a modifier (`div { } if x`) still governs
            // them all, and nothing follows on a line of its own.
            let text = text.trim_end_matches('\n');
            if text.contains('\n') {
                out.push_str(&format!("(\n{text}\n)"));
            } else {
                out.push_str(text);
            }
            at = e;
        }
        out.push_str(self.text(at, end));
        Ok(out)
    }

    fn fresh(&mut self) -> usize {
        self.next += 1;
        self.next
    }

    /// A Phlex call in statement position, as Ruby that appends to the buffer.
    fn phlex_call(&mut self, call: &ruby_prism::CallNode<'_>) -> IngestResult<String> {
        self.touched = true;
        let offset = call.location().start_offset();
        let name = constant_id_str(&call.name()).to_string();
        let args: Vec<ruby_prism::Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let block = call.block();
        if block.as_ref().is_some_and(|b| b.as_block_argument_node().is_some()) {
            return Err(self.fail(offset, &format!("`{name}` with a block argument (`&`) is not lowered yet")));
        }
        let block = block.and_then(|b| b.as_block_node());
        match self.kind(call) {
            Call::Element | Call::Void => {
                let void = VOID_ELEMENTS.contains(&name.as_str());
                let attrs = match args.as_slice() {
                    [] => Vec::new(),
                    [hash] if hash.as_keyword_hash_node().is_some() => {
                        let pairs = hash.as_keyword_hash_node().unwrap().elements();
                        self.attributes(pairs.iter().collect(), offset)?
                    }
                    _ => {
                        return Err(self.fail(offset, &format!("`{name}` with arguments other than keyword attributes is not lowered yet")))
                    }
                };
                if void {
                    if block.is_some() {
                        return Err(self.fail(offset, &format!("`{name}` is a void element and takes no block")));
                    }
                    return Ok(open_tag(&name, &attrs, ">"));
                }
                let close = format!("</{name}>");
                match block {
                    None => Ok(open_tag(&name, &attrs, &format!(">{close}"))),
                    Some(block) => {
                        let content = self.content(&block, &name)?;
                        Ok(format!("{}\n{content}{}", open_tag(&name, &attrs, ">"), append(&close)))
                    }
                }
            }
            Call::Phlex => match name.as_str() {
                "plain" => {
                    if block.is_some() || args.len() != 1 {
                        return Err(self.fail(offset, "`plain` takes one argument and no block"));
                    }
                    let arg = &args[0];
                    if let Some(text) = super::util::string_value(arg).filter(|_| arg.as_string_node().is_some()) {
                        return Ok(append(&escape_text(&text)));
                    }
                    Ok(format!("__phlex_text__({})", self.node(arg)?))
                }
                "whitespace" if args.is_empty() && block.is_none() => Ok(append(" ")),
                "doctype" if args.is_empty() && block.is_none() => Ok(append("<!doctype html>")),
                "comment" if args.is_empty() => match block {
                    None => Ok(append("<!--  -->")),
                    Some(block) => {
                        let content = self.content(&block, "comment")?;
                        Ok(format!("{}\n{content}{}", append("<!-- "), append(" -->")))
                    }
                },
                "raw" => {
                    let inner = match args.as_slice() {
                        [arg] if block.is_none() => arg.as_call_node().filter(|c| {
                            c.receiver().is_none() && constant_id_str(&c.name()) == "safe" && c.block().is_none()
                        }),
                        _ => None,
                    };
                    let Some(safe) = inner else {
                        return Err(self.fail(offset, "only `raw(safe(...))` is lowered yet"));
                    };
                    let safe_args: Vec<_> = safe.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                    let [value] = safe_args.as_slice() else {
                        return Err(self.fail(offset, "`safe` takes one argument"));
                    };
                    Ok(format!("@__phlex_out << ({}).to_s", self.node(value)?))
                }
                "render" => {
                    let [component] = args.as_slice() else {
                        return Err(self.fail(offset, "`render` takes one component"));
                    };
                    let Some((construction, content)) = self.rendered(component, offset)? else {
                        return Err(self.fail(offset, "only `render SomeComponent.new(...)` is lowered yet"));
                    };
                    // `render`'s own block wins over one given to the component, as in Phlex.
                    let content = match block {
                        Some(block) => Some(self.content_block(&block)?),
                        None => content,
                    };
                    Ok(match content {
                        Some(content) => format!("({construction}).__phlex_render__(@__phlex_out) {content}"),
                        None => format!("({construction}).__phlex_render__(@__phlex_out)"),
                    })
                }
                _ => Err(self.fail(offset, &format!("`{name}` is not lowered yet"))),
            },
            Call::Other => unreachable!("only Phlex calls are rewritten"),
        }
    }

    /// The component `render` is given, as the Ruby that constructs it, and
    /// the content block that came with it: `SomeComponent.new(...)`; in
    /// Phlex 2 a block on `new` is the content (Phlex 3 passes it to
    /// `initialize`, as plain Ruby does); in Phlex 3 `.with_content { }`.
    fn rendered(&mut self, component: &ruby_prism::Node<'_>, offset: usize) -> IngestResult<Option<(String, Option<String>)>> {
        let Some(call) = component.as_call_node() else { return Ok(None) };
        let is_new = |c: &ruby_prism::CallNode<'_>| {
            constant_id_str(&c.name()) == "new"
                && c.receiver().is_some_and(|r| r.as_constant_read_node().is_some() || r.as_constant_path_node().is_some())
        };
        if constant_id_str(&call.name()) == "with_content" {
            let Some(inner) = call.receiver().and_then(|r| r.as_call_node()).filter(|c| is_new(c) && c.block().is_none()) else {
                return Ok(None);
            };
            if !self.v3 {
                return Err(self.fail(offset, "`with_content` is Phlex 3's; the locked Phlex is 2"));
            }
            let block = match call.block().and_then(|b| b.as_block_node()) {
                Some(block) if call.arguments().is_none() => block,
                _ => return Err(self.fail(offset, "`with_content` takes one block")),
            };
            let construction = self.node(&inner.as_node())?;
            return Ok(Some((construction, Some(self.content_block(&block)?))));
        }
        if !is_new(&call) {
            return Ok(None);
        }
        match call.block() {
            Some(block) if !self.v3 => {
                let Some(block) = block.as_block_node() else {
                    return Err(self.fail(offset, "a component given a block argument (`&`) is not lowered yet"));
                };
                // The construction without its block, then the block as content.
                let receiver = call.receiver().expect("`new` has a constant receiver");
                let receiver = self.text(receiver.location().start_offset(), receiver.location().end_offset()).to_string();
                let mut arguments = Vec::new();
                for argument in call.arguments().map(|a| a.arguments().iter().collect::<Vec<_>>()).unwrap_or_default() {
                    arguments.push(self.node(&argument)?);
                }
                let construction = format!("{receiver}.new({})", arguments.join(", "));
                Ok(Some((construction, Some(self.content_block(&block)?))))
            }
            _ => Ok(Some((self.node(component)?, None))),
        }
    }

    /// A content block, as a block for `__phlex_render__`: its parameters
    /// kept, its statements rewritten. It stays a block of the method it is
    /// written in, so `self` is the component that renders, as in Phlex.
    /// Ending in a Phlex call, it ends in `nil`, the value Phlex's call has,
    /// so its value is never taken for content.
    fn content_block(&mut self, block: &ruby_prism::BlockNode<'_>) -> IngestResult<String> {
        let params = block
            .parameters()
            .map(|p| {
                let l = p.location();
                self.text(l.start_offset(), l.end_offset()).to_string()
            })
            .unwrap_or_default();
        let body = match block.body() {
            None => String::new(),
            Some(body) => {
                let Some(statements) = body.as_statements_node() else {
                    return Err(self.fail(body.location().start_offset(), "a content block with `rescue` or `ensure` is not lowered yet"));
                };
                let ends_in_call = statements
                    .body()
                    .iter()
                    .last()
                    .and_then(|s| s.as_call_node())
                    .is_some_and(|c| !matches!(self.kind(&c), Call::Other));
                let mut text = self.statements(&statements)?;
                if ends_in_call {
                    text.push_str("nil\n");
                }
                text
            }
        };
        Ok(format!("do {params}\n{body}end"))
    }

    /// An element's block: its statements, then its value written when it
    /// wrote nothing.
    fn content(&mut self, block: &ruby_prism::BlockNode<'_>, element: &str) -> IngestResult<String> {
        let offset = block.location().start_offset();
        if block.parameters().is_some() {
            return Err(self.fail(offset, &format!("a `{element}` block with parameters is not lowered yet")));
        }
        let Some(body) = block.body() else { return Ok(String::new()) };
        let Some(statements) = body.as_statements_node() else {
            return Err(self.fail(offset, &format!("a `{element}` block with `rescue` or `ensure` is not lowered yet")));
        };
        if let Some((at, word)) = escaping_jump(&body) {
            return Err(self.fail(at, &format!("`{word}` in a `{element}` block is not lowered yet")));
        }
        let stmts: Vec<_> = statements.body().iter().collect();
        // A block that is one String literal: Phlex writes it escaped.
        if let [only] = stmts.as_slice() {
            if only.as_string_node().is_some() {
                let text = super::util::string_value(only).unwrap_or_default();
                return Ok(format!("{}\n", append(&escape_text(&text))));
            }
        }
        let rewritten = self.statements(&statements)?;
        // Ending in a Phlex call: the block's value is nil, nothing more to write.
        let ends_in_call = stmts
            .last()
            .and_then(|s| s.as_call_node())
            .is_some_and(|c| !matches!(self.kind(&c), Call::Other));
        // Ending in `each`: its value is the collection, which Phlex never
        // writes. (Not `times`: an Integer is written.)
        let ends_in_each = stmts.last().and_then(|s| s.as_call_node()).is_some_and(|c| {
            c.receiver().is_some()
                && c.block().is_some_and(|b| b.as_block_node().is_some())
                && matches!(constant_id_str(&c.name()), "each" | "each_with_index")
        });
        if ends_in_call || ends_in_each {
            return Ok(rewritten);
        }
        let n = self.fresh();
        Ok(format!(
            "__phlex_len_{n} = @__phlex_out.length\n__phlex_value_{n} = begin\n{rewritten}end\n__phlex_text__(__phlex_value_{n}) if @__phlex_out.length == __phlex_len_{n}\n"
        ))
    }

    /// Literal keyword attributes, serialized as Phlex does.
    /// An element's keyword attributes: a literal value serialized now, any
    /// other written by `__phlex_attr__` when the element renders.
    fn attributes(&mut self, pairs: Vec<ruby_prism::Node<'_>>, offset: usize) -> IngestResult<Vec<Part>> {
        let mut parts = Vec::new();
        for pair in pairs {
            let Some(assoc) = pair.as_assoc_node() else {
                return Err(self.fail(offset, "a `**` splat in attributes is not lowered yet"));
            };
            let key = assoc.key();
            let raw_key = key_name(&key).ok_or_else(|| self.fail(offset, "an attribute key must be a literal Symbol or String"))?;
            let value = assoc.value();
            match literal(&value) {
                Some(literal) => {
                    let mut out = String::new();
                    self.attribute(&raw_key, &literal, &mut out).map_err(|reason| self.fail(offset, &reason))?;
                    parts.push(Part::Static(out));
                }
                None => {
                    let code = self.dynamic_attribute(&raw_key, &value).map_err(|e| match e {
                        Ok(reason) => self.fail(value.location().start_offset(), &reason),
                        Err(e) => e,
                    })?;
                    parts.push(Part::Dynamic(code));
                }
            }
        }
        Ok(parts)
    }

    /// The call that writes an attribute whose value is known only at run
    /// time. Its name is checked now, as for a literal value; Phlex checks
    /// it only for a truthy value, so this refuses a little more.
    fn dynamic_attribute(&mut self, key: &Key, value: &ruby_prism::Node<'_>) -> Result<String, Result<String, IngestError>> {
        let (name, lower) = checked_name(key).map_err(Ok)?;
        if name == "style" && matches!(key, Key::Symbol(_)) {
            return Err(Ok("a `style:` value known only at run time is not lowered yet".into()));
        }
        let normalize = |s: &str| -> String { s.chars().filter(|c| c.is_ascii_lowercase() || *c == '-').collect() };
        let reference = if !self.v3 {
            u8::from(REF_ATTRIBUTES_2.contains(&normalize(&lower).as_str()))
        } else {
            let local = normalize(lower.rsplit(':').next().unwrap_or(&lower));
            if local == "values" {
                2
            } else if REF_ATTRIBUTES_3.contains(&local.as_str()) {
                1
            } else if local == "data" {
                3
            } else {
                0
            }
        };
        let expr = self.node(value).map_err(Err)?;
        Ok(format!("__phlex_attr__({}, ({expr}), {reference})", ruby_string(&name)))
    }

    fn attribute(&self, key: &Key, value: &Literal, out: &mut String) -> Result<(), String> {
        if matches!(value, Literal::Nil | Literal::False) {
            // Phlex skips a falsy value before it looks at the name.
            return Ok(());
        }
        let (name, lower) = checked_name(key)?;
        if name == "style" && matches!(key, Key::Symbol(_)) {
            if matches!(value, Literal::Hash(_) | Literal::Array(_)) {
                return Err("a `style:` Hash or Array is not lowered yet".into());
            }
        }
        let reference = self.reference(&lower, value);
        if reference.is_some() && matches!(value, Literal::Hash(_)) {
            return Err(format!("a Hash given to the reference attribute `{name}`"));
        }
        let text = match value {
            Literal::Nil | Literal::False => return Ok(()),
            Literal::True => {
                out.push(' ');
                out.push_str(&name);
                return Ok(());
            }
            Literal::Str(s) => s.clone(),
            Literal::Sym(s) => s.replace('_', "-"),
            Literal::Int(i) => i.to_string(),
            Literal::Hash(pairs) => return self.nested(pairs, &format!("{name}-"), out),
            Literal::Array(items) => match tokens(items, self.v3)? {
                Some(t) => t,
                None => return Ok(()),
            },
        };
        let escaped = self.escape_value(&text);
        if let Some(list) = reference {
            // Phlex checks the escaped value, as it writes it.
            match unsafe_reference(&escaped, list, self.v3) {
                Some(true) => return Ok(()),
                Some(false) => {}
                None => return Err(format!("`{name}`'s value holds a character reference to an invalid code point, which Phlex 2 raises on")),
            }
        }
        out.push_str(&format!(" {name}=\"{escaped}\""));
        Ok(())
    }

    /// Whether an attribute is checked for `javascript:`, by its lowercase
    /// name: `Some(true)` for a list of references (Phlex 3's `values`).
    /// Phlex 2 normalizes the name (`a-z` and `-` kept); Phlex 3 takes the
    /// part after a namespace prefix (`x:href`), and checks `data` too
    /// unless its value is a Hash that expands into `data-*`.
    fn reference(&self, lower: &str, value: &Literal) -> Option<bool> {
        let normalize = |s: &str| -> String { s.chars().filter(|c| c.is_ascii_lowercase() || *c == '-').collect() };
        if !self.v3 {
            return REF_ATTRIBUTES_2.contains(&normalize(lower).as_str()).then_some(false);
        }
        let local = normalize(lower.rsplit(':').next().unwrap_or(lower));
        if REF_ATTRIBUTES_3.contains(&local.as_str()) {
            return Some(local == "values");
        }
        (local == "data" && !matches!(value, Literal::Hash(_))).then_some(false)
    }

    fn nested(&self, pairs: &[(Key, Literal)], base: &str, out: &mut String) -> Result<(), String> {
        for (key, value) in pairs {
            if matches!(value, Literal::Nil | Literal::False) {
                continue;
            }
            let (prefix, name) = if matches!(key, Key::Symbol(s) if s == "_") {
                (base.trim_end_matches('-').to_string(), String::new())
            } else {
                let name = key.name();
                check_name(&name)?;
                (base.to_string(), name)
            };
            let full = format!("{prefix}{name}");
            if !matches!(value, Literal::Hash(_)) {
                check_nested_name(&full)?;
            }
            match value {
                Literal::Nil | Literal::False => {}
                Literal::True => out.push_str(&format!(" {full}")),
                Literal::Str(s) => out.push_str(&format!(" {full}=\"{}\"", self.escape_value(s))),
                Literal::Sym(s) => out.push_str(&format!(" {full}=\"{}\"", self.escape_value(&s.replace('_', "-")))),
                Literal::Int(i) => out.push_str(&format!(" {full}=\"{i}\"")),
                Literal::Hash(inner) => self.nested(inner, &format!("{full}-"), out)?,
                Literal::Array(items) => {
                    if let Some(t) = tokens(items, self.v3)? {
                        out.push_str(&format!(" {full}=\"{}\"", self.escape_value(&t)));
                    }
                }
            }
        }
        Ok(())
    }

    /// Phlex's attribute value escape: `"` in 2.x, and `<`, `>` in 3.x too.
    fn escape_value(&self, s: &str) -> String {
        let s = s.replace('"', "&quot;");
        if self.v3 {
            s.replace('<', "&lt;").replace('>', "&gt;")
        } else {
            s
        }
    }
}

/// Rewrites the outermost statements nodes a node holds, and refuses a
/// Phlex call that is not in statement position or a heredoc.
struct Finder<'r, 's> {
    rewriter: &'r mut Rewriter<'s>,
    /// Each statements node's range and its rewrite.
    statements: Vec<(usize, usize, String)>,
    error: Option<IngestError>,
}

impl Finder<'_, '_> {
    fn check_heredoc(&mut self, start: usize) {
        if self.error.is_none() && self.rewriter.source.text[start..].starts_with("<<") {
            // A heredoc's body lies outside its node: copying the node's
            // source would drop it.
            self.error = Some(self.rewriter.fail(start, "a heredoc in a component method is not lowered yet"));
        }
    }
}

impl<'pr> ruby_prism::Visit<'pr> for Finder<'_, '_> {
    fn visit_statements_node(&mut self, node: &ruby_prism::StatementsNode<'pr>) {
        if self.error.is_some() {
            return;
        }
        let loc = node.location();
        match self.rewriter.statements(node) {
            Ok(text) => self.statements.push((loc.start_offset(), loc.end_offset(), text)),
            Err(e) => self.error = Some(e),
        }
    }

    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        if !matches!(self.rewriter.kind(node), Call::Other) {
            if self.error.is_none() {
                let name = constant_id_str(&node.name());
                let offset = node.location().start_offset();
                self.error = Some(self.rewriter.fail(offset, &format!("`{name}` used as a value is not lowered yet")));
            }
            return;
        }
        ruby_prism::visit_call_node(self, node);
    }

    fn visit_string_node(&mut self, node: &ruby_prism::StringNode<'pr>) {
        // A part of an interpolated string has no opening of its own.
        if let Some(opening) = node.opening_loc() {
            self.check_heredoc(opening.start_offset());
        }
    }

    fn visit_interpolated_string_node(&mut self, node: &ruby_prism::InterpolatedStringNode<'pr>) {
        self.check_heredoc(node.location().start_offset());
        ruby_prism::visit_interpolated_string_node(self, node);
    }

    fn visit_def_node(&mut self, _node: &ruby_prism::DefNode<'pr>) {}
}

/// A `next`, `break` or `redo` that leaves an element block: inlined, it
/// would leave the enclosing method's loop instead.
fn escaping_jump(body: &ruby_prism::Node<'_>) -> Option<(usize, &'static str)> {
    struct Jumps {
        found: Option<(usize, &'static str)>,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Jumps {
        fn visit_next_node(&mut self, node: &ruby_prism::NextNode<'pr>) {
            self.found.get_or_insert((node.location().start_offset(), "next"));
        }
        fn visit_break_node(&mut self, node: &ruby_prism::BreakNode<'pr>) {
            self.found.get_or_insert((node.location().start_offset(), "break"));
        }
        fn visit_redo_node(&mut self, node: &ruby_prism::RedoNode<'pr>) {
            self.found.get_or_insert((node.location().start_offset(), "redo"));
        }
        // A block or loop of its own owns its jumps.
        fn visit_block_node(&mut self, _node: &ruby_prism::BlockNode<'pr>) {}
        fn visit_lambda_node(&mut self, _node: &ruby_prism::LambdaNode<'pr>) {}
        fn visit_while_node(&mut self, _node: &ruby_prism::WhileNode<'pr>) {}
        fn visit_until_node(&mut self, _node: &ruby_prism::UntilNode<'pr>) {}
        fn visit_for_node(&mut self, _node: &ruby_prism::ForNode<'pr>) {}
    }
    let mut jumps = Jumps { found: None };
    ruby_prism::Visit::visit(&mut jumps, body);
    jumps.found
}

#[derive(Clone)]
enum Key {
    Symbol(String),
    Str(String),
}

impl Key {
    /// Phlex's attribute name: a Symbol's `_` become `-`, a String is as written.
    fn name(&self) -> String {
        match self {
            Key::Symbol(s) => s.replace('_', "-"),
            Key::Str(s) => s.clone(),
        }
    }
}

#[derive(Clone)]
enum Literal {
    Nil,
    True,
    False,
    Str(String),
    Sym(String),
    Int(i64),
    Hash(Vec<(Key, Literal)>),
    Array(Vec<Literal>),
}

fn key_name(node: &ruby_prism::Node<'_>) -> Option<Key> {
    if node.as_symbol_node().is_some() {
        return super::util::symbol_value(node).map(Key::Symbol);
    }
    if node.as_string_node().is_some() {
        return super::util::string_value(node).map(Key::Str);
    }
    None
}

fn literal(node: &ruby_prism::Node<'_>) -> Option<Literal> {
    if node.as_nil_node().is_some() {
        return Some(Literal::Nil);
    }
    if node.as_true_node().is_some() {
        return Some(Literal::True);
    }
    if node.as_false_node().is_some() {
        return Some(Literal::False);
    }
    if node.as_string_node().is_some() {
        return super::util::string_value(node).map(Literal::Str);
    }
    if node.as_symbol_node().is_some() {
        return super::util::symbol_value(node).map(Literal::Sym);
    }
    if node.as_integer_node().is_some() {
        return super::util::integer_value(node).map(Literal::Int);
    }
    let elements: Vec<ruby_prism::Node<'_>> = if let Some(hash) = node.as_hash_node() {
        hash.elements().iter().collect()
    } else if let Some(array) = node.as_array_node() {
        return array.elements().iter().map(|e| literal(&e)).collect::<Option<Vec<_>>>().map(Literal::Array);
    } else {
        return None;
    };
    let mut pairs = Vec::new();
    for element in elements {
        let assoc = element.as_assoc_node()?;
        pairs.push((key_name(&assoc.key())?, literal(&assoc.value())?));
    }
    Some(Literal::Hash(pairs))
}

/// Phlex's `generate_nested_tokens` with its defaults: tokens joined by a
/// space, nil skipped, an empty result no attribute at all. Phlex 2 puts
/// the space before every token after the first position, written or not
/// (`[nil, "a"]` is `" a"`), and raises on `false`; Phlex 3 puts it only
/// between written tokens and skips `false`.
fn tokens(items: &[Literal], v3: bool) -> Result<Option<String>, String> {
    let mut buffer = String::new();
    for (i, item) in items.iter().enumerate() {
        let token = match item {
            Literal::Nil => continue,
            Literal::False if v3 => continue,
            Literal::Str(s) => s.clone(),
            Literal::Sym(s) => s.replace('_', "-"),
            Literal::Int(n) => n.to_string(),
            Literal::Array(inner) if !inner.is_empty() => match tokens(inner, v3)? {
                Some(t) => t,
                None => continue,
            },
            Literal::Array(_) => continue,
            _ => return Err("an attribute token that is not a String, Symbol, Integer or Array is not lowered yet".into()),
        };
        let separate = if v3 { !buffer.is_empty() } else { i > 0 };
        if separate {
            buffer.push(' ');
        }
        buffer.push_str(&token);
    }
    Ok(if buffer.is_empty() { None } else { Some(buffer) })
}

/// A top-level attribute's name, checked as Phlex checks it, and its
/// lowercase: no unsafe characters, not empty, no event handler (`on…`),
/// none of `UNSAFE_ATTRIBUTES`, and `id` only as the Symbol `:id`.
fn checked_name(key: &Key) -> Result<(String, String), String> {
    let name = key.name();
    if name.is_empty() {
        return Err("an empty attribute name".into());
    }
    check_name(&name)?;
    let lower = name.to_ascii_lowercase();
    let normalized: String = lower.chars().filter(|c| c.is_ascii_lowercase() || *c == '-').collect();
    if normalized.len() > 2 && normalized.starts_with("on") && !normalized.contains('-') {
        return Err(format!("unsafe attribute name `{name}`"));
    }
    if UNSAFE_ATTRIBUTES.contains(&normalized.as_str()) {
        return Err(format!("unsafe attribute name `{name}`"));
    }
    if lower == "id" && !matches!(key, Key::Symbol(s) if s == "id") {
        return Err("`id` must be the lowercase Symbol `:id`".into());
    }
    Ok((name, lower))
}

/// One attribute of an element: serialized while rewriting, or a call
/// that writes it when the element renders.
enum Part {
    Static(String),
    Dynamic(String),
}

/// The statements that write an element's opening tag, then `tail`.
fn open_tag(name: &str, parts: &[Part], tail: &str) -> String {
    let mut statements = Vec::new();
    let mut pending = format!("<{name}");
    for part in parts {
        match part {
            Part::Static(text) => pending.push_str(text),
            Part::Dynamic(code) => {
                if !pending.is_empty() {
                    statements.push(append(&pending));
                    pending.clear();
                }
                statements.push(code.clone());
            }
        }
    }
    pending.push_str(tail);
    statements.push(append(&pending));
    statements.join("\n")
}

/// Phlex 3's `checked_nested_name`: joined to its base, a nested name can
/// spell an unsafe one (`http: { equiv: }`), or a reference behind a
/// namespace prefix (`x: { "a:href" => }`), whose value is not checked.
/// Refused for Phlex 2 as well, which writes them.
fn check_nested_name(full: &str) -> Result<(), String> {
    let normalize = |s: &str| -> String { s.chars().filter(|c| c.is_ascii_lowercase() || *c == '-').collect() };
    let lower = full.to_ascii_lowercase();
    if UNSAFE_ATTRIBUTES.contains(&normalize(&lower).as_str()) {
        return Err(format!("unsafe attribute name `{full}`"));
    }
    if let Some((_, local)) = lower.rsplit_once(':') {
        if REF_ATTRIBUTES_3.contains(&normalize(local).as_str()) {
            return Err(format!("unsafe attribute name `{full}`"));
        }
    }
    Ok(())
}

/// Phlex's `javascript:` check of a reference attribute's (escaped) value:
/// decode its character references, lowercase it, keep `a-z` and `:`, and
/// look for `javascript:` at the start, or anywhere in a list. `None`
/// where Phlex 2 raises: a reference to a surrogate or past Unicode makes
/// the decoded string invalid UTF-8.
fn unsafe_reference(value: &str, list: bool, v3: bool) -> Option<bool> {
    let decoded = decode_character_references(value, v3)?;
    let kept: String = decoded.to_lowercase().chars().filter(|c| c.is_ascii_lowercase() || *c == ':').collect();
    Some(if list { kept.contains("javascript:") } else { kept.starts_with("javascript:") })
}

/// Phlex's `decode_html_character_references`: three passes, each over the
/// previous one's output, as its three `gsub`s run. `&#x…;` (the `x` either
/// case), then `&#…;`, then a named reference `&name;` (a letter, then one
/// or more letters or digits); the `;` is optional. Only `colon`, `tab`,
/// `newline` (and in Phlex 3 `semi`) are known; any other name decodes to
/// nothing.
fn decode_character_references(value: &str, v3: bool) -> Option<String> {
    let hex = numeric_references(value, 16, v3)?;
    let dec = numeric_references(&hex, 10, v3)?;
    let chars: Vec<char> = dec.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '&' && chars.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic()) {
            let mut end = i + 2;
            while end < chars.len() && chars[end].is_ascii_alphanumeric() {
                end += 1;
            }
            if end - (i + 1) >= 2 {
                let name: String = chars[i + 1..end].iter().collect::<String>().to_ascii_lowercase();
                out.push_str(match name.as_str() {
                    "colon" => ":",
                    "tab" => "\t",
                    "newline" => "\n",
                    "semi" if v3 => ";",
                    _ => "",
                });
                i = if chars.get(end) == Some(&';') { end + 1 } else { end };
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    Some(out)
}

/// One numeric pass: `&#x` and hex digits (`radix` 16) or `&#` and decimal
/// digits. Phlex 2 packs the number (`[n].pack("U*")`): past 0x7FFFFFFF it
/// raises and decodes to nothing, a surrogate or a number past Unicode
/// gives invalid UTF-8 (`None`). Phlex 3 decodes those to U+FFFD, as it
/// does a number with more digits than U+10FFFF needs.
fn numeric_references(value: &str, radix: u32, v3: bool) -> Option<String> {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '&' && chars.get(i + 1) == Some(&'#') {
            let start = if radix == 16 {
                match chars.get(i + 2) {
                    Some('x') | Some('X') => i + 3,
                    _ => usize::MAX,
                }
            } else {
                i + 2
            };
            if start != usize::MAX {
                let mut end = start;
                while end < chars.len() && chars[end].is_digit(radix) && chars[end].is_ascii() {
                    end += 1;
                }
                if end > start {
                    let digits: String = chars[start..end].iter().collect();
                    let significant = digits.trim_start_matches('0');
                    let max_len = if radix == 16 { 6 } else { 7 };
                    let number = if significant.len() > 10 { None } else { u64::from_str_radix(if significant.is_empty() { "0" } else { significant }, radix).ok() };
                    let decoded = if v3 {
                        match number {
                            _ if significant.len() > max_len => Some('\u{FFFD}'),
                            Some(n) => Some(u32::try_from(n).ok().and_then(char::from_u32).unwrap_or('\u{FFFD}')),
                            None => Some('\u{FFFD}'),
                        }
                    } else {
                        match number {
                            Some(n) if n <= 0x7FFF_FFFF => match u32::try_from(n).ok().and_then(char::from_u32) {
                                Some(c) => Some(c),
                                None => return None,
                            },
                            _ => None,
                        }
                    };
                    if let Some(c) = decoded {
                        out.push(c);
                    }
                    i = if chars.get(end) == Some(&';') { end + 1 } else { end };
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    Some(out)
}

/// Phlex's `UNSAFE_ATTRIBUTE_NAME_CHARS`: `<>&"'/=`, whitespace and NUL.
fn check_name(name: &str) -> Result<(), String> {
    if name.chars().any(|c| "<>&\"'/=\0".contains(c) || c.is_whitespace()) {
        return Err(format!("unsafe attribute name `{name}`"));
    }
    Ok(())
}

/// Text written into an element, escaped as Phlex escapes it
/// (`ERB::Escape.html_escape`).
fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// `@__phlex_out << "<literal>"`.
fn append(text: &str) -> String {
    format!("@__phlex_out << {}", ruby_string(text))
}

/// A double-quoted Ruby literal for `s`.
fn ruby_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '#' => out.push_str("\\#"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn refuse(source: &SourceFile, offset: usize, reason: &str) -> IngestError {
    let (line, column) = source.line_col(offset as u32);
    IngestError::Unsupported {
        file: source.path.clone(),
        message: format!("{line}:{column}: Phlex component: {reason}"),
    }
}
