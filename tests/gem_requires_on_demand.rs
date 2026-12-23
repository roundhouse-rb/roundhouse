//! The Ruby tree loads the gems its app has, as Bundler does, not every gem it knows that is installed.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

/// The gems `runtime/gem_facades.rb` requires in the tree emitted for `app`.
fn facade_requires(app: emit_and_run::Overlay) -> Vec<String> {
    let (tree, errors) = app.emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:?}");
    let facades = std::fs::read_to_string(tree.join("runtime/gem_facades.rb")).unwrap();
    let list = facades.lines().find(|line| line.ends_with("].each do |gem_name|")).unwrap();
    list.split('"').skip(1).step_by(2).map(String::from).collect()
}

#[test]
fn a_tree_loads_the_gems_its_app_has_and_no_other_installed_one() {
    let runtime = ["nokogiri", "rails-html-sanitizer"];
    // Its lock resolves rubyzip too, for selenium-webdriver, which Bundler does not require by itself.
    assert_eq!(facade_requires(emit_and_run::real_blog()), runtime);
    let named = emit_and_run::real_blog()
        .write("app/services/tokens.rb", "# Faraday is not used here.\nclass Tokens\n  def self.read(token)\n    JWT.decode(token, nil, false)\n  end\nend\n");
    assert_eq!(facade_requires(named), ["nokogiri", "rails-html-sanitizer", "jwt"]);
    // As Bundler loads it: `request :retry` or a gem's own hooks name no constant.
    let declared = emit_and_run::real_blog()
        .edit("Gemfile.lock", "    debug (1.11.1)\n", "    debug (1.11.1)\n    faraday-retry (2.3.0)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  faraday-retry\n");
    assert_eq!(facade_requires(declared), ["nokogiri", "rails-html-sanitizer", "faraday/retry"]);
}

#[test]
fn a_gem_only_a_restored_app_file_names_is_loaded() {
    // The scaffold's façade of this file names the gem in comments alone.
    let app = emit_and_run::real_blog().write(
        "app/models/html_encoder.rb",
        "module HtmlEncoder\n  HTML_ENTITIES = HTMLEntities.new\n\n  class << self\n    def encode(string, type = :decimal)\n      HTML_ENTITIES.encode(string, type)\n    end\n  end\nend\n",
    );
    assert_eq!(facade_requires(app), ["htmlentities", "nokogiri", "rails-html-sanitizer"]);
}

#[test]
fn a_gem_an_extension_requires_is_loaded_without_the_app_declaring_it() {
    let app = emit_and_run::real_blog()
        .write("roundhouse.yml", "extensions: [config/rh]\n")
        .write("config/rh/gems.yml", "lock_gated_requires:\n  - {require: jwt, gem: jwt}\n")
        .edit("Gemfile.lock", "    debug (1.11.1)\n", "    debug (1.11.1)\n    jwt (2.10.1)\n");
    assert_eq!(facade_requires(app), ["nokogiri", "rails-html-sanitizer", "jwt"]);
}

#[test]
fn a_gem_only_a_migration_names_is_loaded() {
    let app = emit_and_run::real_blog().write(
        "db/migrate/20991231000000_encode_titles.rb",
        "class EncodeTitles < ActiveRecord::Migration[8.1]\n  def up\n    HTMLEntities.new.encode(\"a\")\n  end\nend\n",
    );
    assert_eq!(facade_requires(app), ["htmlentities", "nokogiri", "rails-html-sanitizer"]);
}

#[test]
fn bundler_and_the_tar_library_load_when_they_are_first_named() {
    emit_and_run::real_blog()
        .run_ruby(
            "loaded = ->(file) { $LOADED_FEATURES.any? { |f| f.end_with?(file) } }\n\
             raise 'tar' if loaded.('/rubygems/package.rb')\n\
             raise 'defined' unless defined?(Bundler) && defined?(Gem::Package)\n\
             raise 'use' unless Bundler.respond_to?(:with_unbundled_env) && Gem::Package::TarWriter.is_a?(Class)\n\
             raise 'not loaded' unless loaded.('/bundler.rb') && loaded.('/rubygems/package.rb')\n",
        )
        .assert_passes();
}
