//! sitemap_generator's `config/sitemap.rb`, compiled into the app (`ingest::sitemap_config`): run by
//! `SitemapGenerator::Interpreter.run` as lobsters' recurring task runs it, it writes the sitemap the gem writes. The
//! expected XML is the gem's own (6.3.0) evaluating the same file with ActiveRecord 8.1.4, its links' `lastmod`
//! of now read as `NOW`.

use super::sitemap_generator_contract::{app, script};

#[test]
fn the_compiled_sitemap_config_writes_what_the_gem_writes() {
    app().run_ruby(&script()).assert_passes();
}

/// A target without the gem or its package refuses the config rather than drop it.
#[test]
fn a_strict_target_refuses_the_sitemap_config() {
    let (_tree, errors) = app().emit(roundhouse::project::BuildTarget::Typescript);
    assert!(errors.iter().any(|e| e.contains("config/sitemap.rb runs through sitemap_generator")), "{errors:?}");
}

/// What the build does not carry (here an image extension of a link) is reported at the call.
#[test]
fn an_extension_the_build_does_not_carry_is_reported() {
    let errors = app()
        .write("config/sitemap.rb", "SitemapGenerator::Sitemap.default_host = \"https://example.test\"\nSitemapGenerator::Sitemap.create do\n  add \"/a\", images: [{ loc: \"https://example.test/i.png\" }]\nend\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("`images:` option of a sitemap link")), "{errors:?}");
}
