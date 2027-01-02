//! Liquid's filters for Spinel. The gem mixes each module of filters into a class it makes as a template renders
//! (`Class.new(StrainerTemplate) { include filter }`), which a compiled program cannot do. The modules an app passes are written
//! in its source (`register_filter(Money)`, `render(assigns, filters: [Money])`), so each gets its class here, and a strainer asks
//! the classes of the modules it was given, the last first. Each class holds every other module too: a filter may call another's.
//! A module passed some other way has no class, and raises with its name.

use std::path::{Path, PathBuf};

use ruby_prism::{Node, Visit};

use super::module_factory::collect_rb;
use super::util::{class_name_path, constant_id_str, constant_path_of, module_name_path, symbol_value};
use crate::vfs::Vfs;

/// The text of `path` where it is the file that makes the classes.
pub(super) fn strainer<V: Vfs + ?Sized>(path: &Path, vfs: &V, dir: &Path) -> Option<Vec<u8>> {
    path.ends_with("liquid/strainer_template.rb").then(|| text(&passed(vfs, dir)).into_bytes())
}

fn passed<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Vec<String> {
    let mut sources: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for root in ["app", "lib", "config", "test", "spec"] {
        collect_rb(vfs, &dir.join(root), &mut sources);
    }
    let mut found = Passed::default();
    for (_, bytes) in &sources {
        found.visit(&ruby_prism::parse(bytes).node());
    }
    found.passed()
}

#[derive(Default)]
struct Passed {
    scope: Vec<String>,
    modules: Vec<String>,
    /// Each name passed as a filter, with the namespaces it is read in.
    named: Vec<(Vec<String>, String)>,
    /// `FILTERS = [Money].freeze`, and what it lists, read where it stands.
    lists: Vec<(String, Passed)>,
}

impl Passed {
    /// The modules passed, each once, in full.
    fn passed(&self) -> Vec<String> {
        let mut modules: Vec<String> = Vec::new();
        let mut named: Vec<&(Vec<String>, String)> = self.named.iter().rev().collect();
        let mut opened: Vec<&str> = Vec::new();
        while let Some((scope, name)) = named.pop() {
            for full in (0..=scope.len()).rev().map(|n| [&scope[..n], std::slice::from_ref(name)].concat().join("::")) {
                if self.modules.contains(&full) {
                    if !modules.contains(&full) {
                        modules.push(full);
                    }
                    break;
                }
                if let Some((list, held)) = self.lists.iter().find(|(list, _)| *list == full) {
                    if !opened.contains(&list.as_str()) {
                        opened.push(list);
                        named.extend(held.named.iter().rev());
                    }
                    break;
                }
            }
        }
        modules
    }
    fn name(&mut self, node: &Node<'_>) {
        if let Some(array) = node.as_array_node() {
            array.elements().iter().for_each(|e| self.name(&e));
        } else if let Some(path) = constant_path_of(node) {
            self.named.push((self.scope.clone(), path.join("::")));
        }
    }
}

impl<'pr> Visit<'pr> for Passed {
    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        let held = self.scope.len();
        self.scope.extend(class_name_path(node).map(|p| p.join("::")));
        ruby_prism::visit_class_node(self, node);
        self.scope.truncate(held);
    }
    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        let held = self.scope.len();
        self.scope.extend(module_name_path(node).map(|p| p.join("::")));
        self.modules.push(self.scope.join("::"));
        ruby_prism::visit_module_node(self, node);
        self.scope.truncate(held);
    }
    fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
        let value = node.value();
        let frozen = value.as_call_node().filter(|c| constant_id_str(&c.name()) == "freeze").and_then(|c| c.receiver());
        let mut held = Passed { scope: self.scope.clone(), ..Passed::default() };
        let list = frozen.unwrap_or(value);
        if list.as_array_node().is_some() {
            held.name(&list);
        }
        if !held.named.is_empty() {
            let full = [&self.scope[..], &[constant_id_str(&node.name()).to_string()]].concat().join("::");
            self.lists.push((full, held));
        }
        ruby_prism::visit_constant_write_node(self, node);
    }
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        if matches!(constant_id_str(&node.name()), "register_filter" | "register_filters" | "add_filters")
            && let Some(args) = node.arguments()
        {
            args.arguments().iter().for_each(|a| self.name(&a));
        }
        ruby_prism::visit_call_node(self, node);
    }
    fn visit_assoc_node(&mut self, node: &ruby_prism::AssocNode<'pr>) {
        if symbol_value(&node.key()).as_deref() == Some("filters") {
            self.name(&node.value());
        }
        ruby_prism::visit_assoc_node(self, node);
    }
}

fn text(modules: &[String]) -> String {
    let class = |name: &str, module: &str, others: &str| {
        format!("  class {name} < StrainerTemplate\n    include StandardFilters\n{others}    NAMES = {module}.public_instance_methods.map(&:to_s)\n    def names = NAMES\n  end\n\n")
    };
    let mut classes = class("StandardStrainer", "StandardFilters", "");
    let mut whens = String::from("      when \"Liquid::StandardFilters\" then StandardStrainer.new(context)\n");
    for (i, module) in modules.iter().enumerate() {
        // The class's own module last, whose methods answer.
        let others: String = modules.iter().filter(|m| *m != module).chain([module]).map(|m| format!("    include ::{m}\n")).collect();
        classes += &class(&format!("AppStrainer{i}"), &format!("::{module}"), &others);
        whens += &format!("      when {module:?} then AppStrainer{i}.new(context)\n");
    }
    format!(
        r#"# frozen_string_literal: true

module Liquid
  class StrainerTemplate
    def initialize(context)
      @context = context
    end

    def names = []
    def invokable?(method) = names.include?(method.to_s)
  end

{classes}  class Strainer
    def initialize(context, filters)
      @context = context
      @parts = filters.reverse.map {{ |filter| Strainer.part(filter, context) }}
    end

    def self.part(filter, context)
      case filter.name
{whens}      else raise NotImplementedError, "the app's code does not name #{{filter.name}} where it passes a Liquid filter"
      end
    end

    def self.names_of(filters) = filters.flat_map {{ |filter| part(filter, nil).names }}.uniq

    def invoke(method, *args)
      part = @parts.find {{ |candidate| candidate.invokable?(method) }}
      if part
        part.send(method, *args)
      elsif @context.strict_filters
        raise Liquid::UndefinedFilter, "undefined filter #{{method}}"
      else
        args.first
      end
    rescue ::ArgumentError => e
      raise Liquid::ArgumentError, e.message, e.backtrace
    end
  end
end
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_modules_passed_are_named_from_where_they_are_read() {
        let mut found = Passed::default();
        found.visit(&ruby_prism::parse(b"class Post::Letter\n  module Loud\n  end\n  def go = t.render({}, filters: [Loud, Money])\nend\nmodule Money\nend\nLiquid::Template.register_filter(Money)\n").node());
        assert_eq!(found.modules, ["Post::Letter::Loud", "Money"]);
        let scope = vec!["Post::Letter".to_string()];
        assert_eq!(found.named, [(scope.clone(), "Loud".to_string()), (scope, "Money".to_string()), (vec![], "Money".to_string())]);
    }

    #[test]
    fn a_list_held_in_a_constant_is_what_it_lists() {
        let mut found = Passed::default();
        found.visit(&ruby_prism::parse(b"module Money\nend\nclass Page\n  module Loud\n  end\n  FILTERS = [Money, Loud].freeze\n  def go = t.render({}, filters: FILTERS)\nend\n").node());
        assert_eq!(found.passed(), ["Money", "Page::Loud"]);
    }

    #[test]
    fn a_module_answers_from_its_own_class() {
        let text = text(&["Loud".to_string(), "Shop::Money".to_string()]);
        assert!(text.contains("  class AppStrainer0 < StrainerTemplate\n    include StandardFilters\n    include ::Shop::Money\n    include ::Loud\n"), "{text}");
        assert!(text.contains("when \"Shop::Money\" then AppStrainer1.new(context)"), "{text}");
    }
}
