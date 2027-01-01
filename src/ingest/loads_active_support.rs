//! Which locked gems load Active Support, or a framework over it, when they are required.
//!
//! An emitted tree carries its own `ActiveSupport`: the installed one's `require "active_support"`
//! autoloads classes the tree declares with another superclass, so the program stops at boot
//! (pundit). A gem that takes only `active_support/core_ext/object/blank` and the like boots.

use std::path::{Path, PathBuf};

use ruby_prism::Visit;

use crate::det::HashSet;
use crate::gems::Lockfile;
use crate::vfs::Vfs;

const WHOLE_FRAMEWORKS: &[&str] = &[
    "active_support",
    "active_support/all",
    "active_support/cache",
    "active_support/core_ext",
    "active_support/core_ext/hash",
    "active_support/core_ext/hash/indifferent_access",
    "active_support/hash_with_indifferent_access",
    "active_support/rails",
    "active_model",
    "active_record",
    "active_job",
    "action_controller",
    "action_dispatch",
    "action_mailer",
    "action_pack",
    "action_view",
];

pub(crate) fn is_whole_framework(feature: &str) -> bool {
    WHOLE_FRAMEWORKS.contains(&feature)
}

/// False too for a gem no root holds: what it loads is not known.
pub(super) fn loads_active_support<V: Vfs + ?Sized>(vfs: &V, roots: &[PathBuf], lock: &Lockfile, gem: &str) -> bool {
    if !lock.has("activesupport") && !lock.has("railties") {
        return false;
    }
    let mut read = HashSet::default();
    let mut gem_libs: crate::det::HashMap<String, Option<PathBuf>> = Default::default();
    let mut lib_for = |name: &str| -> Option<PathBuf> {
        gem_libs
            .entry(name.to_string())
            .or_insert_with(|| {
                lock.version_of(name)
                    .and_then(|v| crate::i18n::gems::installed_gem_locked(vfs, roots, lock, name, v))
                    .map(|dir| dir.join("lib"))
            })
            .clone()
    };
    let mut entries: Vec<(String, PathBuf, PathBuf)> = Vec::new();
    let Some(root_lib) = lib_for(gem) else { return false };
    let root_files: Vec<PathBuf> = match lock.gemfile_requires.get(gem) {
        Some(features) => features.iter().map(|f| ruby_file(&root_lib, f)).collect(),
        None => [gem.to_string(), gem.replace('-', "/")]
            .iter()
            .map(|f| ruby_file(&root_lib, f))
            .filter(|f| vfs.exists(f))
            .take(1)
            .collect(),
    };
    for file in root_files {
        entries.push((gem.to_string(), root_lib.clone(), super::source_gems::normalize(&file)));
    }
    while let Some((cur_gem, lib, file)) = entries.pop() {
        if !read.insert(file.clone()) {
            continue;
        }
        let Ok(text) = vfs.read_to_string(&file) else { continue };
        for (relative, feature) in unconditional_requires(&text) {
            let feature = feature.trim_end_matches(".rb");
            let in_gem = ruby_file(if relative { file.parent().unwrap_or(&lib) } else { &lib }, feature);
            if relative || vfs.exists(&in_gem) {
                entries.push((cur_gem.clone(), lib.clone(), super::source_gems::normalize(&in_gem)));
            } else if is_whole_framework(feature) {
                return true;
            } else if let Some(deps) = lock.spec_deps.get(&cur_gem) {
                for dep in deps {
                    let Some(dep_lib) = lib_for(dep) else { continue };
                    let dep_file = ruby_file(&dep_lib, feature);
                    if vfs.exists(&dep_file) {
                        entries.push((dep.clone(), dep_lib, super::source_gems::normalize(&dep_file)));
                        break;
                    }
                }
            }
        }
    }
    false
}

fn ruby_file(dir: &Path, feature: &str) -> PathBuf {
    dir.join(if feature.ends_with(".rb") { feature.to_string() } else { format!("{feature}.rb") })
}

/// Each literal `require` (`false`) and `require_relative` (`true`) that runs whenever the file loads.
fn unconditional_requires(text: &str) -> Vec<(bool, String)> {
    #[derive(Default)]
    struct Finder(Vec<(bool, String)>);
    impl<'pr> Visit<'pr> for Finder {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if node.receiver().is_some() {
                return;
            }
            let relative = match node.name().as_slice() {
                b"require" => false,
                b"require_relative" => true,
                _ => return,
            };
            if let Some(feature) = node.arguments().and_then(|a| a.arguments().iter().next()).and_then(|a| a.as_string_node().map(|s| s.unescaped().to_vec())) {
                self.0.push((relative, String::from_utf8_lossy(&feature).into_owned()));
            }
        }
        // Not walked: `require "pundit/railtie" if defined?(Rails)` loads nothing in a tree without Rails.
        fn visit_if_node(&mut self, _: &ruby_prism::IfNode<'pr>) {}
        fn visit_unless_node(&mut self, _: &ruby_prism::UnlessNode<'pr>) {}
        fn visit_case_node(&mut self, _: &ruby_prism::CaseNode<'pr>) {}
        fn visit_and_node(&mut self, _: &ruby_prism::AndNode<'pr>) {}
        fn visit_or_node(&mut self, _: &ruby_prism::OrNode<'pr>) {}
        fn visit_rescue_node(&mut self, _: &ruby_prism::RescueNode<'pr>) {}
        fn visit_rescue_modifier_node(&mut self, _: &ruby_prism::RescueModifierNode<'pr>) {}
        fn visit_def_node(&mut self, _: &ruby_prism::DefNode<'pr>) {}
        fn visit_lambda_node(&mut self, _: &ruby_prism::LambdaNode<'pr>) {}
    }
    let parsed = ruby_prism::parse(text.as_bytes());
    let mut finder = Finder::default();
    finder.visit(&parsed.node());
    finder.0
}

#[cfg(test)]
mod tests {
    use super::unconditional_requires;

    #[test]
    fn only_a_require_that_always_runs_counts() {
        let text = "require \"a\"\nmodule M\n  require_relative \"b\"\nend\nrequire \"c\" if defined?(Rails)\nbegin\n  require \"d\"\nrescue LoadError\n  require \"e\"\nend\ndef f = require(\"g\")\nautoload :H, \"h\"\ndefined?(I) || require(\"i\")\nActiveSupport.on_load(:j) { require \"j\" }\nrequire k\n";
        let got: Vec<_> = unconditional_requires(text);
        assert_eq!(got, [(false, "a".to_string()), (true, "b".to_string()), (false, "d".to_string())]);
    }
}
