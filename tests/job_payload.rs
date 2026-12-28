//! ActiveJob payloads (`lower::job_payload`): the codec plan each job
//! gets from its call sites, the enqueue arm the Ruby emitter rewrites,
//! and the `JobRegistry` text `project.rs` writes.
//!
//! The plan comes from `perform_later` CALL SITES, not `perform`'s own
//! signature, which is untyped for every corpus job (nothing calls
//! `perform` directly before the wrappers exist). A job whose arguments
//! all have a codec gets a payload; any other keeps its Proc and a
//! `job-closure-fallback` ledger line. The hold arm (the `:test`
//! adapter) and the inline arm are not touched.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::app::App;
use roundhouse::emit::ruby;
use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::lower::job_payload::{Codec, JobPlan, registry_source};

fn tree(files: &[(&str, &str)]) -> HashMap<PathBuf, Vec<u8>> {
    files.iter().map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec())).collect()
}

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :rooms do |t|
    t.string :name
    t.string :type
  end
  create_table :messages do |t|
    t.integer :room_id
    t.string :body
  end
  create_table :users do |t|
    t.string :name
  end
end
"#;

fn app() -> App {
    let mut app = ingest_app_from_tree(tree(&[
        ("db/schema.rb", SCHEMA),
        (
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        ),
        (
            "app/models/room.rb",
            r#"class Room < ApplicationRecord
  has_many :messages

  def receive(message)
    push_later(message)
  end

  def push_later(message)
    PushJob.perform_later(self, message)
  end
end
"#,
        ),
        ("app/models/rooms/open.rb", "class Rooms::Open < Room\nend\n"),
        (
            "app/models/message.rb",
            r#"class Message < ApplicationRecord
  belongs_to :room
  after_create_commit -> { room.receive(self) }

  def notify
    NotifyJob.perform_later(self)
  end
end
"#,
        ),
        (
            "app/models/user.rb",
            r#"class User < ApplicationRecord
  def self.later
    NullableJob.perform_later(User.find_by(id: 1))
    PrimitivesJob.perform_later(1, "x", 1.5, true, :a, [1, 2])
    QueueJob.perform_later
  end
end
"#,
        ),
        (
            "app/jobs/application_job.rb",
            "class ApplicationJob < ActiveJob::Base\nend\n",
        ),
        (
            "app/jobs/push_job.rb",
            "class PushJob < ApplicationJob\n  def perform(room, message)\n    nil\n  end\nend\n",
        ),
        (
            "app/jobs/notify_job.rb",
            "class NotifyJob < ApplicationJob\n  def perform(*messages)\n    nil\n  end\nend\n",
        ),
        (
            "app/jobs/nullable_job.rb",
            "class NullableJob < ApplicationJob\n  def perform(user)\n    nil\n  end\nend\n",
        ),
        (
            "app/jobs/primitives_job.rb",
            "class PrimitivesJob < ApplicationJob\n  def perform(n, s, f, b, sym, ids)\n    nil\n  end\nend\n",
        ),
        (
            "app/jobs/queue_job.rb",
            "class QueueJob < ApplicationJob\n  queue_as :mailers\n  discard_on ActiveJob::DeserializationError\n\n  def perform\n    nil\n  end\nend\n",
        ),
        (
            "app/jobs/untyped_job.rb",
            "class UntypedJob < ApplicationJob\n  def perform(*args)\n    nil\n  end\nend\n",
        ),
    ]))
    .expect("ingest job app");
    roundhouse::session::analyze_and_lower(&mut app);
    app
}

fn plan<'a>(app: &'a App, job: &str) -> &'a JobPlan {
    app.job_plans
        .iter()
        .find(|p| p.job == job)
        .unwrap_or_else(|| panic!("no plan for {job}: {:#?}", app.job_plans))
}

fn emitted(app: &App, suffix: &str) -> String {
    let files = ruby::emit_library(app);
    files
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with(suffix))
        .map(|f| f.content.clone())
        .unwrap_or_else(|| panic!("no file ending in {suffix}"))
}

fn room_record() -> Codec {
    Codec::Record { model: "Room".to_string(), accepts: vec!["Room".to_string(), "Rooms::Open".to_string()] }
}

#[test]
fn codecs_come_from_the_call_sites() {
    let app = app();

    // `message` reaches `perform_later` through `Room#receive`, whose
    // only caller is Message's block-form `after_create_commit`. That
    // callback has to count as a call site for the type to arrive.
    let push = plan(&app, "PushJob");
    assert!(push.is_payload(), "{push:#?}");
    assert_eq!(push.params[0].codec, room_record(), "the STI base, accepting its subclass");
    assert_eq!(
        push.params[1].codec,
        Codec::Record { model: "Message".to_string(), accepts: vec!["Message".to_string()] }
    );

    let notify = plan(&app, "NotifyJob");
    assert!(notify.params[0].rest, "{notify:#?}");
    assert!(matches!(&notify.params[0].codec, Codec::Record { model, .. } if model == "Message"));

    let nullable = plan(&app, "NullableJob");
    assert!(
        matches!(&nullable.params[0].codec, Codec::NullableRecord { model, .. } if model == "User"),
        "{nullable:#?}"
    );

    let prims = plan(&app, "PrimitivesJob");
    let codecs: Vec<&Codec> = prims.params.iter().map(|p| &p.codec).collect();
    assert_eq!(
        codecs,
        vec![
            &Codec::Int,
            &Codec::Str,
            &Codec::Float,
            &Codec::Bool,
            &Codec::Sym,
            &Codec::Array(Box::new(Codec::Int)),
        ],
        "{prims:#?}"
    );
}

#[test]
fn queue_as_and_discard_on_reach_the_plan() {
    let app = app();
    let queue = plan(&app, "QueueJob");
    assert!(queue.is_payload() && queue.params.is_empty(), "{queue:#?}");
    assert_eq!(queue.queue, "mailers");
    assert!(queue.discards_deserialization_error);
    let push = plan(&app, "PushJob");
    assert_eq!(push.queue, "default");
    assert!(!push.discards_deserialization_error);
}

#[test]
fn a_job_without_typed_arguments_keeps_its_proc() {
    let app = app();
    let untyped = plan(&app, "UntypedJob");
    let fallback = untyped.fallback.as_ref().expect("UntypedJob has no call site");
    assert!(fallback.reason.contains("no call site"), "{fallback:?}");

    let src = emitted(&app, "untyped_job.rb");
    assert!(src.contains("ActiveJob.enqueue_on(\"default\", -> {"), "the Proc stays:\n{src}");
    assert!(!src.contains("enqueue_payload"), "{src}");
}

#[test]
fn only_the_enqueue_arm_changes() {
    let app = app();
    let src = emitted(&app, "push_job.rb");
    assert!(
        src.contains("ActiveJob.enqueue_payload_on(\"default\", JobRegistry.payload_push_job(room, message))"),
        "the enqueue arm writes a payload:\n{src}"
    );
    assert!(!src.contains("ActiveJob.enqueue_on(\"default\", -> {"), "no Proc on the drain path:\n{src}");
    // The `:test` adapter's arm and the inline arm are as before.
    assert!(src.contains(r#"ActiveJob.hold("PushJob", -> {"#), "{src}");
    assert!(src.contains("new.perform(room, message)"), "{src}");
}

#[test]
fn the_registry_writes_and_reads_each_payload_job() {
    let app = app();
    let src = registry_source(&app.job_plans, false);

    assert!(src.contains("def self.payload_push_job(room, message)"), "{src}");
    // The wrapper hands its rest parameter over as one Array.
    assert!(src.contains("def self.payload_notify_job(messages)"), "{src}");
    assert!(
        src.contains(r#"ActiveJob::Payload.build("PushJob", "default", ActiveJob::Arguments.list([ActiveJob::Arguments.record(room.to_gid_uri), ActiveJob::Arguments.record(message.to_gid_uri)]))"#),
        "{src}"
    );
    assert!(src.contains(r#"ActiveJob::Payload.build("QueueJob", "mailers", ActiveJob::Arguments.list([]))"#), "{src}");
    assert!(
        src.contains("messages.map { |a| ActiveJob::Arguments.record(a.to_gid_uri) }"),
        "a rest parameter flattens into the argument list:\n{src}"
    );
    assert!(src.contains("(user.nil? ? ActiveJob::Arguments.null : ActiveJob::Arguments.record(user.to_gid_uri))"), "{src}");
    assert!(src.contains("ActiveJob::Arguments.list(ids.map { |e| ActiveJob::Arguments.int(e) })"), "{src}");

    assert!(src.contains("      PushJob.new.perform(locate_room_at(args, 0), locate_message_at(args, 1))\n      true\n"), "{src}");
    assert!(src.contains("NotifyJob.new.perform(*locate_message_from(args, 0))"), "{src}");
    assert!(src.contains("NullableJob.new.perform((ActiveJob::Arguments.null_at(args, 0) ? nil : locate_user_at(args, 0)))"), "{src}");
    assert!(
        src.contains("PrimitivesJob.new.perform(ActiveJob::Arguments.int_at(args, 0), ActiveJob::Arguments.str_at(args, 1), ActiveJob::Arguments.float_at(args, 2), ActiveJob::Arguments.bool_at(args, 3), ActiveJob::Arguments.sym_at(args, 4), ActiveJob::Arguments.int_array_at(args, 5))"),
        "{src}"
    );
    assert!(src.contains("      QueueJob.new.perform\n"), "{src}");
    assert!(!src.contains(r#"when "UntypedJob""#), "a Proc job has no arm:\n{src}");

    assert!(src.contains(r#"job_class == "QueueJob""#), "the discard table:\n{src}");
    assert!(
        src.contains(r#"unless name == "Room" || name == "Rooms::Open""#),
        "the locator accepts the STI subclass by literal name:\n{src}"
    );
    assert!(src.contains("record = Room.find_by(id: GlobalID::Locator.cast_id(parts[2]))"), "{src}");
    assert!(!src.contains("constantize"), "{src}");
}

#[test]
fn an_app_without_jobs_keeps_an_empty_registry() {
    let src = registry_source(&[], false);
    assert_eq!(
        src,
        "  def self.perform(job_class, args, job_data = nil)\n    false\n  end\n\n  def self.instantiate(job_class)\n    nil\n  end\n\n  def self.discards_deserialization_error(job_class)\n    false\n  end\n\n  def self.handler_for(job_class, e)\n    0\n  end\n\n  def self.retry_rule(id)\n    ActiveJob::RetryRule.new(\"\", 0.0, false, 0, \"\", false, 0, 0.0)\n  end\n\n  def self.sidekiq_retry(job_class)\n    \"true\"\n  end\n\n  def self.sidekiq_extra(job_class)\n    \"\"\n  end\n"
    );
}

fn handler_app(adapter: &str) -> App {
    let mut app = ingest_app_from_tree(tree(&[
        ("db/schema.rb", SCHEMA),
        (
            "config/environments/production.rb",
            &format!("Rails.application.configure do\n  config.active_job.queue_adapter = :{adapter}\nend\n"),
        ),
        ("app/models/flaky.rb", "class Flaky < StandardError\nend\n\nclass Slow < StandardError\nend\n"),
        (
            "app/models/user.rb",
            "class User < ActiveRecord::Base\n  def later\n    HandledJob.perform_later(name.to_s)\n  end\nend\n",
        ),
        (
            "app/jobs/application_job.rb",
            "class ApplicationJob < ActiveJob::Base\n  discard_on ActiveJob::DeserializationError\n  sidekiq_options retry: 5, retry_queue: \"slow\"\n  self.retry_jitter = 0.25\nend\n",
        ),
        (
            "app/jobs/handled_job.rb",
            r#"class HandledJob < ApplicationJob
  sidekiq_options retry: 2
  retry_on Flaky, Slow, wait: :polynomially_longer, attempts: :unlimited
  retry_on Unknown, wait: 1
  retry_on Flaky, wait: ->(n) { n * 2 }
  retry_on Slow, wait: 2.minutes, attempts: 3, queue: :low, priority: 1, jitter: 0.5
  discard_on Flaky

  def perform(name)
    nil
  end
end
"#,
        ),
    ]))
    .expect("ingest handler app");
    roundhouse::session::analyze_and_lower(&mut app);
    app
}

/// Under `:sidekiq` a job's handlers are planned in ActiveJob's search
/// order: its own, last declared first, then its ancestors'. A handler
/// naming a class the tree doesn't define, or with a computed option,
/// isn't carried.
#[test]
fn handlers_are_planned_in_search_order() {
    use roundhouse::lower::job_payload::{JobHandler, RetryWait};
    let app = handler_app("sidekiq");
    let p = plan(&app, "HandledJob");
    assert!(p.is_payload(), "{p:#?}");
    assert_eq!(
        p.handlers,
        vec![
            JobHandler::Discard { exceptions: vec!["Flaky".into()] },
            JobHandler::Retry {
                exceptions: vec!["Slow".into()],
                wait: RetryWait::Seconds(120.0),
                attempts: 3,
                queue: "low".into(),
                priority: Some(1),
                jitter: Some(0.5),
            },
            JobHandler::Retry {
                exceptions: vec!["Flaky".into(), "Slow".into()],
                wait: RetryWait::PolynomiallyLonger,
                attempts: 0,
                queue: String::new(),
                priority: None,
                jitter: None,
            },
            JobHandler::Discard { exceptions: vec!["ActiveJob::DeserializationError".into()] },
        ]
    );
    assert_eq!(p.retry_jitter, 0.25);
    assert_eq!(
        p.sidekiq_options,
        vec![("retry".to_string(), "2".to_string()), ("retry_queue".to_string(), "\"slow\"".to_string())]
    );

    let src = registry_source(&app.job_plans, true);
    assert!(src.contains("      return -1 if e.is_a?(Flaky)\n      return 1 if e.is_a?(Slow)\n      return 2 if e.is_a?(Flaky) || e.is_a?(Slow)\n"), "{src}");
    assert!(src.contains("ActiveJob::RetryRule.new(\"[Flaky, Slow]\", 0.0, true, 0, \"\", false, 0, 0.25)"), "{src}");
    assert!(src.contains("return \"2\" if job_class == \"HandledJob\""), "{src}");
    assert!(src.contains(r#"return ",\"retry_queue\":\"slow\"" if job_class == "HandledJob""#), "{src}");

    let off = handler_app("solid_queue");
    let p = plan(&off, "HandledJob");
    assert!(p.handlers.is_empty() && p.sidekiq_options.is_empty(), "{p:#?}");
}

/// An exception class declared inside the job resolves as Ruby resolves
/// it, `NestedJob::Retryable` first, while `::Retryable` names the
/// top-level class, and the job's own `RuntimeError` shadows the runtime's;
/// an initializer's `ActiveJob::Base.retry_jitter =`, written `1e-2`, wins
/// over `load_defaults`' 0.15; and `sidekiq_options` keeps `retry` beside
/// a `queue:` the worker leaves to ActiveJob.
#[test]
fn a_nested_exception_class_and_the_base_jitter_spelling() {
    let mut app = ingest_app_from_tree(tree(&[
        ("db/schema.rb", SCHEMA),
        (
            "config/application.rb",
            "module Blog\n  class Application < Rails::Application\n    config.load_defaults 8.0\n  end\nend\n",
        ),
        (
            "config/environments/production.rb",
            "Rails.application.configure do\n  config.active_job.queue_adapter = :sidekiq\nend\n",
        ),
        ("config/initializers/active_job.rb", "ActiveJob::Base.retry_jitter = 1e-2\n"),
        ("app/models/retryable.rb", "class Retryable < StandardError\nend\n"),
        (
            "app/models/user.rb",
            "class User < ActiveRecord::Base\n  def later\n    NestedJob.perform_later(name.to_s)\n  end\nend\n",
        ),
        ("app/jobs/application_job.rb", "class ApplicationJob < ActiveJob::Base\nend\n"),
        (
            "app/jobs/nested_job.rb",
            "class NestedJob < ApplicationJob\n  class Retryable < StandardError\n  end\n\n  class RuntimeError < StandardError\n  end\n\n  sidekiq_options retry: 4, queue: \"other\"\n  retry_on Retryable, wait: 1\n  discard_on ::Retryable\n  discard_on RuntimeError\n\n  def perform(name)\n    nil\n  end\nend\n",
        ),
    ]))
    .expect("ingest nested app");
    roundhouse::session::analyze_and_lower(&mut app);
    let p = plan(&app, "NestedJob");
    assert_eq!(p.handlers.len(), 3, "{p:#?}");
    assert_eq!(p.handlers[0].exceptions(), &["NestedJob::RuntimeError".to_string()][..], "{p:#?}");
    assert_eq!(p.handlers[1].exceptions(), &["Retryable".to_string()][..], "{p:#?}");
    assert_eq!(p.handlers[2].exceptions(), &["NestedJob::Retryable".to_string()][..], "{p:#?}");
    assert_eq!(p.sidekiq_options, vec![("retry".to_string(), "4".to_string())]);
    assert_eq!(p.retry_jitter, 0.01);
    let diagnostics = roundhouse::lower::job_payload::handler_diagnostics(&app);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
}

/// A job that enqueues itself without naming its class (and is
/// subclassed, so `self.class` can't be resolved to it), and a job that
/// takes a class with no table, keep their Procs.
#[test]
fn unattributable_calls_and_tableless_models_keep_the_proc() {
    let mut app = ingest_app_from_tree(tree(&[
        ("db/schema.rb", SCHEMA),
        (
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        ),
        ("app/models/user.rb", "class User < ApplicationRecord\nend\n"),
        (
            "app/models/search.rb",
            "class Search\n  include ActiveModel::Model\n\n  def self.run\n    SearchJob.perform_later(Search.new)\n    RetryJob.perform_later(User.first)\n  end\nend\n",
        ),
        ("app/jobs/application_job.rb", "class ApplicationJob < ActiveJob::Base\nend\n"),
        (
            "app/jobs/search_job.rb",
            "class SearchJob < ApplicationJob\n  def perform(search)\n    nil\n  end\nend\n",
        ),
        (
            "app/jobs/retry_job.rb",
            "class RetryJob < ApplicationJob\n  def perform(user)\n    self.class.perform_later(user)\n  end\nend\n",
        ),
        // A subclass makes `self.class` either job, so it stays unnamed.
        ("app/jobs/urgent_retry_job.rb", "class UrgentRetryJob < RetryJob\nend\n"),
    ]))
    .expect("ingest job app");
    roundhouse::session::analyze_and_lower(&mut app);
    let search = plan(&app, "SearchJob");
    assert!(!search.is_payload(), "a model without a table has no codec: {search:#?}");
    let retry = plan(&app, "RetryJob");
    let fallback = retry.fallback.as_ref().expect("self.class.perform_later is unattributable");
    assert!(fallback.reason.contains("doesn't name the job class"), "{fallback:?}");
    assert!(fallback.wildcard_spans.is_empty(), "per-job unattributed has no wildcard spans: {fallback:?}");
}

#[test]
fn unknown_receivers_record_each_distinct_wildcard_span_and_keep_every_job_fail_closed() {
    let mut app = ingest_app_from_tree(tree(&[
        ("db/schema.rb", SCHEMA),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n"),
        ("app/models/enqueues.rb", "class Enqueues\n  def self.run(a, b)\n    GreetingJob.perform_later(\"hi\")\n    CountJob.perform_later(7)\n    a.perform_later(1)\n    b.perform_later(2)\n  end\nend\n"),
        ("app/jobs/application_job.rb", "class ApplicationJob < ActiveJob::Base\nend\n"),
        ("app/jobs/greeting_job.rb", "class GreetingJob < ApplicationJob\n  def perform(name)\n    nil\n  end\nend\n"),
        ("app/jobs/count_job.rb", "class CountJob < ApplicationJob\n  def perform(n)\n    nil\n  end\nend\n"),
    ]))
    .expect("ingest wildcard app");
    roundhouse::session::analyze_and_lower(&mut app);
    for job in ["GreetingJob", "CountJob"] {
        let p = plan(&app, job);
        let fb = p.fallback.as_ref().expect("unknown receiver keeps every job fail-closed");
        assert!(fb.reason.contains("doesn't name the job class"), "{job}: {fb:?}");
        assert_eq!(fb.wildcard_spans.len(), 2, "{job}: {fb:?}");
    }
}

/// The list reader a rest of records gets calls only readers the
/// Spinel runtime defines. The runtime renamed `Arguments.count` to
/// `arg_count` (a second user `count(x)` breaks Spinel's poly
/// `adapter.count`), and a stale `count(args)` here makes every
/// `--target spinel` build of such an app refuse with "unsupported
/// call: CallNode `count`".
#[test]
fn the_rest_reader_calls_only_runtime_readers() {
    let app = app();
    let src = registry_source(&app.job_plans, false);

    assert!(
        src.contains("(from...ActiveJob::Arguments.arg_count(args)).map { |j| locate_message_at(args, j) }"),
        "{src}"
    );
    assert!(!src.contains("Arguments.count("), "{src}");

    let runtime = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/spinel/active_job_serialization.rb"),
    )
    .expect("read the ActiveJob runtime");
    let arguments: Vec<&str> = runtime
        .lines()
        .skip_while(|l| l.trim_end() != "  module Arguments")
        .take_while(|l| l.trim_end() != "  end")
        .filter_map(|l| l.trim_start().strip_prefix("def self."))
        .map(|l| l.split(|c: char| c == '(' || c.is_whitespace()).next().unwrap_or(""))
        .collect();
    assert!(arguments.contains(&"gid_parts"), "parsed the Arguments module: {arguments:?}");
    for call in src.split("ActiveJob::Arguments.").skip(1) {
        let name: String = call.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        assert!(
            arguments.contains(&name.as_str()),
            "the registry calls ActiveJob::Arguments.{name}, which the runtime doesn't define:\n{src}"
        );
    }
}

fn keyword_app(target: Option<roundhouse::build_target::BuildTarget>) -> App {
    let mut app = ingest_app_from_tree(tree(&[
        ("db/schema.rb", SCHEMA),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n"),
        ("app/models/user.rb", "class User < ApplicationRecord\n  def self.later\n    OptJob.perform_later(1, note: \"y\")\n    ReqJob.perform_later(1, note: \"y\")\n  end\nend\n"),
        ("app/jobs/application_job.rb", "class ApplicationJob < ActiveJob::Base\nend\n"),
        ("app/jobs/opt_job.rb", "class OptJob < ApplicationJob\n  def perform(n, note: \"x\")\n    nil\n  end\nend\n"),
        ("app/jobs/req_job.rb", "class ReqJob < ApplicationJob\n  def perform(n, note:)\n    nil\n  end\nend\n"),
    ]))
    .expect("ingest keyword job app");
    match target {
        Some(target) => {
            roundhouse::session::analyze_and_lower_for(&mut app, target);
        }
        None => {
            roundhouse::session::analyze_and_lower(&mut app);
        }
    }
    app
}

/// On the Ruby family a job's keywords stay keywords: the wrappers forward
/// them by name, the payload writes them in the trailing Hash Rails flags,
/// and the drain passes them back by name.
#[test]
fn keyword_parameters_forward_and_ride_the_payload_on_the_ruby_family() {
    let app = keyword_app(Some(roundhouse::build_target::BuildTarget::Ruby));
    for job in ["OptJob", "ReqJob"] {
        let p = plan(&app, job);
        assert!(p.fallback.is_none(), "{job}: {:?}", p.fallback);
        assert!(p.params.iter().any(|p| p.keyword && p.name.as_str() == "note" && p.codec == Codec::Str), "{:?}", p.params);
    }
    let req = emitted(&app, "req_job.rb");
    assert!(req.contains("def self.perform_later(n, note:)"), "{req}");
    assert!(req.contains("new.perform(n, note: note)"), "{req}");
    let src = registry_source(&app.job_plans, false);
    assert!(src.contains("ActiveJob::Arguments.keywords([\"note\"], [ActiveJob::Arguments.str(note)])"), "{src}");
    assert!(
        src.contains("ReqJob.new.perform(ActiveJob::Arguments.int_at(args, 0), note: ActiveJob::Arguments.str_at(ActiveJob::Arguments.keyword_args(args, \"note\"), 0))"),
        "{src}"
    );
    assert!(
        src.contains("note: (ActiveJob::Arguments.keyword_given?(args, \"note\") ? ActiveJob::Arguments.str_at(ActiveJob::Arguments.keyword_args(args, \"note\"), 0) : +\"x\")"),
        "{src}"
    );
}

/// A target whose keywords are trailing positionals has no slot a caller
/// can fill by name for a required keyword, so that job gets no wrapper.
#[test]
fn a_required_keyword_still_has_no_wrapper_off_the_ruby_family() {
    let app = keyword_app(None);
    let req = emitted(&app, "req_job.rb");
    assert!(!req.contains("def self.perform_later"), "{req}");
}

/// A literal default goes into the reader as Ruby that means the same
/// value: a String is mutable unless the job's file freezes its literals, a `#{` stays text, a CR stays a CR, and a Symbol
/// that is no bare identifier keeps the job on its Proc.
#[test]
fn keyword_defaults_are_written_as_the_same_ruby_values() {
    let mut app = ingest_app_from_tree(tree(&[
        ("db/schema.rb", SCHEMA),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n"),
        ("app/models/user.rb", "class User < ApplicationRecord\n  def self.later\n    BufJob.perform_later(1)\n    TplJob.perform_later(1)\n    CrlfJob.perform_later(1)\n    FrozenJob.perform_later(1)\n    EndnotesJob.perform_later(1)\n    ProseJob.perform_later(1)\n    SymJob.perform_later(1)\n  end\nend\n"),
        ("app/jobs/application_job.rb", "class ApplicationJob < ActiveJob::Base\nend\n"),
        ("app/jobs/buf_job.rb", "class BufJob < ApplicationJob\n  def perform(n, buf: +\"b\")\n    buf << \"x\"\n  end\nend\n"),
        ("app/jobs/tpl_job.rb", "class TplJob < ApplicationJob\n  def perform(n, tpl: '#{x}')\n    nil\n  end\nend\n"),
        ("app/jobs/sym_job.rb", "class SymJob < ApplicationJob\n  def perform(n, s: :\"9a\")\n    nil\n  end\nend\n"),
        ("app/jobs/frozen_job.rb", "=begin\nA job.\n=end\n# frozen_string_literal: true\n\nclass FrozenJob < ApplicationJob\n  def perform(n, tag: \"kept\")\n    nil\n  end\nend\n"),
        ("app/jobs/endnotes_job.rb", "=begin\n=endnotes\n# frozen_string_literal: true\n=end\n\nclass EndnotesJob < ApplicationJob\n  def perform(n, tag: \"loose\")\n    nil\n  end\nend\n"),
        ("app/jobs/prose_job.rb", "# TODO: enable frozen_string_literal: true after the migration\nclass ProseJob < ApplicationJob\n  def perform(n, tag: \"prose\")\n    nil\n  end\nend\n"),
        ("app/jobs/crlf_job.rb", "class CrlfJob < ApplicationJob\n  def perform(n, eol: \"\\r\\n\")\n    nil\n  end\nend\n"),
    ]))
    .expect("ingest default job app");
    roundhouse::session::analyze_and_lower_for(&mut app, roundhouse::build_target::BuildTarget::Ruby);
    let src = registry_source(&app.job_plans, false);
    assert!(src.contains(": +\"b\")"), "{src}");
    assert!(src.contains(": +\"\\#{x}\")"), "{src}");
    assert!(src.contains(": +\"\\r\\n\")"), "{src}");
    assert!(src.contains("0) : \"kept\")"), "{src}");
    assert!(src.contains("0) : +\"loose\")"), "{src}");
    assert!(src.contains("0) : +\"prose\")"), "{src}");
    let sym = plan(&app, "SymJob");
    assert!(sym.fallback.as_ref().is_some_and(|f| f.reason.contains("not a literal")), "{:?}", sym.fallback);
}
