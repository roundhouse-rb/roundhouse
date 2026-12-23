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
  { foo: %i[show foo_page] }.each do |path, (action, name)|
    get path, to: "tag_memory_pages##{action}", as: name
  end
  get "timed" => "timed#show"
  get "download" => "downloads#show"
  get "custom_download" => "custom_downloads#show"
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

    def self.seed
      7
    end

    const_set(:SEEDED, seed)
    const_set(:GROUPED, (1; 2))
    const_set(:CONFIG, ZConfig.new)

    def tag_count
      tags.length
    end
  end
end
"##,
        )
        .write(
            "app/models/z_config.rb",
            "class ZConfig\n  RECORD = AOwner::Record\n\n  def label\n    \"zcfg\"\n  end\nend\n",
        )
        .write(
            "app/models/z_helper.rb",
            "class ZHelper\n  def tag\n    \"zhelp\"\n  end\nend\n",
        )
        .write(
            "app/models/a_owner.rb",
            r##"class AOwner
  Record = Data.define(:value) do
    const_set(:BUILD, -> { ZConfig.new })
    const_set(:EAGER, (-> { ZHelper.new }).call)

    def value_copy
      value
    end
  end
end
"##,
        )
        .write(
            "app/models/deferred_owner.rb",
            r##"class DeferredOwner
  def self.seed_value
    42
  end

  SEED = seed_value

  Record = Data.define(:value) do
    const_set(:BUILD, -> { DeferredTarget.new })
    const_set(:EAGER, proc { ZHelper.new }.call)

    def value_copy
      value
    end
  end
end
"##,
        )
        .write(
            "app/models/deferred_target.rb",
            "class DeferredTarget\n  RECORD = DeferredOwner::Record\n\n  def tag\n    \"deferred-ok\"\n  end\nend\n",
        )
        .write(
            "app/services/service_owner.rb",
            r##"class ServiceOwner
  Record = Data.define(:value) do
    const_set(:BUILD, -> { ServiceTarget.new })

    def value_copy
      value
    end
  end
end
"##,
        )
        .write(
            "app/services/service_target.rb",
            "class ServiceTarget\n  RECORD = ServiceOwner::Record\n\n  def tag\n    \"svc-ok\"\n  end\nend\n",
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
    def limit_binary_downloads(name, with: RATE_LIMITED)
      rate_limit to: 2, within: 1.minute, with: with, name: "#{name}_ip"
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
        .write(
            "app/controllers/custom_downloads_controller.rb",
            "class CustomDownloadsController < ApplicationController\n  include BinaryDownload\n  RATE_LIMITED = -> { render plain: \"custom limit\", status: :too_many_requests }\n  limit_binary_downloads \"custom\", with: RATE_LIMITED\n  def show\n    render plain: \"custom-bin\"\n  end\nend\n",
        )
        .run_ruby(
            r##"
raise "EdgeMap=#{EdgeMap.sources([[[[0, :a], 9], 1], [[[0, :b], 8], 2]]).inspect}" unless EdgeMap.sources([[[[0, :a], 9], 1], [[[0, :b], 8], 2]]) == [[:a, 1], [:b, 2]]
raise "COLUMNS=#{CardIndex::TaggedCard::COLUMNS.inspect}" unless CardIndex::TaggedCard::COLUMNS == ["cards.id", "cards.tags"]
raise "SEEDED=#{CardIndex::TaggedCard::SEEDED.inspect}" unless CardIndex::TaggedCard::SEEDED == 7
raise "GROUPED=#{CardIndex::TaggedCard::GROUPED.inspect}" unless CardIndex::TaggedCard::GROUPED == 2
raise "CONFIG=#{CardIndex::TaggedCard::CONFIG.label.inspect}" unless CardIndex::TaggedCard::CONFIG.label == "zcfg"
raise "tag_count=#{CardIndex::TaggedCard.new(id: 1, tags: ["a", "b"]).tag_count}" unless CardIndex::TaggedCard.new(id: 1, tags: ["a", "b"]).tag_count == 2
raise "AOwner::Record::BUILD=#{AOwner::Record::BUILD.call.label.inspect}" unless AOwner::Record::BUILD.call.label == "zcfg"
raise "AOwner::Record::EAGER=#{AOwner::Record::EAGER.tag.inspect}" unless AOwner::Record::EAGER.tag == "zhelp"
raise "ZConfig::RECORD=#{ZConfig::RECORD.inspect}" unless ZConfig::RECORD == AOwner::Record
raise "DeferredOwner::Record::BUILD=#{DeferredOwner::Record::BUILD.call.tag.inspect}" unless DeferredOwner::Record::BUILD.call.tag == "deferred-ok"
raise "DeferredOwner::Record::EAGER=#{DeferredOwner::Record::EAGER.tag.inspect}" unless DeferredOwner::Record::EAGER.tag == "zhelp"
raise "DeferredTarget::RECORD=#{DeferredTarget::RECORD.inspect}" unless DeferredTarget::RECORD == DeferredOwner::Record
raise "ServiceOwner::Record::BUILD=#{ServiceOwner::Record::BUILD.call.tag.inspect}" unless ServiceOwner::Record::BUILD.call.tag == "svc-ok"
raise "ServiceTarget::RECORD=#{ServiceTarget::RECORD.inspect}" unless ServiceTarget::RECORD == ServiceOwner::Record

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

r_foo = req.call("/foo")
raise "r_foo=#{r_foo}" unless r_foo.start_with?("Status: 200") && r_foo.include?("tag-show:")

r5 = req.call("/timed")
raise "r5=#{r5}" unless r5.start_with?("Status: 200") && r5.include?("X-Measured: 1") && !r5.include?("X-Bytes")

d1 = req.call("/download")
d2 = req.call("/download")
d3 = req.call("/download")
raise "d1=#{d1}" unless d1.start_with?("Status: 200") && d1.include?("bin")
raise "d2=#{d2}" unless d2.start_with?("Status: 200") && d2.include?("bin")
raise "d3=#{d3}" unless d3.start_with?("Status: 429") && d3.include?("slow down")

cd1 = req.call("/custom_download")
cd2 = req.call("/custom_download")
cd3 = req.call("/custom_download")
raise "cd1=#{cd1}" unless cd1.start_with?("Status: 200") && cd1.include?("custom-bin")
raise "cd2=#{cd2}" unless cd2.start_with?("Status: 200") && cd2.include?("custom-bin")
raise "cd3=#{cd3}" unless cd3.start_with?("Status: 429") && cd3.include?("custom limit")

puts "all ingest checks passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("all ingest checks passed"), "{}", run.stdout);
}

#[test]
fn repeated_underscore_still_refused_when_read_in_block_body() {
    for source in [
        "class Reader\n  def self.run(pairs)\n    pairs.map { |((_, way), _), rank| _ }\n  end\nend\n",
        "class Reader\n  def self.run(pairs)\n    pairs.map { |((_, way), _), rank| _ += 1 }\n  end\nend\n",
        "class Reader\n  def self.run(pairs)\n    pairs.map { |((_, way), _), rank| defined?(_.upcase) }\n  end\nend\n",
        "class Reader\n  def self.run(((_, way), _), cb = -> { _ })\n    cb.call\n  end\nend\n",
    ] {
        let tree: HashMap<PathBuf, Vec<u8>> = [
            ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
            ("app/models/reader.rb", source),
            ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
            ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 2026_01_01_000000) do\nend\n"),
        ]
        .iter()
        .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
        let err = ingest_app_from_tree(tree).unwrap_err();
        assert!(
            err.to_string().contains("nested multi-write that writes one variable twice out of source order"),
            "{source}\n{err}"
        );
    }
}

#[test]
fn scope_format_false_masks_inherited_format_and_keeps_suffix_disabled() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
        ("app/controllers/widgets_controller.rb", "class WidgetsController < ApplicationController\n  def show; end\nend\n"),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
        (
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  scope format: "json" do
    get "/outer", to: "widgets#show"
    scope format: false do
      get "/inner_plain", to: "widgets#show"
    end
    scope format: false, defaults: { format: "xml" } do
      get "/inner_xml", to: "widgets#show"
    end
  end
  scope format: false, constraints: { format: /json/ } do
    get "/inner_constrained", to: "widgets#show"
  end
end
"#,
        ),
        ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 2026_01_01_000000) do\nend\n"),
    ]
    .iter()
    .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    let app = ingest_app_from_tree(tree).expect("ingest routes");
    let flat = roundhouse::lower::routes::flatten_routes(&app);
    let find = |p: &str| flat.iter().find(|r| r.path == p).unwrap_or_else(|| panic!("missing {p}: {flat:?}"));
    assert_eq!(find("/outer").format.as_ref().map(|s| s.as_str()), Some("json"));
    assert_eq!(find("/inner_plain").format, None);
    assert_eq!(find("/inner_xml").format.as_ref().map(|s| s.as_str()), Some("xml"));
    let constrained = find("/inner_constrained");
    assert!(
        constrained.seg_patterns.iter().any(|(k, v)| k == "format" && v == roundhouse::lower::segment_pattern::NEVER),
        "expected NEVER format pattern, got: {:?}",
        constrained.seg_patterns
    );
}

#[test]
fn mutable_local_hash_receiver_is_refused() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
        (
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  mappings = { "first" => %i[show first], "second" => %i[show second] }
  mappings.each do |path, (action, name)|
    mappings["second"] = %i[index second]
    get path, to: "widgets##{action}", as: name
  end
end
"#,
        ),
        ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 2026_01_01_000000) do\nend\n"),
    ]
    .iter()
    .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    assert!(ingest_app_from_tree(tree).is_err());
}

#[test]
fn stored_closure_in_data_const_set_does_not_emit_premature_header_require() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
        (
            "app/models/a_owner.rb",
            r#"class AOwner
  Record = Data.define(:value) do
    const_set(:BUILD, -> { ZConfig.new })
    const_set(:EAGER, (-> { ZHelper.new }).call)

    def value_copy
      value
    end
  end
end
"#,
        ),
        (
            "app/models/deferred_owner.rb",
            r#"class DeferredOwner
  def self.seed_value
    42
  end

  SEED = seed_value

  Record = Data.define(:value) do
    const_set(:BUILD, -> { DeferredTarget.new })
    const_set(:EAGER, proc { ZHelper.new }.call)

    def value_copy
      value
    end
  end
end
"#,
        ),
        ("app/models/z_config.rb", "class ZConfig\n  RECORD = AOwner::Record\nend\n"),
        ("app/models/z_helper.rb", "class ZHelper\nend\n"),
        ("app/models/deferred_target.rb", "class DeferredTarget\n  RECORD = DeferredOwner::Record\nend\n"),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 2026_01_01_000000) do\nend\n"),
    ]
    .iter()
    .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    roundhouse::analyze::Analyzer::new(&app).analyze(&mut app);
    let files = roundhouse::emit::ruby::emit_library(&app);
    let content_of = |name: &str| {
        files
            .iter()
            .find(|f| f.path.to_string_lossy().ends_with(name))
            .map(|f| f.content.as_str())
            .unwrap_or_else(|| {
                let paths: Vec<_> = files.iter().map(|f| f.path.display().to_string()).collect();
                panic!("missing emitted {name}; emitted files: {paths:?}")
            })
    };

    let a_owner = content_of("app/models/aowner.rb");
    let a_header = a_owner.split("class AOwner").next().unwrap_or("");
    assert!(
        !a_header.contains("require_relative \"zconfig\""),
        "stored closure must not promote zconfig to aowner header:\n{a_owner}"
    );
    assert!(
        a_header.contains("require_relative \"zhelper\""),
        "immediately invoked closure must stay in aowner header:\n{a_owner}"
    );

    let deferred_owner = content_of("app/models/deferred_owner.rb");
    let d_header = deferred_owner.split("class DeferredOwner").next().unwrap_or("");
    assert!(
        !d_header.contains("require_relative \"deferred_target\""),
        "stored closure must not promote deferred_target to deferred_owner header:\n{deferred_owner}"
    );
    assert!(
        d_header.contains("require_relative \"zhelper\""),
        "immediately invoked proc must stay in deferred_owner header:\n{deferred_owner}"
    );
}

#[test]
fn data_const_set_closure_defaults_executed_blocks_and_factory_nested_helpers() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
        (
            "app/models/a_owner.rb",
            r#"class AOwner
  Record = Data.define(:value) do
    const_set(:SUPPLIED_ARG, (->(x = ZSupplied.new) { 7 }).call(0))
    const_set(:OMITTED_ARG, (->(x = ZOmitted.new) { x }).call)
    const_set(:BLOCK_DEFAULT, [1].map { |x, helper = ZBlockHelper.new| helper })
    const_set(:STORED_DEFAULT, ->(x = ZStored.new) { x })

    def self.seed
      Helper.value
    end

    const_set(:FROM_SEED, seed)

    def value_copy
      value
    end
  end

  module Helper
    def self.value
      99
    end
  end
end
"#,
        ),
        ("app/models/z_supplied.rb", "class ZSupplied\n  RECORD = AOwner::Record\nend\n"),
        ("app/models/z_omitted.rb", "class ZOmitted\nend\n"),
        ("app/models/z_block_helper.rb", "class ZBlockHelper\nend\n"),
        ("app/models/z_stored.rb", "class ZStored\n  RECORD = AOwner::Record\nend\n"),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 2026_01_01_000000) do\nend\n"),
    ]
    .iter()
    .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    roundhouse::analyze::Analyzer::new(&app).analyze(&mut app);
    let files = roundhouse::emit::ruby::emit_library(&app);
    let a_owner = files
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("app/models/aowner.rb"))
        .map(|f| f.content.as_str())
        .expect("missing emitted aowner.rb");
    let a_header = a_owner.split("class AOwner").next().unwrap_or("");
    assert!(
        !a_header.contains("require_relative \"zsupplied\""),
        "default filled by call arg must not emit premature header require:\n{a_owner}"
    );
    assert!(
        !a_header.contains("require_relative \"zstored\""),
        "stored closure default must not emit premature header require:\n{a_owner}"
    );
    assert!(
        a_header.contains("require_relative \"zomitted\""),
        "omitted closure arg default must emit header require:\n{a_owner}"
    );
    assert!(
        a_header.contains("require_relative \"zblock_helper\""),
        "executed block parameter default must emit header require:\n{a_owner}"
    );
    let helper_pos = a_owner.find("module Helper").expect("nested Helper missing");
    let record_pos = a_owner.find("Record = Data.define").expect("Record factory missing");
    assert!(
        helper_pos < record_pos,
        "factory singleton method seed referencing Helper must emit module Helper before Record:\n{a_owner}"
    );
}

#[test]
fn data_factory_interleaves_delegated_and_missing_methods_with_const_set_in_source_order() {
    let run = emit_and_run::real_blog()
        .write(
            "app/models/delegated_bag.rb",
            r#"class DelegatedBag
  Records = Data.define(:records) do
    delegate :size, to: :records
    const_set(:EMPTY_SIZE, new([]).size)

    def total
      records.sum
    end
  end

  Proxy = Data.define(:records) do
    delegate_missing_to :records
    const_set(:EMPTY_COUNT, new([]).size)

    def total
      records.sum
    end
  end
end
"#,
        )
        .run_ruby(
            r#"
raise "EMPTY_SIZE=#{DelegatedBag::Records::EMPTY_SIZE.inspect}" unless DelegatedBag::Records::EMPTY_SIZE == 0
raise "size=#{DelegatedBag::Records.new([1, 2, 3]).size}" unless DelegatedBag::Records.new([1, 2, 3]).size == 3
raise "total=#{DelegatedBag::Records.new([1, 2, 3]).total}" unless DelegatedBag::Records.new([1, 2, 3]).total == 6
raise "EMPTY_COUNT=#{DelegatedBag::Proxy::EMPTY_COUNT.inspect}" unless DelegatedBag::Proxy::EMPTY_COUNT == 0
raise "proxy_size=#{DelegatedBag::Proxy.new([4, 5]).size}" unless DelegatedBag::Proxy.new([4, 5]).size == 2
raise "proxy_total=#{DelegatedBag::Proxy.new([4, 5]).total}" unless DelegatedBag::Proxy.new([4, 5]).total == 9
puts "delegate const order ok"
"#,
        );
    run.assert_passes();
    assert!(run.stdout.contains("delegate const order ok"), "{}", run.stdout);
}
