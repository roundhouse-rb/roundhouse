//! Ingest & emit parity tests for:
//! - repeated unread `_` wildcard in destructured block parameters
//! - `const_set(:NAME, expr)` inside `Data.define(...) do ... end`
//! - literal Hash `.each` routes DSL with cross-file constant keys, nested scopes, and tuple destructuring
//! - controller concern class-body macros with folded-out conditional filters and `rate_limit`

use roundhouse::ingest::ingest_app_from_tree;
use std::collections::HashMap;
use std::path::PathBuf;

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn wildcards_data_const_set_hash_routes_and_concern_macros_run_on_ruby() {
    let run = emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            r##"  root "articles#index"
  { "memory.git" => "", LegacyPaths::GIT_REPOSITORY => "legacy_" }.each do |repository, name_prefix|
    { "boards" => :board_memory_git, "loops" => :loop_memory_git }.each do |prefix, name|
      scope "#{prefix}/:board/#{repository}", controller: "memory_git", format: false, as: "#{name_prefix}#{name}" do
        get "info/refs", action: :info_refs, as: :info_refs
      end
    end
  end
  scope "tags/:tag" do
    { "" => %i[show tag_memory_page], "/search" => %i[search tag_memory_search] }.each do |suffix, (action, name)|
      get "memory#{suffix}", to: "tag_memory_pages##{action}", as: name
    end
  end
  get "timed" => "timed#show"
  get "download" => "downloads#show"
"##,
        )
        .write(
            "app/models/legacy_paths.rb",
            "module LegacyPaths\n  GIT_REPOSITORY = \"memoria.git\".freeze\nend\n",
        )
        .write(
            "app/models/edge_map.rb",
            r##"class EdgeMap
  def self.sources(pairs)
    pairs.map { |((_, way), _), rank| [way, rank] }
  end
end
"##,
        )
        .write(
            "app/models/card_index.rb",
            r##"class CardIndex
  TaggedCard = Data.define(:id, :tags) do
    const_set(:COLUMNS, %w[cards.id cards.tags].freeze)

    def tag_count
      tags.length
    end
  end
end
"##,
        )
        .write(
            "app/controllers/concerns/measures_timing.rb",
            r##"module MeasuresTiming
  extend ActiveSupport::Concern

  class_methods do
    def measure_requests(only:, response_bytes: false)
      around_action :record_timing, only: only
      after_action :count_bytes, only: only if response_bytes
    end
  end

  private

  def record_timing
    response.set_header("X-Measured", "1")
    yield
  end

  def count_bytes
    response.set_header("X-Bytes", "counted")
  end
end
"##,
        )
        .write(
            "app/controllers/concerns/binary_download.rb",
            r##"module BinaryDownload
  extend ActiveSupport::Concern

  RATE_LIMITED = -> { render plain: "slow down", status: :too_many_requests }

  class_methods do
    def limit_binary_downloads(name)
      rate_limit to: 2, within: 1.minute, with: RATE_LIMITED, name: "#{name}_ip"
    end
  end
end
"##,
        )
        .write(
            "app/controllers/memory_git_controller.rb",
            r##"class MemoryGitController < ApplicationController
  def info_refs
    render plain: "git:#{params[:board]}"
  end
end
"##,
        )
        .write(
            "app/controllers/tag_memory_pages_controller.rb",
            r##"class TagMemoryPagesController < ApplicationController
  def show
    render plain: "tag-show:#{params[:tag]}"
  end
  def search
    render plain: "tag-search:#{params[:tag]}"
  end
end
"##,
        )
        .write(
            "app/controllers/timed_controller.rb",
            "class TimedController < ApplicationController\n  include MeasuresTiming\n  measure_requests only: :show\n  def show\n    render plain: \"ok\"\n  end\nend\n",
        )
        .write(
            "app/controllers/downloads_controller.rb",
            "class DownloadsController < ApplicationController\n  include BinaryDownload\n  limit_binary_downloads \"sap\"\n  def show\n    render plain: \"bin\"\n  end\nend\n",
        )
        .run_ruby(
            r##"
raise "EdgeMap=#{EdgeMap.sources([[[[0, :a], 9], 1], [[[0, :b], 8], 2]]).inspect}" unless EdgeMap.sources([[[[0, :a], 9], 1], [[[0, :b], 8], 2]]) == [[:a, 1], [:b, 2]]
raise "COLUMNS=#{CardIndex::TaggedCard::COLUMNS.inspect}" unless CardIndex::TaggedCard::COLUMNS == ["cards.id", "cards.tags"]
raise "tag_count=#{CardIndex::TaggedCard.new(id: 1, tags: ["a", "b"]).tag_count}" unless CardIndex::TaggedCard.new(id: 1, tags: ["a", "b"]).tag_count == 2

req = ->(path) {
  out = StringIO.new
  Main.run({ "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "REMOTE_ADDR" => "127.0.0.1" }, StringIO.new(""), out)
  out.string
}

r1 = req.call("/boards/demo/memory.git/info/refs")
raise "r1=#{r1}" unless r1.start_with?("Status: 200") && r1.include?("git:demo")

r2 = req.call("/loops/demo/memoria.git/info/refs")
raise "r2=#{r2}" unless r2.start_with?("Status: 200") && r2.include?("git:demo")

r3 = req.call("/tags/ruby/memory")
raise "r3=#{r3}" unless r3.start_with?("Status: 200") && r3.include?("tag-show:ruby")

r4 = req.call("/tags/ruby/memory/search")
raise "r4=#{r4}" unless r4.start_with?("Status: 200") && r4.include?("tag-search:ruby")

r5 = req.call("/timed")
raise "r5=#{r5}" unless r5.start_with?("Status: 200") && r5.include?("X-Measured: 1") && !r5.include?("X-Bytes")

d1 = req.call("/download")
d2 = req.call("/download")
d3 = req.call("/download")
raise "d1=#{d1}" unless d1.start_with?("Status: 200") && d1.include?("bin")
raise "d2=#{d2}" unless d2.start_with?("Status: 200") && d2.include?("bin")
raise "d3=#{d3}" unless d3.start_with?("Status: 429") && d3.include?("slow down")

puts "all ingest checks passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("all ingest checks passed"), "{}", run.stdout);
}

#[test]
fn repeated_underscore_still_refused_when_read_in_block_body() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
        ("app/models/reader.rb", "class Reader\n  def self.run(pairs)\n    pairs.map { |((_, way), _), rank| _ }\n  end\nend\n"),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 2026_01_01_000000) do\nend\n"),
    ]
    .iter()
    .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    let err = ingest_app_from_tree(tree).unwrap_err();
    assert!(
        err.to_string().contains("nested multi-write that writes one variable twice out of source order"),
        "{err}"
    );
}
