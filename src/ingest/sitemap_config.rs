//! sitemap_generator's `config/sitemap.rb`, compiled into the app.
//!
//! The gem runs the file with `SitemapGenerator::Interpreter.run`, which
//! reads it and `instance_eval`s its text on an `Interpreter`; its
//! `SitemapGenerator::Sitemap.create do … end` block is `instance_eval`ed
//! again on the LinkSet's interpreter, where a bare `add` is the
//! LinkSet's and a bare `recent_path` the app's route helper (6.3.0,
//! `interpreter.rb`, `link_set.rb`). No compiled tree can evaluate a file's
//! text, so the file becomes the body of a method of a reopened
//! `SitemapGenerator::Interpreter`, and `run` calls it:
//!
//! ```ruby
//! class SitemapGenerator::Interpreter
//!   include Rails.application.routes.url_helpers
//!   def self.run(opts = {})          # config_file: other than this one raises
//!     …
//!     interpreter = new(opts)
//!     interpreter.roundhouse_sitemap_config
//!     interpreter
//!   end
//!   def roundhouse_sitemap_config
//!     …config/sitemap.rb, with `create do` as `create(yield_sitemap: true) do |__sitemap|`…
//!   end
//! end
//! ```
//!
//! The block takes the LinkSet the gem yields under `yield_sitemap` (its
//! documented form): a bare `sitemap` reads it, and each bare `add` is sent
//! to `SitemapGenerator::Sitemap`, the proxy that delegates to it, so
//! neither tree needs `instance_eval`. The edits stay
//! inside each line, so the file's line numbers stand.
//!
//! What this does not carry is reported at the call and left as written:
//! `group` and `add_to_index`, `self` or an instance variable inside the
//! block (which `instance_eval` would read off the interpreter), `create`
//! given options, a LinkSet setting the Spinel package has no writer for,
//! and a link option other than `priority`, `changefreq`, `lastmod`,
//! `expires` and `host` (the image, video, news, alternate, mobile and
//! pagemap extensions).

use crate::App;
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use super::prism_api::PrismLocation;

pub(super) const CONFIG: &str = "config/sitemap.rb";
/// The LinkSet writers `runtime/gems/sitemap_generator` defines.
const SETTERS: &[&str] = &[
    "default_host", "sitemaps_host", "public_path", "sitemaps_path", "filename", "search_engines", "create_index",
    "compress", "include_root", "max_sitemap_links", "verbose", "yield_sitemap",
];
const LINK_OPTIONS: &[&str] = &["priority", "changefreq", "lastmod", "expires", "host"];
/// Where a bare `add` goes: the proxy delegates it to the LinkSet `create` yields, and the block's parameter, untyped,
/// would send it by name to every class's `add`. A bare `sitemap` stays the parameter: it is that LinkSet, the proxy is not.
const LINK_SET: &str = "SitemapGenerator::Sitemap";

/// Compiles `config/sitemap.rb` into `SitemapGenerator::Interpreter` when the app locks sitemap_generator.
pub(super) fn ingest(app: &mut App, source: &str, path: &str) {
    let (text, gaps) = rewrite(source);
    // (the rewritten text is what the body's spans index, so the gaps are moved onto it)
    let file_id = super::sources::register(path, &text);
    app.sitemap_gaps.extend(gaps.into_iter().map(|(start, end, why)| gap(Span { file: file_id, start, end }, &why)));
    let Ok(body) = super::expr::ingest_ruby_program(&text, path) else {
        app.sitemap_gaps.push(gap(Span { file: file_id, start: 0, end: 0 }, "config/sitemap.rb did not parse once its `create` block was rewritten"));
        return;
    };
    let skeleton = "class SitemapGenerator::Interpreter\n  include Rails.application.routes.url_helpers\n\n  def self.run(opts = {})\n    opts = opts.dup\n    config_file = opts.delete(:config_file)\n    raise SitemapGenerator::SitemapError, \"only config/sitemap.rb is compiled into this build, not #{config_file}\" unless config_file.nil? || File.expand_path(config_file.to_s) == File.expand_path(\"config/sitemap.rb\", Rails.root.to_s)\n    interpreter = new(opts)\n    interpreter.roundhouse_sitemap_config\n    interpreter\n  end\n\n  def roundhouse_sitemap_config\n    nil\n  end\nend\n";
    let parsed = super::prism::scope(|| super::ingest_library_classes(skeleton.as_bytes(), "<sitemap_generator config>")).0;
    let Ok(mut classes) = parsed else {
        app.sitemap_gaps.push(gap(Span { file: file_id, start: 0, end: 0 }, "the compiled sitemap config did not parse"));
        return;
    };
    let Some(mut class) = classes.pop() else { return };
    for method in class.methods_mut().filter(|m| m.name.as_str() == "roundhouse_sitemap_config") {
        method.body = body.clone();
    }
    app.library_classes.push(class);
}

/// A target outside the ruby family has neither the gem nor its package: the compiled config is an error there.
pub(crate) fn refuse(app: &App, target: &str) -> Vec<Diagnostic> {
    app.library_classes
        .iter()
        .filter(|c| c.name.0.as_str() == "SitemapGenerator::Interpreter")
        .flat_map(|c| c.methods().filter(|m| m.name.as_str() == "roundhouse_sitemap_config"))
        .map(|m| {
            Diagnostic::unsupported(
                m.body.span,
                Some(crate::ident::Symbol::from(target)),
                "sitemap_generator",
                "config/sitemap.rb runs through sitemap_generator only on the ruby family and spinel".to_string(),
            )
        })
        .collect()
}

fn gap(span: Span, why: &str) -> Diagnostic {
    Diagnostic::unsupported(span, None, "sitemap_generator", why.to_string())
}

/// The file with each `SitemapGenerator::Sitemap.create do` taking the yielded LinkSet, each bare `add` in its block
/// sent to it and a bare `sitemap` (the interpreter's LinkSet) read as it; and what it leaves as written, as
/// (start, end, why) in the rewritten text.
fn rewrite(source: &str) -> (String, Vec<(u32, u32, String)>) {
    struct Finder<'s> {
        source: &'s [u8],
        param: String,
        edits: Vec<(usize, usize, String)>,
        gaps: Vec<(usize, usize, String)>,
        depth: usize,
    }
    impl Finder<'_> {
        fn text(&self, loc: &ruby_prism::Location<'_>) -> &str {
            std::str::from_utf8(&self.source[loc.start_offset()..loc.end_offset()]).unwrap_or("")
        }
        fn gap(&mut self, loc: &ruby_prism::Location<'_>, why: &str) {
            self.gaps.push((loc.start_offset(), loc.end_offset(), why.to_string()));
        }
        fn check_link_options(&mut self, call: &ruby_prism::CallNode<'_>) {
            let Some(args) = call.arguments() else { return };
            for arg in args.arguments().iter() {
                let entries: Vec<ruby_prism::Node<'_>> = if let Some(h) = arg.as_keyword_hash_node() {
                    h.elements().iter().collect()
                } else if let Some(h) = arg.as_hash_node() {
                    h.elements().iter().collect()
                } else {
                    continue;
                };
                for entry in entries {
                    let Some(assoc) = entry.as_assoc_node() else { continue };
                    let Some(key) = assoc.key().as_symbol_node() else { continue };
                    let name = key.unescaped();
                    let name = std::str::from_utf8(name).unwrap_or("");
                    if !LINK_OPTIONS.contains(&name) {
                        let why = format!("the `{name}:` option of a sitemap link (an extension of sitemap_generator's) is not carried by this build");
                        self.gap(&assoc.location(), &why);
                    }
                }
            }
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Finder<'_> {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let name = std::str::from_utf8(node.name().as_slice()).unwrap_or("").to_string();
            let recv_text = node.receiver().map(|r| self.text(&r.location()).to_string());
            let on_sitemap = recv_text.as_deref().is_some_and(|t| matches!(t, "SitemapGenerator::Sitemap" | "::SitemapGenerator::Sitemap"));
            if on_sitemap && let Some(setter) = name.strip_suffix('=') && !SETTERS.contains(&setter) {
                let why = format!("`SitemapGenerator::Sitemap.{setter} =` is a setting this build's sitemap_generator does not carry");
                self.gap(&node.location(), &why);
            }
            if on_sitemap && name == "create" && let Some(block) = node.block().and_then(|b| b.as_block_node()) {
                if node.arguments().is_some() || block.parameters().is_some() {
                    self.gap(&node.location(), "a `create` given options or block parameters is not compiled; only `create do … end`");
                    return;
                }
                let Some(message) = node.message_loc() else { return };
                // (inside `create()`'s own parentheses when it has them)
                match node.opening_loc() {
                    Some(open) => self.edits.push((open.end_offset(), open.end_offset(), "yield_sitemap: true".to_string())),
                    None => self.edits.push((message.end_offset(), message.end_offset(), "(yield_sitemap: true)".to_string())),
                }
                let opening = block.opening_loc().end_offset();
                self.edits.push((opening, opening, format!(" |{}|", self.param)));
                self.depth += 1;
                if let Some(body) = block.body() {
                    self.visit(&body);
                }
                self.depth -= 1;
                return;
            }
            if self.depth > 0 && node.receiver().is_none() {
                match name.as_str() {
                    "add" => {
                        self.check_link_options(node);
                        if let Some(message) = node.message_loc() {
                            self.edits.push((message.start_offset(), message.start_offset(), format!("{LINK_SET}.")));
                        }
                    }
                    "sitemap" if node.arguments().is_none() && node.block().is_none() => {
                        if let Some(message) = node.message_loc() {
                            // (`sitemap()` too: its parentheses would call the parameter)
                            let end = node.closing_loc().map_or(message.end_offset(), |close| close.end_offset());
                            self.edits.push((message.start_offset(), end, self.param.clone()));
                        }
                    }
                    "group" | "add_to_index" => {
                        let why = format!("sitemap_generator's `{name}` is not carried by this build");
                        self.gap(&node.location(), &why);
                    }
                    _ => {}
                }
            }
            ruby_prism::visit_call_node(self, node);
        }
        fn visit_self_node(&mut self, node: &ruby_prism::SelfNode<'pr>) {
            if self.depth > 0 {
                self.gap(&node.location(), "`self` in a sitemap `create` block is the gem's interpreter, which this build does not carry");
            }
        }
        fn visit_instance_variable_read_node(&mut self, node: &ruby_prism::InstanceVariableReadNode<'pr>) {
            if self.depth > 0 {
                self.gap(&node.location(), "an instance variable in a sitemap `create` block is the gem's interpreter's, which this build does not carry");
            }
        }
        fn visit_instance_variable_write_node(&mut self, node: &ruby_prism::InstanceVariableWriteNode<'pr>) {
            if self.depth > 0 {
                self.gap(&node.location(), "an instance variable in a sitemap `create` block is the gem's interpreter's, which this build does not carry");
            }
            ruby_prism::visit_instance_variable_write_node(self, node);
        }
    }
    // (a name the file does not use, so the parameter shadows none of its locals)
    let mut param = "__sitemap".to_string();
    while source.contains(&param) {
        param.push('_');
    }
    let parsed = ruby_prism::parse(source.as_bytes());
    let mut finder = Finder { source: source.as_bytes(), param, edits: Vec::new(), gaps: Vec::new(), depth: 0 };
    ruby_prism::Visit::visit(&mut finder, &parsed.node());
    let mut edits = finder.edits;
    edits.sort_by_key(|(at, _, _)| *at);
    // An offset of the source as it reads in the rewritten text: past each edit before it, by what the edit grew. A
    // gap's start goes past an insertion made at that very offset (the text it covers follows it), its end does not.
    let moved = |offset: usize, start: bool| -> u32 {
        let grown: isize = edits
            .iter()
            .filter(|(at, end, _)| *at < offset || (start && *at == offset && *end == *at))
            .map(|(at, end, text)| text.len() as isize - (*end as isize - *at as isize))
            .sum();
        (offset as isize + grown) as u32
    };
    let gaps = finder.gaps.iter().map(|(start, end, why)| (moved(*start, true), moved(*end, false), why.clone())).collect();
    let mut text = source.to_string();
    for (start, end, insert) in edits.iter().rev() {
        text.replace_range(*start..*end, insert);
    }
    (text, gaps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_takes_the_yielded_link_set_and_its_bare_adds_go_to_it() {
        let src = "SitemapGenerator::Sitemap.default_host = \"https://x.y\"\nSitemapGenerator::Sitemap.create do\n  add recent_path, priority: 1\n  Story.find_each do |s|\n    add Routes.title_path(s), lastmod: s.created_at\n  end\nend\n";
        let (text, gaps) = rewrite(src);
        assert!(gaps.is_empty(), "{gaps:?}");
        assert_eq!(
            text,
            "SitemapGenerator::Sitemap.default_host = \"https://x.y\"\nSitemapGenerator::Sitemap.create(yield_sitemap: true) do |__sitemap|\n  SitemapGenerator::Sitemap.add recent_path, priority: 1\n  Story.find_each do |s|\n    SitemapGenerator::Sitemap.add Routes.title_path(s), lastmod: s.created_at\n  end\nend\n"
        );
    }

    #[test]
    fn a_bare_sitemap_is_the_link_set_and_the_parameter_shadows_no_local() {
        let src = "__sitemap = \"/archive\"\nSitemapGenerator::Sitemap.create do\n  add __sitemap, host: sitemap.default_host\nend\n";
        let (text, gaps) = rewrite(src);
        assert!(gaps.is_empty(), "{gaps:?}");
        assert_eq!(
            text,
            "__sitemap = \"/archive\"\nSitemapGenerator::Sitemap.create(yield_sitemap: true) do |__sitemap_|\n  SitemapGenerator::Sitemap.add __sitemap, host: __sitemap_.default_host\nend\n"
        );
    }

    #[test]
    fn empty_parentheses_are_kept_apart_from_the_rewrite() {
        let src = "SitemapGenerator::Sitemap.create() do\n  add \"/a\", host: sitemap().default_host\nend\n";
        let (text, _) = rewrite(src);
        assert_eq!(text, "SitemapGenerator::Sitemap.create(yield_sitemap: true) do |__sitemap|\n  SitemapGenerator::Sitemap.add \"/a\", host: __sitemap.default_host\nend\n");
    }

    #[test]
    fn a_gap_points_at_its_text_in_the_rewritten_file() {
        let src = "SitemapGenerator::Sitemap.create do\n  add \"/b\", images: []\nend\n";
        let (text, gaps) = rewrite(src);
        let (start, end, _) = &gaps[0];
        assert_eq!(&text[*start as usize..*end as usize], "images: []");
        // (a gap right after an insertion: the block parameter goes in at `self`'s own offset)
        let src = "SitemapGenerator::Sitemap.create(){self}\n";
        let (text, gaps) = rewrite(src);
        let (start, end, _) = &gaps[0];
        assert_eq!(&text[*start as usize..*end as usize], "self");
    }

    #[test]
    fn what_the_build_does_not_carry_is_reported() {
        let src = "SitemapGenerator::Sitemap.adapter = Foo.new\nSitemapGenerator::Sitemap.create do\n  group(filename: :x) { add \"/a\" }\n  add \"/b\", images: [{ loc: \"i\" }]\n  add @path\nend\n";
        let (_, gaps) = rewrite(src);
        let messages: Vec<&str> = gaps.iter().map(|g| g.2.as_str()).collect();
        assert_eq!(gaps.len(), 4, "{messages:?}");
        assert!(messages.iter().any(|m| m.contains("adapter =")), "{messages:?}");
        assert!(messages.iter().any(|m| m.contains("`group`")), "{messages:?}");
        assert!(messages.iter().any(|m| m.contains("`images:`")), "{messages:?}");
        assert!(messages.iter().any(|m| m.contains("instance variable")), "{messages:?}");
    }
}
