use super::emit_and_run;

// RSpec's verdict on CRuby is the expectation: the spec is written to pass
// unchanged under `rspec` in the generated blog (8 + 3 examples). The
// emitted tests must pass on the same app, and fail where RSpec fails.
const SPEC: &str = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  let(:title) { "Getting Started" }
  let(:article) { Article.new(title: title, body: "A body that is long enough.") }

  it "is valid with a title and a long body" do
    expect(article).to be_valid
    expect(article.title).to eq("Getting Started")
    expect(described_class).to eq(Article)
  end

  context "without title" do
    let(:title) { nil }

    before { article.validate }

    it "is invalid" do
      expect(article).not_to be_valid
      expect(article.errors[:title]).to include("can't be blank")
    end
  end

  context "with short body" do
    subject { Article.new(title: "Valid Title", body: "Short") }

    it { is_expected.not_to be_valid }
  end

  describe "let" do
    let(:loaded) do
      @loads = (@loads || 0) + 1
      nil
    end

    it "evaluates once per example, nil included" do
      loaded
      loaded
      expect(@loads).to eq(1)
      expect(loaded).to be_nil
    end
  end

  describe "let!" do
    let!(:saved) { Article.create!(title: "Saved", body: "Saved before the example.") }

    it "runs before the example" do
      expect(Article.where(title: "Saved").count).to eq(1)
      expect(saved).to be_persisted
    end
  end

  describe "block expectations" do
    it "raise errors" do
      expect { Article.find(-1) }.to raise_error(ActiveRecord::RecordNotFound)
      expect { raise ArgumentError, "bad value" }.to raise_error(ArgumentError, "bad value")
      expect { raise ArgumentError, "bad value" }.to raise_error(/bad/)
      expect { article.valid? }.not_to raise_error
    end

    it "change values" do
      expect { Article.create!(title: "New", body: "A body that is long enough.") }.to change(Article, :count).by(1)
      expect { article.title = "Renamed" }.to change { article.title }.from("Getting Started").to("Renamed")
      # `from`'s argument is read when the matcher is built, before the block runs.
      expect { article.title = "Again" }.to change { article.title }.from(article.title).to("Again")
      expect { article.valid? }.not_to change { Article.count }
    end
  end

  describe "helper configuration" do
    it "runs the helper's hooks and includes its modules" do
      expect(@configured).to eq(true)
      expect(article_title_for(article)).to eq("Getting Started")
    end
  end
end
"#;

// What `rails generate rspec:install` writes, trimmed, plus a hook and an
// included support module.
const RAILS_HELPER: &str = r#"require "spec_helper"
ENV["RAILS_ENV"] ||= "test"
require_relative "../config/environment"
abort("The Rails environment is running in production mode!") if Rails.env.production?
require "rspec/rails"
Dir[Rails.root.join("spec", "support", "**", "*.rb")].sort.each { |f| require f }

RSpec.configure do |config|
  config.use_transactional_fixtures = true
  config.infer_spec_type_from_file_location!
  config.filter_rails_from_backtrace!
  config.before { @configured = true }
  config.include ArticleHelpers
end
"#;

const SPEC_HELPER: &str = r#"RSpec.configure do |config|
  config.expect_with :rspec do |expectations|
    expectations.include_chain_clauses_in_custom_matcher_descriptions = true
  end
  config.shared_context_metadata_behavior = :apply_to_host_groups
end
"#;

const SUPPORT: &str = "module ArticleHelpers\n  def article_title_for(article)\n    article.title\n  end\nend\n";

// A request spec against the blog's scaffold controller.
const RESPONSE_SPEC: &str = r#"require "rails_helper"

RSpec.describe "Articles", type: :request do
  let!(:article) { Article.create!(title: "Request spec", body: "A body that is long enough.") }

  it "lists articles" do
    get articles_path
    expect(response).to have_http_status(:ok)
    expect(response).to be_successful
    expect(response.body).to include("Request spec")
  end

  it "creates an article and redirects to it" do
    expect {
      post articles_path, params: { article: { title: "From a spec", body: "A body that is long enough." } }
    }.to change(Article, :count).by(1)
    expect(response).to redirect_to(article_path(Article.last))
    expect(response).to have_http_status(:redirect)
    expect(response).not_to be_successful
  end

  it "rejects an invalid article" do
    post articles_path, params: { article: { title: "", body: "" } }
    expect(response).to have_http_status(:unprocessable_content)
    expect(response).not_to have_http_status(:redirect)
  end
end
"#;

const CONFIG: &str = "test_paths:\n  - spec/models\n  - spec/requests\n";

fn app(spec: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("roundhouse.yml", CONFIG)
        .write("spec/rails_helper.rb", RAILS_HELPER)
        .write("spec/spec_helper.rb", SPEC_HELPER)
        .write("spec/support/article_helpers.rb", SUPPORT)
        .write("spec/models/article_spec.rb", spec)
        .write("spec/requests/articles_spec.rb", RESPONSE_SPEC)
}

// One emitted test file per example group that owns examples, named by
// the spec file and the group.
const FILES: [(&str, usize); 8] = [
    ("models_article_spec", 1),
    ("models_article_without_title_spec", 1),
    ("models_article_with_short_body_spec", 1),
    ("models_article_let_spec", 1),
    ("models_article_let_spec2", 1),
    ("models_article_block_expectations_spec", 2),
    ("models_article_helper_configuration_spec", 1),
    ("requests_articles_spec", 3),
];

#[test]
fn rspec_examples_run_as_emitted_ruby_tests() {
    for (stem, _) in FILES {
        app(SPEC).run_test(&format!("test/models/{stem}_test.rb")).assert_passes();
    }
}

// A false expectation must fail the emitted test: a reader that dropped
// expectations would pass everything above.
#[test]
fn a_failing_expectation_fails_the_emitted_test() {
    let failing = SPEC.replace(
        "expect(article.title).to eq(\"Getting Started\")",
        "expect(article.title).to eq(\"Something else\")",
    );
    let run = app(&failing).run_test("test/models/models_article_spec_test.rb");
    assert!(run.errors.is_empty(), "{:?}", run.errors);
    assert!(!run.program_succeeded(), "a false `eq` passed:\n{}\n{}", run.stdout, run.stderr);
}

// Two files can give one module name (`article/comments_spec.rb` and
// `article_comments_spec.rb` are both `ModelsArticleComments`). Each
// keeps its own test file: the second is numbered, and its failing
// example fails it alone.
#[test]
fn spec_files_with_the_same_module_name_keep_their_own_tests() {
    let example = |value: &str| {
        format!("require \"rails_helper\"\n\nRSpec.describe \"comments\" do\n  it \"x\" do\n    expect(1).to eq({value})\n  end\nend\n")
    };
    let overlay = || {
        emit_and_run::real_blog()
            .write("roundhouse.yml", CONFIG)
            .write("spec/models/article/comments_spec.rb", &example("1"))
            .write("spec/models/article_comments_spec.rb", &example("2"))
    };
    let first = overlay().run_test("test/models/models_article_comments_spec_test.rb");
    let second = overlay().run_test("test/models/models_article_comments_spec2_test.rb");
    assert!(first.errors.is_empty() && second.errors.is_empty(), "{:?} {:?}", first.errors, second.errors);
    assert!(first.program_succeeded() != second.program_succeeded(), "one file passes and the other fails:\n{}\n{}", first.stdout, second.stdout);
}

// The block expectations fail where RSpec's do.
#[test]
fn a_helper_that_stops_real_requests_stops_them_in_the_emitted_test() {
    const SUPPORT: &str = r#"require "webmock/rspec"
require "vcr"

WebMock.disable_net_connect!(allow_localhost: true)

VCR.configure do |c|
  c.cassette_library_dir = "spec/cassettes"
  c.hook_into :webmock
  c.ignore_localhost = true
  c.configure_rspec_metadata!
end
"#;
    const SPEC_BODY: &str = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  it "answers a stubbed request" do
    stub_request(:get, "http://news.test/a").to_return(status: 200, body: "stubbed")
    expect(Net::HTTP.get(URI("http://news.test/a"))).to eq("stubbed")
  end

  it "stops one nothing stubs, the stub of the example before included" do
    expect { Net::HTTP.get(URI("http://news.test/a")) }.to raise_error(/http:\/\/news\.test\/a/)
  end
end
"#;
    let overlay = |support: &str| {
        app(SPEC).write("spec/support/net.rb", support).write("spec/models/article_net_spec.rb", SPEC_BODY)
    };
    let file = "test/models/models_article_net_spec_test.rb";
    overlay(SUPPORT).run_test(file).assert_passes();
    overlay(&SUPPORT.replacen("WebMock.disable_net_connect!(allow_localhost: true)\n", "", 1)).run_test(file).assert_passes();
    // VCR's rule alone, with nothing of WebMock's own.
    let vcr = SUPPORT.replacen("require \"webmock/rspec\"\n", "", 1).replacen("WebMock.disable_net_connect!(allow_localhost: true)\n", "", 1);
    let (stubbed, stopped) = (SPEC_BODY.find("  it \"answers").unwrap(), SPEC_BODY.find("  it \"stops").unwrap());
    let only_stopped = format!("{}{}", &SPEC_BODY[..stubbed], &SPEC_BODY[stopped..]);
    overlay(&vcr).write("spec/models/article_net_spec.rb", &only_stopped).run_test(file).assert_passes();
    let (_, errors) = overlay(SUPPORT).emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn failing_block_expectations_fail_the_emitted_test() {
    for (find, replace) in [
        ("raise_error(ArgumentError, \"bad value\")", "raise_error(ArgumentError, \"other\")"),
        ("change(Article, :count).by(1)", "change(Article, :count).by(2)"),
        ("not_to change { Article.count }", "to change { Article.count }"),
    ] {
        let run = app(&SPEC.replacen(find, replace, 1)).run_test("test/models/models_article_block_expectations_spec_test.rb");
        assert!(run.errors.is_empty(), "{find}: {:?}", run.errors);
        assert!(!run.program_succeeded(), "`{replace}` passed:\n{}\n{}", run.stdout, run.stderr);
    }
}

// The response matchers fail where rspec-rails' do.
#[test]
fn failing_response_matchers_fail_the_emitted_test() {
    for (find, replace) in [
        ("expect(response).to have_http_status(:ok)", "expect(response).to have_http_status(:not_found)"),
        ("expect(response).not_to be_successful", "expect(response).to be_successful"),
        ("expect(response).not_to have_http_status(:redirect)", "expect(response).to have_http_status(:redirect)"),
    ] {
        let run = emit_and_run::real_blog()
            .write("roundhouse.yml", CONFIG)
            .write("spec/rails_helper.rb", RAILS_HELPER)
            .write("spec/spec_helper.rb", SPEC_HELPER)
            .write("spec/support/article_helpers.rb", SUPPORT)
            .write("spec/requests/articles_spec.rb", &RESPONSE_SPEC.replacen(find, replace, 1))
            .run_test("test/models/requests_articles_spec_test.rb");
        assert!(run.errors.is_empty(), "{find}: {:?}", run.errors);
        assert!(!run.program_succeeded(), "`{replace}` passed:\n{}\n{}", run.stdout, run.stderr);
    }
}

// Two `after` hooks: the generated teardown loads (each hook in its own `begin`/`ensure`), and the
// second still runs when the first raises.
#[test]
fn every_after_hook_runs_when_one_raises() {
    let spec = SPEC.replacen(
        "  describe \"let\" do\n",
        "  describe \"let\" do\n    after { puts \"second hook ran #{defined?(local_of_first) ? \"seeing\" : \"blind to\"} the first's local\" }\n    after { local_of_first = 1; raise \"first hook ran\" }\n",
        1,
    );
    let run = app(&spec).run_test("test/models/models_article_let_spec_test.rb");
    assert!(run.errors.is_empty(), "{:?}", run.errors);
    let out = format!("{}{}", run.stdout, run.stderr);
    assert!(!run.program_succeeded(), "the raising hooks did not fail the test:\n{out}");
    assert!(!out.contains("syntax error") && !out.contains("SyntaxError"), "{out}");
    // RSpec runs `after` hooks in reverse: the one written last first, and the other after it raises.
    assert!(out.contains("second hook ran blind to the first's local"), "the hook after the raising one did not run on its own locals:\n{out}");
    // Both ran: the first-run hook's error fails the test, and the second still prints, so dropping either fails here.
    assert!(out.contains("first hook ran"), "the first-run hook did not run:\n{out}");
}

// A group's own `tap` does not take the `after` hook's call: the raising hook still fails the example.
#[test]
fn a_helper_with_coverage_a_filtered_around_hook_and_the_job_helper_keeps_every_example() {
    const SUPPORT: &str = r#"unless ENV["NO_COVERAGE"]
  require "simplecov"
  SimpleCov.start "rails"
end

RSpec.configure do |config|
  config.around(:each, :i18n) { |example| example.run }
  config.include(ActiveJob::TestHelper)
end
"#;
    const SPEC_BODY: &str = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  it "runs the jobs a block enqueues" do
    assert_enqueued_jobs(1) { CountJob.perform_later }
    expect(CountJob.runs).to eq(0)
    perform_enqueued_jobs { CountJob.perform_later }
    expect(CountJob.runs).to eq(1)
  end
end
"#;
    const JOB: &str = "class CountJob < ApplicationJob\n  @runs = 0\n\n  def self.runs\n    @runs\n  end\n\n  def self.count\n    @runs += 1\n  end\n\n  def perform\n    CountJob.count\n  end\nend\n";
    let overlay = |spec: &str| {
        app(SPEC).write("spec/support/setup.rb", SUPPORT).write("app/jobs/count_job.rb", JOB).write("spec/models/article_jobs_spec.rb", spec)
    };
    let file = "test/models/models_article_jobs_spec_test.rb";
    overlay(SPEC_BODY).run_test(file).assert_passes();
    let run = overlay(&SPEC_BODY.replacen("expect(CountJob.runs).to eq(1)", "expect(CountJob.runs).to eq(2)", 1)).run_test(file);
    assert!(run.errors.is_empty(), "{:?}", run.errors);
    assert!(!run.program_succeeded(), "a wrong count passed:\n{}\n{}", run.stdout, run.stderr);
}

#[test]
fn a_group_tap_does_not_skip_an_after_hook() {
    let spec = SPEC.replacen(
        "  describe \"let\" do\n",
        "  describe \"let\" do\n    def tap\n      nil\n    end\n\n    after { raise \"cleanup failed\" }\n",
        1,
    );
    let run = app(&spec).run_test("test/models/models_article_let_spec_test.rb");
    assert!(run.errors.is_empty(), "{:?}", run.errors);
    let out = format!("{}{}", run.stdout, run.stderr);
    assert!(!run.program_succeeded() && out.contains("cleanup failed"), "the after hook was skipped:\n{out}");
}

// An `after` hook runs after the example: one that raises fails it.
#[test]
fn after_hooks_run_after_the_example() {
    let spec = SPEC.replacen(
        "  describe \"let\" do\n",
        "  describe \"let\" do\n    after { raise \"after hook ran\" }\n",
        1,
    );
    let run = app(&spec).run_test("test/models/models_article_let_spec_test.rb");
    assert!(run.errors.is_empty(), "{:?}", run.errors);
    assert!(!run.program_succeeded(), "the raising after hook did not fail the test:\n{}\n{}", run.stdout, run.stderr);
    assert!(format!("{}{}", run.stdout, run.stderr).contains("after hook ran"), "{}\n{}", run.stdout, run.stderr);
}

// rspec-mocks read as Mocha chains. Ruby lane only: on Spinel, a stub
// that returns a value from an app method is not served yet.
const MOCKS_SPEC: &str = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  it "stubs and expects messages" do
    allow(Article).to receive(:count).and_return(42)
    expect(Article.count).to eq(42)
    expect(Article).to receive(:find_by).with(title: "Wanted").and_return(nil)
    expect(Article.find_by(title: "Wanted")).to be_nil
    expect(Article).to receive(:find).with(instance_of(Integer)).and_return(nil)
    expect(Article.find(1)).to be_nil
    expect(Article).to receive(:find).with(instance_of(::Integer)).and_return(nil)
    expect(Article.find(2)).to be_nil
    allow(Article).to receive(:first).and_raise("::ArgumentError")
    expect { Article.first }.to raise_error(RuntimeError, "::ArgumentError")
    expect(Article).not_to receive(:destroy_all)
    thing = double("thing", name: "Named")
    expect(thing.name).to eq("Named")
    allow_any_instance_of(Article).to receive(:valid?).and_return(false)
    expect(Article.new(title: "T", body: "A body that is long enough.").valid?).to eq(false)
  end
end
"#;

#[test]
fn rspec_mocks_run_as_mocha_on_ruby() {
    let run = app(SPEC).write("spec/models/article_mocks_spec.rb", MOCKS_SPEC).run_test("test/models/models_article_mocks_spec_test.rb");
    run.assert_passes();
    // An unmet expectation and an unexpected call fail the test.
    for (find, replace) in [
        ("expect(Article.find_by(title: \"Wanted\")).to be_nil", "expect(Article.find_by(title: \"Other\")).to be_nil"),
        ("expect(thing.name).to eq(\"Named\")", "Article.destroy_all\n    expect(thing.name).to eq(\"Named\")"),
    ] {
        let run = app(SPEC)
            .write("spec/models/article_mocks_spec.rb", &MOCKS_SPEC.replacen(find, replace, 1))
            .run_test("test/models/models_article_mocks_spec_test.rb");
        assert!(run.errors.is_empty(), "{replace}: {:?}", run.errors);
        assert!(!run.program_succeeded(), "`{replace}` passed:\n{}\n{}", run.stdout, run.stderr);
    }
}

// Stubs on app methods with answers (`lower::mocha`'s typed answer
// slots): a class method, and an argument-keyed answer on an object a
// `let` builds. These run inside the Spinel build too.
const GREETER: &str = r#"class Greeter
  def self.current
    Greeter.new("real")
  end

  def initialize(name)
    @name = name
  end

  def name
    @name
  end

  def greet(who)
    "hello " + who + " from " + @name
  end
end
"#;

const STUBS_SPEC: &str = r#"require "rails_helper"

RSpec.describe Greeter do
  let(:greeter) { Greeter.new("x") }

  before do
    allow(Greeter).to receive(:current).and_return(greeter)
    allow(greeter).to receive(:greet).with("ann").and_return("hi ann")
  end

  it "answers from the stubs" do
    expect(Greeter.current).to equal(greeter)
    expect(Greeter.current.greet("ann")).to eq("hi ann")
  end

  it "counts an expected call" do
    expect(greeter).to receive(:name).and_return("named")
    expect(greeter.name).to eq("named")
  end
end
"#;

fn stubs_app(spec: &str) -> emit_and_run::Overlay {
    app(SPEC).write("app/models/greeter.rb", GREETER).write("spec/models/greeter_spec.rb", spec)
}

#[test]
fn app_method_stubs_from_specs_run_on_ruby() {
    stubs_app(STUBS_SPEC).run_test("test/models/models_greeter_spec_test.rb").assert_passes();
    // A call the keyed stub does not admit, and an expected call never
    // made, each fail the test.
    for (find, replace) in [
        ("expect(Greeter.current.greet(\"ann\")).to eq(\"hi ann\")", "Greeter.current.greet(\"bob\")"),
        ("    expect(greeter.name).to eq(\"named\")\n", ""),
    ] {
        let run = stubs_app(&STUBS_SPEC.replacen(find, replace, 1)).run_test("test/models/models_greeter_spec_test.rb");
        assert!(run.errors.is_empty(), "{find}: {:?}", run.errors);
        assert!(!run.program_succeeded(), "`{find}` -> `{replace}` passed:\n{}\n{}", run.stdout, run.stderr);
    }
}

#[test]
#[ignore = "requires spin and spinel on PATH plus SQLite development libraries"]
fn app_method_stubs_from_specs_pass_in_the_spinel_build() {
    let (emitted, errors) = stubs_app(STUBS_SPEC).emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    let output = std::process::Command::new("spin")
        .args(["test", "test/models_greeter_spec_test.rb"])
        .current_dir(&*emitted)
        .output()
        .expect("spawn spin");
    std::fs::write(emitted.join("spin-test.stdout"), &output.stdout).unwrap();
    assert!(
        output.status.success(),
        "spin test failed in {}\n=== stdout ===\n{}\n=== stderr ===\n{}",
        emitted.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

// A spec whose only Mocha call is a `double` still gets Mocha's helper wiring.
#[test]
fn a_double_only_spec_runs_on_ruby() {
    let spec = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  it "answers through a double" do
    thing = double("thing", name: "Named")
    expect(thing.name).to eq("Named")
  end
end
"#;
    app(SPEC).write("spec/models/article_double_spec.rb", spec).run_test("test/models/models_article_double_spec_test.rb").assert_passes();
}

// The point of the lane: the same examples run inside the Spinel build.
#[test]
#[ignore = "requires spin and spinel on PATH plus SQLite development libraries"]
fn rspec_examples_pass_in_the_spinel_build() {
    let (emitted, errors) = app(SPEC).emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    let files: Vec<String> = FILES.iter().map(|(stem, _)| format!("test/{stem}_test.rb")).collect();
    for (file, (stem, n)) in files.iter().zip(FILES) {
        let expected = std::fs::read_to_string(emitted.join(format!("{file}.expected")))
            .unwrap_or_else(|e| panic!("{file}.expected in {}: {e}", emitted.display()));
        let class = stem
            .split('_')
            .map(|w| w[..1].to_uppercase() + &w[1..])
            .collect::<String>();
        assert_eq!(expected, format!("{class}: {n} tests passed\n"), "{file}");
    }
    let output = std::process::Command::new("spin")
        .arg("test")
        .args(&files)
        .current_dir(&*emitted)
        .output()
        .expect("spawn spin");
    std::fs::write(emitted.join("spin-test.stdout"), &output.stdout).unwrap();
    std::fs::write(emitted.join("spin-test.stderr"), &output.stderr).unwrap();
    assert!(
        output.status.success(),
        "spin test failed in {}\n=== stdout ===\n{}\n=== stderr ===\n{}",
        emitted.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

// `type: :request` groups are integration tests: `get` drives the app and
// `response` is the one it answered, with a failing control.
const REQUEST_SPEC: &str = r#"require "rails_helper"

RSpec.describe "Articles", type: :request do
  it "lists the articles" do
    get "/articles"
    expect(response.status).to eq(200)
  end
end
"#;

fn request_app(spec: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("roundhouse.yml", "test_paths:\n  - spec/requests\n")
        .write("spec/requests/articles_spec.rb", spec)
}

#[test]
fn request_specs_run_as_integration_tests() {
    request_app(REQUEST_SPEC).run_test("test/models/requests_articles_spec_test.rb").assert_passes();
}

#[test]
fn a_request_spec_with_the_wrong_status_fails() {
    let run = request_app(&REQUEST_SPEC.replace("eq(200)", "eq(404)")).run_test("test/models/requests_articles_spec_test.rb");
    assert!(run.errors.is_empty(), "{:?}", run.errors);
    assert!(!run.program_succeeded(), "a wrong status passed:\n{}\n{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("FAIL RequestsArticlesSpec#test_lists_the_articles: assertion failed"), "failed for another reason:\n{}\n{}", run.stdout, run.stderr);
}

/// `type: :job`, declared or inferred from `spec/jobs`, and a type only the suite names (`type: :interactor`) are plain
/// examples. A hook and an `include` filtered by the custom type reach its examples and not the job's.
/// A custom-type group nested in a request group keeps the request helpers it inherits.
const TYPED_SPECS: [(&str, &str, &str); 4] = [
    (
        "spec/interactors/doubler_spec.rb",
        "test/models/interactors_doubler_spec_test.rb",
        r#"require "rails_helper"

RSpec.describe Doubler, type: :interactor do
  it "doubles, with the interactor setup" do
    expect(Doubler.new.call(4)).to eq(8)
    expect(@interactor).to eq(true)
    expect(interactor_label).to eq("interactor")
  end
end
"#,
    ),
    (
        "spec/jobs/doubler_job_spec.rb",
        "test/models/jobs_doubler_job_spec_test.rb",
        r#"require "rails_helper"

RSpec.describe "Doubler from a job" do
  it "runs without the interactor setup" do
    expect(Doubler.new.call(3)).to eq(6)
    expect(@interactor).to be_nil
  end
end
"#,
    ),
    (
        "spec/interactors/nested_spec.rb",
        "test/models/interactors_nested_inner_spec_test.rb",
        r#"require "rails_helper"

RSpec.describe "Nested", type: :request do
  describe "Inner", type: :interactor do
    it "drives the app, with the interactor setup" do
      get "/articles"
      expect(response).to have_http_status(:ok)
      expect(@interactor).to eq(true)
    end
  end
end
"#,
    ),
    (
        "spec/interactors/typed_job_spec.rb",
        "test/models/interactors_typed_job_spec_test.rb",
        r#"require "rails_helper"

RSpec.describe "A declared job", type: :job do
  it "runs without the interactor setup" do
    expect(Doubler.new.call(5)).to eq(10)
    expect(@interactor).to be_nil
  end
end
"#,
    ),
];

fn typed_app() -> emit_and_run::Overlay {
    let helper = RAILS_HELPER.replace(
        "  config.include ArticleHelpers\n",
        "  config.include ArticleHelpers\n  config.before(type: :interactor) { @interactor = true }\n  config.include InteractorLabels, type: :interactor\n",
    );
    TYPED_SPECS.iter().fold(
        emit_and_run::real_blog()
            .write("roundhouse.yml", "test_paths:\n  - spec/interactors\n  - spec/jobs\n")
            .write("app/models/doubler.rb", "class Doubler\n  def call(number)\n    number * 2\n  end\nend\n")
            .write("spec/rails_helper.rb", &helper)
            .write("spec/spec_helper.rb", SPEC_HELPER)
            .write("spec/support/article_helpers.rb", SUPPORT)
            .write("spec/support/interactor_labels.rb", "module InteractorLabels\n  def interactor_label\n    \"interactor\"\n  end\nend\n"),
        |app, (path, _, spec)| app.write(path, spec),
    )
}

#[test]
fn job_and_custom_type_specs_run_as_plain_tests() {
    for (_, test, _) in TYPED_SPECS {
        typed_app().run_test(test).assert_passes();
    }
}

// The control: a wrong answer in a custom-type example fails there.
#[test]
fn a_failing_custom_type_spec_fails_the_emitted_test() {
    let (path, test, spec) = TYPED_SPECS[0];
    let run = typed_app().write(path, &spec.replace("eq(8)", "eq(9)")).run_test(test);
    assert!(run.errors.is_empty(), "{:?}", run.errors);
    assert!(!run.program_succeeded(), "a wrong answer passed:\n{}\n{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("FAIL InteractorsDoublerSpec#"), "failed for another reason:\n{}\n{}", run.stdout, run.stderr);
}

/// A nested group is a subclass of the one around it: a module `config.include` gives the outer group by its type is
/// the inner group's too, beside the one the inner group's own type takes; a name both define is the inner group's,
/// reached through another helper or not (rspec-core 3.13's answers).
#[test]
fn a_nested_group_keeps_the_modules_its_outer_groups_type_includes() {
    let helper = RAILS_HELPER.replace(
        "  config.include ArticleHelpers\n",
        "  config.include ArticleHelpers\n  config.include ModelLabels, type: :model\n  config.include RequestLabels, type: :request\n",
    );
    let spec = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  describe "Labels", type: :request do
    it "reads both groups' modules" do
      expect(model_label).to eq("model")
      expect(request_label).to eq("request inner")
    end
  end
end
"#;
    emit_and_run::real_blog()
        .write("roundhouse.yml", CONFIG)
        .write("spec/rails_helper.rb", &helper)
        .write("spec/spec_helper.rb", SPEC_HELPER)
        .write("spec/support/article_helpers.rb", SUPPORT)
        .write("spec/support/model_labels.rb", "module ModelLabels\n  def model_label\n    \"model\"\n  end\n\n  def pick\n    \"outer\"\n  end\nend\n")
        .write("spec/support/request_labels.rb", "module RequestLabels\n  def pick\n    \"inner\"\n  end\n\n  def request_label\n    \"request \" + pick\n  end\nend\n")
        .write("spec/models/article_spec.rb", spec)
        .run_test("test/models/models_article_labels_spec_test.rb")
        .assert_passes();
}

/// A top-level helper that calls a name an included module and the top level both define reaches the module's: Ruby
/// looks in the group, then its included modules, then Object (rspec-core 3.13's answer).
#[test]
fn a_top_level_helper_reaches_an_included_modules_method_before_objects() {
    let helper = RAILS_HELPER.replace("  config.include ArticleHelpers\n", "  config.include ArticleHelpers\n  config.include Picks\nend\n\ndef label\n  \"top \" + pick\nend\n\ndef pick\n  \"object\"\n");
    let spec = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  describe "Picks" do
    it "takes the module's pick" do
      expect(label).to eq("top module")
    end
  end
end
"#;
    emit_and_run::real_blog()
        .write("roundhouse.yml", CONFIG)
        .write("spec/rails_helper.rb", &helper)
        .write("spec/spec_helper.rb", SPEC_HELPER)
        .write("spec/support/article_helpers.rb", SUPPORT)
        .write("spec/support/picks.rb", "module Picks\n  def pick\n    \"module\"\n  end\nend\n")
        .write("spec/models/article_spec.rb", spec)
        .run_test("test/models/models_article_picks_spec_test.rb")
        .assert_passes();
}

/// Two support files that open one module: both openings' methods reach the example, the later definition of a name
/// winning, as Ruby's reopening gives.
#[test]
fn a_support_module_opened_twice_keeps_both_openings() {
    let helper = RAILS_HELPER.replace("  config.include ArticleHelpers\n", "  config.include ArticleHelpers\n  config.include Twice\n");
    let spec = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  describe "Twice" do
    it "reads both openings" do
      expect(first_label + " " + second_label).to eq("first later")
    end
  end
end
"#;
    emit_and_run::real_blog()
        .write("roundhouse.yml", CONFIG)
        .write("spec/rails_helper.rb", &helper)
        .write("spec/spec_helper.rb", SPEC_HELPER)
        .write("spec/support/article_helpers.rb", SUPPORT)
        .write("spec/support/twice_a.rb", "module Twice\n  def first_label\n    \"first\"\n  end\n\n  def second_label\n    \"earlier\"\n  end\nend\n")
        .write("spec/support/twice_b.rb", "module Twice\n  def second_label\n    \"later\"\n  end\nend\n")
        .write("spec/models/article_spec.rb", spec)
        .run_test("test/models/models_article_twice_spec_test.rb")
        .assert_passes();
}

/// A support module's own `include` of another support module: its methods reach the example ahead of a helper
/// file's top-level `def` of the same name, as Ruby's lookup through the module's ancestors finds them.
#[test]
fn a_support_module_s_included_module_answers_first() {
    let helper = RAILS_HELPER.replace("  config.include ArticleHelpers\n", "  config.include ArticleHelpers\n  config.include Outer\n");
    let spec = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  describe "Outer" do
    it "reaches the included module" do
      expect(outer_label).to eq("outer inner")
    end
  end
end
"#;
    emit_and_run::real_blog()
        .write("roundhouse.yml", CONFIG)
        .write("spec/rails_helper.rb", &helper)
        .write("spec/spec_helper.rb", SPEC_HELPER)
        .write("spec/support/article_helpers.rb", SUPPORT)
        .write("spec/support/inner.rb", "module Inner\n  def inner_label\n    \"inner\"\n  end\nend\n")
        .write("spec/support/outer.rb", "module Outer\n  include Inner\n\n  def outer_label\n    \"outer \" + inner_label\n  end\nend\n")
        .write("spec/support/object_helpers.rb", "def inner_label\n  \"object\"\nend\n")
        .write("spec/models/article_spec.rb", spec)
        .run_test("test/models/models_article_outer_spec_test.rb")
        .assert_passes();
}

/// Two included modules that each define a bare `LABEL`: each module's method reads its own, in a parameter's
/// default too; `LabelA::LABEL` in the example is LabelA's; the copy's name doesn't take an existing constant's; and a
/// value that reads another constant loads after it.
#[test]
fn included_modules_keep_their_own_constants() {
    let helper = RAILS_HELPER.replace("  config.include ArticleHelpers\n", "  config.include ArticleHelpers\n  config.include LabelA\n  config.include LabelB\n");
    let spec = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  describe "Labels" do
    it "reads each module's constant" do
      expect(label_a + label_b + LabelA::LABEL + saved).to eq("pa-bpa-kept")
      expect(object_label.equal?(LabelA::LABEL)).to eq(true)
    end
  end
end
"#;
    emit_and_run::real_blog()
        .write("roundhouse.yml", CONFIG)
        .write("spec/rails_helper.rb", &helper)
        .write("spec/spec_helper.rb", SPEC_HELPER)
        .write("spec/support/article_helpers.rb", SUPPORT)
        .write("spec/support/label_a.rb", "module LabelA\n  PREFIX = \"p\"\n  LABEL = PREFIX + \"a\"\n  LABELA_LABEL = \"-kept\"\n\n  def label_a(text = LABEL)\n    text\n  end\n\n  def saved\n    LABELA_LABEL\n  end\nend\n")
        .write("spec/support/object_label.rb", "def object_label\n  LabelA::LABEL\nend\n")
        .write("spec/support/label_b.rb", "module LabelB\n  LABEL = \"-b\"\n\n  def label_b\n    LABEL\n  end\nend\n")
        .write("spec/models/article_spec.rb", spec)
        .run_test("test/models/models_article_labels_spec_test.rb")
        .assert_passes();
}

// A constant a later splice round reaches goes after the one an earlier round placed that it reads: the top-level
// helper reaches `label_b` (and `B = A + "b"`) only after the first round took `label_a` and `A`.
#[test]
fn a_constant_a_later_splice_round_reaches_follows_what_it_reads() {
    let support = "module ArticleHelpers\n  A = \"a\"\n  B = A + \"b\"\n\n  def article_title_for(article)\n    article.title\n  end\n\n  def label_a\n    A\n  end\n\n  def label_b\n    B\n  end\nend\n";
    let top = "def top_label\n  label_b\nend\n";
    let spec = "require \"rails_helper\"\n\nRSpec.describe Article, type: :model do\n  it \"reads both constants\" do\n    expect(label_a).to eq(\"a\")\n    expect(top_label).to eq(\"ab\")\n  end\nend\n";
    emit_and_run::real_blog()
        .write("roundhouse.yml", CONFIG)
        .write("spec/rails_helper.rb", RAILS_HELPER)
        .write("spec/spec_helper.rb", SPEC_HELPER)
        .write("spec/support/article_helpers.rb", support)
        .write("spec/support/top_label.rb", top)
        .write("spec/models/article_spec.rb", spec)
        .run_test("test/models/models_article_spec_test.rb")
        .assert_passes();
}

const DOUBLER: &str = "class Doubler\n  def self.call(n)\n    n * 2\n  end\nend\n";

// Each element's expected value is its own, so an example bound to
// another element fails. `n` in the example is the loop's, not the
// group's `let(:n)`, which the hook reads. `"sign +"` and `"sign -"` are
// one method name in the emitted test.
const LOOP_SPEC: &str = r##"require "rails_helper"

RSpec.describe Doubler do
  let(:n) { 50 }
  before { @doubled = Doubler.call(n) }

  { 1 => 2, 5 => 10, -3 => -6 }.each do |input, expected|
    it "doubles #{input}" do
      expect(Doubler.call(input)).to eq(expected)
    end
  end

  [7, 8].each do |n|
    it "doubles #{n} beside the let" do
      expect([n, @doubled]).to eq([n, 100])
      expect(n).not_to eq(50)
    end

    it "works" do
      expect(Doubler.call(n)).to eq(n + n)
    end
  end

  [["+", 4], ["-", -4]].each do |sign, expected|
    specify "sign #{sign}" do
      expect(Doubler.call((sign + "2").to_i)).to eq(expected)
    end
  end

  %w[ab cd].each do |word|
    it word do
      expect(word.length).to eq(2)
    end
  end

  # Ruby freezes a Hash's String keys, not its values.
  { "key" => "value" }.each do |key, value|
    it "keeps a String key frozen" do
      expect([key.frozen?, value.frozen?]).to eq([true, false])
      expect(key + value).to eq("keyvalue")
    end
  end

  %i[call].each do |name|
    example { expect(name).to eq(:call) }
  end
end
"##;

fn loop_app(spec: &str) -> emit_and_run::Run {
    app(SPEC)
        .write("app/models/doubler.rb", DOUBLER)
        .write("spec/models/doubler_spec.rb", spec)
        .run_test("test/models/models_doubler_spec_test.rb")
}

#[test]
fn a_loop_over_a_literal_runs_an_example_per_element() {
    let run = loop_app(LOOP_SPEC);
    run.assert_passes();
    assert!(run.stdout.contains("ModelsDoublerSpec: 13 tests passed"), "{}\n{}", run.stdout, run.stderr);
}

// One element's wrong value fails that element's example alone, the
// first and the last of two emitted under one name included.
#[test]
fn a_wrong_element_fails_its_own_example() {
    for (find, replace, fails) in [
        ("5 => 10", "5 => 11", "test_doubles_5"),
        ("[\"+\", 4]", "[\"+\", 5]", "test_sign"),
        ("[\"-\", -4]", "[\"-\", -5]", "test_sign_2"),
    ] {
        let run = loop_app(&LOOP_SPEC.replacen(find, replace, 1));
        assert!(run.errors.is_empty(), "{replace}: {:?}", run.errors);
        let failed: Vec<&str> = run.stdout.lines().filter(|l| l.contains("FAIL ")).collect();
        assert!(
            !run.program_succeeded() && failed.len() == 1 && failed[0].contains(&format!("#{fails}:")),
            "{replace}:\n{}\n{}",
            run.stdout,
            run.stderr
        );
    }
}

// A lambda owns its `return` however it is written: the example goes on
// after it, to a last expectation that fails when it is false.
#[test]
fn a_return_a_lambda_owns_does_not_end_the_example() {
    let spec = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  it "goes on" do
    seen = []
    [1, 2].each(&->(n) { seen << n; return 5 })
    [3].each(&lambda { |n| seen << n; return 5 })
    seen << Kernel.lambda { return 5 }.call
    expect(seen).to eq([1, 2, 3, 5])
  end
end
"#;
    let run = |spec: &str| app(SPEC).write("spec/models/article_lambda_spec.rb", spec).run_test("test/models/models_article_lambda_spec_test.rb");
    run(spec).assert_passes();
    let wrong = run(&spec.replace("[1, 2, 3, 5]", "[1, 2, 3, 6]"));
    assert!(wrong.errors.is_empty(), "{:?}", wrong.errors);
    assert!(!wrong.program_succeeded(), "the expectation did not run:\n{}\n{}", wrong.stdout, wrong.stderr);
}

// Factories from `spec/factories`, built by the factory_bot gem over the emitted models.
const ARTICLE_FACTORY: &str = r#"FactoryBot.define do
  factory :article do
    sequence(:title) { |n| "Article #{n}" }
    body { "A body that is long enough." }

    trait :short do
      body { "Short" }
    end

    trait :commented do
      after(:create) { |article| create(:comment, article: article) }
    end
  end

  factory :comment do
    commenter { "Ann" }
    body { "A comment that is long enough." }
    article
  end
end
"#;

const FACTORY_SPEC: &str = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  let(:article) { create(:article, title: "Named") }

  it "creates a record" do
    expect { article }.to change(Article, :count).by(1)
    expect(article).to be_persisted
    expect(article.title).to eq("Named")
  end

  it "builds without saving" do
    draft = build(:article, :short)
    expect(draft).to be_new_record
    expect(draft).not_to be_valid
    expect(draft.errors[:body].size).to eq(1)
  end

  it "runs a trait's callback" do
    expect(create(:article, :commented).comments.count).to eq(1)
  end

  it "creates a list, and an association's own record" do
    titles = create_list(:article, 3).map(&:title)
    expect(titles.uniq.size).to eq(3)
    expect(create(:comment).article).to be_persisted
    expect(attributes_for(:article)[:body]).to eq("A body that is long enough.")
  end
end
"#;

const FACTORY_SUPPORT: &str = "RSpec.configure do |config|\n  config.include FactoryBot::Syntax::Methods\nend\n";

fn factory_app(spec: &str) -> emit_and_run::Overlay {
    app(SPEC)
        .write("spec/support/factory_bot.rb", FACTORY_SUPPORT)
        .write("spec/factories/articles.rb", ARTICLE_FACTORY)
        .write("spec/models/article_factory_spec.rb", spec)
}

#[test]
fn factory_bot_builds_the_records_of_an_example() {
    let file = "test/models/models_article_factory_spec_test.rb";
    factory_app(FACTORY_SPEC).run_test(file).assert_passes();
    // Without the trait, the record no longer has the comment.
    let run = factory_app(&FACTORY_SPEC.replacen("create(:article, :commented)", "create(:article)", 1)).run_test(file);
    assert!(run.errors.is_empty(), "{:?}", run.errors);
    assert!(!run.program_succeeded(), "the example passed without its trait:\n{}\n{}", run.stdout, run.stderr);
}

#[test]
fn factory_bot_reads_a_single_factories_file() {
    app(SPEC)
        .write("spec/support/factory_bot.rb", FACTORY_SUPPORT)
        .write("spec/factories.rb", ARTICLE_FACTORY)
        .write("spec/models/article_factory_spec.rb", FACTORY_SPEC)
        .run_test("test/models/models_article_factory_spec_test.rb")
        .assert_passes();
}

#[test]
fn factory_bot_is_declared_on_ruby_and_refused_where_the_gem_does_not_run() {
    use roundhouse::project::BuildTarget;
    for target in [BuildTarget::Ruby, BuildTarget::Jruby] {
        let (emitted, errors) = factory_app(FACTORY_SPEC).emit(target);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(std::fs::read_to_string(emitted.join("Gemfile")).unwrap().contains("gem \"factory_bot\""));
    }
    for target in [BuildTarget::Spinel, BuildTarget::Go] {
        let (_, errors) = factory_app(FACTORY_SPEC).emit(target);
        assert!(errors.iter().any(|e| e.contains("FactoryBot::Syntax::Methods")), "{errors:?}");
    }
}

#[test]
fn factory_bot_reaches_only_the_groups_its_include_names() {
    // Loaded with no factory of its own, too: the include names the gem's module.
    const OTHER: &str = r#"require "rails_helper"

RSpec.describe Article, type: :other do
  it "has no factory methods" do
    expect(respond_to?(:create, true)).to eq(false)
  end
end
"#;
    let typed = FACTORY_SUPPORT.replacen("Methods", "Methods, type: :model", 1);
    let (other, model) = ("test/models/models_article_other_spec_test.rb", "test/models/models_article_factory_spec_test.rb");
    let overlay = || factory_app(FACTORY_SPEC).write("spec/support/factory_bot.rb", &typed).write("spec/models/article_other_spec.rb", OTHER);
    overlay().run_test(other).assert_passes();
    overlay().run_test(model).assert_passes();
    app(SPEC)
        .write("spec/support/factory_bot.rb", FACTORY_SUPPORT)
        .write("spec/models/plain_spec.rb", "require \"rails_helper\"\n\nRSpec.describe Article do\n  it(\"runs\") { expect(1).to eq(1) }\nend\n")
        .run_test("test/models/models_plain_spec_test.rb")
        .assert_passes();
}

#[test]
fn the_gemfile_names_factory_bot_for_a_minitest_suites_factories() {
    let (emitted, errors) =
        emit_and_run::real_blog().write("test/factories.rb", ARTICLE_FACTORY).emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(std::fs::read_to_string(emitted.join("Gemfile")).unwrap().contains("gem \"factory_bot\""));
}

#[test]
fn faker_reads_its_translations_beside_the_apps_i18n() {
    const FACTORY: &str = r##"FactoryBot.define do
  factory :article do
    title { Faker::Lorem.sentence(word_count: 4) }
    body { "#{Faker::Name.name} wrote #{Faker::Lorem.paragraph} at length" }
  end
end
"##;
    const SPEC_BODY: &str = r#"require "rails_helper"

RSpec.describe Article, type: :model do
  it "fills a factory" do
    expect(create(:article).title.split.length).to eq(4)
  end

  it "answers in another locale, and in English where that has no translation" do
    Faker::Config.locale = :"pt-BR"
    expect(Faker::Address.country).to eq("Lugar Nenhum")
    expect(Faker::Creature::Bird.common_name).to be_a(String)
    Faker::Config.locale = nil
    expect(Faker::Address.country).not_to eq("Lugar Nenhum")
  end

  it "keeps the app's own translations" do
    expect(I18n.t("greeting")).to eq("Hello from the app")
    expect(Faker::Internet.email).to include("@")
  end
end
"#;
    let file = "test/models/models_article_factory_spec_test.rb";
    let overlay = || {
        factory_app(SPEC_BODY)
            .write("spec/factories/articles.rb", FACTORY)
            .write("config/locales/greeting.en.yml", "en:\n  greeting: Hello from the app\n")
            .write("config/locales/faker.pt-BR.yml", "pt-BR:\n  faker:\n    address:\n      country: [Lugar Nenhum]\n")
    };
    overlay().run_test(file).assert_passes();
    // Named by the factory alone.
    let only_factory = "require \"rails_helper\"\n\nRSpec.describe Article, type: :model do\n  it(\"fills\") { expect(create(:article).title).to be_present }\nend\n";
    let app = overlay().write("spec/models/article_factory_spec.rb", only_factory);
    let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(std::fs::read_to_string(emitted.join("Gemfile")).unwrap().contains("gem \"faker\""));
    overlay().write("spec/models/article_factory_spec.rb", only_factory).run_test(file).assert_passes();
}
