//! sitemap_generator's `config/sitemap.rb`, compiled into the app (`ingest::sitemap_config`): run by
//! `SitemapGenerator::Interpreter.run` as lobsters' recurring task runs it, it writes the sitemap the gem writes. The
//! expected XML is the gem's own (6.3.0) evaluating the same file with ActiveRecord 8.1.4, its links' `lastmod`
//! of now read as `NOW`.
//!
//! Shared by `emit_and_run` (ruby) and `sitemap_generator_spinel` (the Spinel lane).

use super::emit_and_run;

pub const LOCK: &str = "GEM\n  remote: https://rubygems.org/\n  specs:\n    builder (3.3.0)\n    sitemap_generator (6.3.0)\n      builder (~> 3.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  sitemap_generator\n\nBUNDLED WITH\n   2.5.0\n";

pub const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "stories", force: :cascade do |t|
    t.string "title"
    t.integer "score"
    t.datetime "last_comment_at"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end
end
"#;

pub const SITEMAP: &str = r#"SitemapGenerator::Sitemap.default_host = SiteSettings.sitemap_host
SitemapGenerator::Sitemap.search_engines = {}

check_daily = Time.utc(2020, 6, 1)
top_score = Story.all.maximum("score")

SitemapGenerator::Sitemap.create do
  %w[/about /chat].each do |path|
    add path, changefreq: "monthly", lastmod: nil
  end

  add recent_path, changefreq: "always", priority: 1

  Story.order("id desc").find_each do |story|
    lastmod = story.last_comment_at || story.created_at
    changefreq = "monthly"
    changefreq = "daily" if lastmod >= check_daily
    priority = 1.0 * story.score / top_score
    add story_path(story), lastmod: lastmod, changefreq: changefreq, priority: priority
  end
end
"#;

pub const SCRIPT: &str = r#"Story.create!(title: "a", score: 3, created_at: Time.utc(2020, 1, 2, 3, 4, 5))
Story.create!(title: "b", score: 6, created_at: Time.utc(2020, 11, 1, 12, 30, 45), last_comment_at: Time.utc(2020, 11, 2, 1, 2, 3))
Story.create!(title: "c", score: 4, created_at: Time.utc(2020, 7, 1))
SitemapGenerator::Interpreter.run(config_file: ENV["CONFIG_FILE"], verbose: false)
xml = Zlib::GzipReader.open("public/sitemap.xml.gz") { |gz| gz.read }
got = xml.gsub(%r{<lastmod>([^<]*)</lastmod>}) { $1.start_with?("2020") ? $& : "<lastmod>NOW</lastmod>" }
raise "got: #{got.inspect}" unless got == WANT
puts "sitemap passed"
"#;

pub const WANT: &str = r#"<?xml version="1.0" encoding="UTF-8"?><urlset xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:schemaLocation="http://www.sitemaps.org/schemas/sitemap/0.9 http://www.sitemaps.org/schemas/sitemap/0.9/sitemap.xsd" xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:image="http://www.google.com/schemas/sitemap-image/1.1" xmlns:video="http://www.google.com/schemas/sitemap-video/1.1" xmlns:news="http://www.google.com/schemas/sitemap-news/0.9" xmlns:mobile="http://www.google.com/schemas/sitemap-mobile/1.0" xmlns:pagemap="http://www.google.com/schemas/sitemap-pagemap/1.0" xmlns:xhtml="http://www.w3.org/1999/xhtml"><url><loc>https://example.test</loc><lastmod>NOW</lastmod><changefreq>weekly</changefreq><priority>1.0</priority></url><url><loc>https://example.test/about</loc><changefreq>monthly</changefreq><priority>0.5</priority></url><url><loc>https://example.test/chat</loc><changefreq>monthly</changefreq><priority>0.5</priority></url><url><loc>https://example.test/recent</loc><lastmod>NOW</lastmod><changefreq>always</changefreq><priority>1.0</priority></url><url><loc>https://example.test/s/1</loc><lastmod>2020-01-02T03:04:05+00:00</lastmod><changefreq>monthly</changefreq><priority>0.5</priority></url><url><loc>https://example.test/s/2</loc><lastmod>2020-11-02T01:02:03+00:00</lastmod><changefreq>daily</changefreq><priority>1.0</priority></url><url><loc>https://example.test/s/3</loc><lastmod>2020-07-01T00:00:00+00:00</lastmod><changefreq>daily</changefreq><priority>0.7</priority></url></urlset>"#;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("Gemfile.lock", LOCK)
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/story.rb", "class Story < ApplicationRecord\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/stories_controller.rb", "class StoriesController < ApplicationController\n  def recent\n    head :ok\n  end\n\n  def show\n    head :ok\n  end\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/recent\" => \"stories#recent\", :as => \"recent\"\n  get \"/s/:id\" => \"stories#show\", :as => \"story\"\nend\n")
        .write("config/sitemap.rb", SITEMAP)
        .write("config/initializers/site_settings.rb", "module SiteSettings\n  def self.sitemap_host\n    \"https://example.test\"\n  end\nend\n")
}

pub fn script() -> String {
    format!("require \"zlib\"\nWANT = {WANT:?}\n{SCRIPT}")
}
