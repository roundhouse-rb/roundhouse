//! The Ruby half of `support/delayed_job_app.rs`.

use roundhouse::project::BuildTarget;

use super::delayed_job_app::{LOCK, app, oracle, script};
use super::emit_and_run::empty_app;

#[test]
fn a_delayed_call_is_a_row_the_gem_s_worker_runs() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("delayed_job passed"), "{}", run.stdout);
}

/// The installed gem answers the expected lines, and its worker runs the expected rows.
#[test]
fn the_gem_answers_the_lines_and_runs_the_rows() {
    oracle(&["--check"]);
}

fn errors_of(call: &str) -> Vec<String> {
    app()
        .write("app/mailers/document_mailer.rb", "class DocumentMailer < ActionMailer::Base\n  def ready(name) = mail(to: \"a@example.com\", subject: name)\nend\n")
        .write("app/views/document_mailer/ready.text.erb", "ready\n")
        .write("app/models/hooked.rb", "class Hooked < ApplicationRecord\n  self.table_name = \"documents\"\n  def scrape = nil\n  def self.collect(count, mode) = nil\n  def enqueue(job) = job.queue = \"other\"\n  def self.queue_name = \"mine\"\nend\n")
        .write("app/models/report.rb", "class Report\n  def self.queue_name = \"mine\"\n  def self.run = nil\nend\n")
        .write("app/models/concerns/queued.rb", "module Queued\n  def queue_name = \"mine\"\nend\n")
        .write("app/models/mixed.rb", "class Mixed < ApplicationRecord\n  self.table_name = \"documents\"\n  include Queued\n  def scrape = nil\nend\n")
        .write("app/mailers/admin/letter.rb", "module Admin\n  class Letter < ActionMailer::Base\n    def ready = mail(to: \"a@example.com\", subject: \"a\")\n  end\nend\n")
        .write("app/views/admin/letter/ready.text.erb", "ready\n")
        .write("app/models/letter.rb", "class Letter\n  def self.ready = nil\nend\n")
        .write("app/models/caller.rb", &format!("class Caller\n  def self.call(record) = {call}\n  def self.run = call(Document.create!(name: \"a\"))\nend\n"))
        .emit(BuildTarget::Ruby)
        .1
}

#[test]
fn a_form_that_is_not_carried_is_reported() {
    // `::Letter` and `Letter` are the plain class, whatever `Admin` has.
    for call in ["record.delay.scrape", "::Letter.delay.ready", "Letter.delay.ready"] {
        assert!(errors_of(call).is_empty(), "{call}: {:#?}", errors_of(call));
    }
    let mut silent = Vec::new();
    for (call, why) in [
        ("record.delay.missing_message", "missing_message"),
        ("DocumentMailer.delay.ready(\"a\")", "a mailer's `delay`"),
        ("Admin::Letter.delay.ready", "a mailer's `delay`"),
        ("JSON.parse(\"{}\")[\"x\"].delay.tag(\"a\", 1, deep: 2)", "this form of `delay` is not modeled"),
        ("record.delay(attempts: 3).scrape", "delay"),
        ("record.delay.tag(\"a\", 1, deep: 2)", "delay"),
        ("record.delay.join(*[record, []])", "delay"),
        ("record.delay.tag(\"a\", Time.now, { deep: 1 })", "`delay` given Time is not modeled"),
        ("record.delay.join(record, [Date.new(2025, 1, 2)])", "`delay` given Array[Date] is not modeled"),
        ("Hooked.create!(name: \"a\").delay.scrape", "its own `enqueue`"),
        ("Hooked.delay.collect(1, :x)", "its own `queue_name`"),
        ("Delayed::Job.enqueue(record)", "`Delayed::Job`'s `enqueue`"),
        ("record.delay.scrape.payload_object", "`Delayed::Job`'s `payload_object`"),
        ("Report.delay.run", "its own `queue_name`"),
        ("Mixed.create!(name: \"a\").delay.scrape", "its own `queue_name`"),
        ("RunLog.new.delay.to_s", "`delay` on RunLog is not modeled"),
    ] {
        let errors = errors_of(call);
        if !errors.iter().any(|e| e.contains(why)) {
            silent.push(format!("{call}: {errors:#?}"));
        }
    }
    assert!(silent.is_empty(), "{}", silent.join("\n"));
}

/// An app's own `delay` is a method like another, and leaves the gem's to a class that has none.
#[test]
fn an_app_s_own_delay_is_left_alone() {
    let run = empty_app()
        .write("Gemfile.lock", LOCK)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", include_str!("../support/delayed_job/schema.rb"))
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/document.rb", "class Document < ApplicationRecord\n  def scrape = nil\n  def later = delay.scrape\n  def self.collect = nil\nend\n")
        .write("app/models/concerns/slow.rb", "module Slow\n  def delay = self\nend\n")
        .write("app/models/note.rb", "class Note < ApplicationRecord\n  self.table_name = \"documents\"\n  include Slow\n  def scrape = \"now\"\n  def later = delay.scrape\nend\n")
        .write("app/models/kettle.rb", "class Kettle\n  def delay(minutes = 1) = self\n  def boil = \"boiled\"\n  def self.both = [new.delay.boil, new.delay(2).boil, Document.delay.collect.persisted?]\nend\n")
        .run_ruby("got = Kettle.both + [Document.create!(name: \"a\").later.persisted?, Note.create!(name: \"b\").later, Delayed::Job.count]\nraise got.inspect unless got == [\"boiled\", \"boiled\", true, true, \"now\", 2]\n");
    run.assert_passes();
}

/// Not modelled, and so an error: a method of that name would run at once.
#[test]
fn handle_asynchronously_is_reported() {
    let errors = app()
        .write("app/models/page.rb", "class Page < ApplicationRecord\n  self.table_name = \"documents\"\n  def fetch = nil\n  handle_asynchronously :fetch\nend\n")
        .emit(BuildTarget::Ruby)
        .1;
    assert!(errors.iter().any(|e| e.contains("handle_asynchronously")), "{errors:#?}");
}

#[test]
fn a_computed_delay_jobs_is_reported() {
    let errors = app().write("config/initializers/zz.rb", "Delayed::Worker.delay_jobs = ->(job) { false }\n").emit(BuildTarget::Ruby).1;
    assert!(errors.iter().any(|e| e.contains("`delay_jobs` set to a value")), "{errors:#?}");
}

/// The app requires the gem itself, as `require: false` asks.
#[test]
fn a_gem_not_required_by_bundler_is_shipped() {
    let run = app()
        .write("Gemfile", "source \"https://rubygems.org\"\ngem \"delayed_job\", require: false\ngem \"delayed_job_active_record\", require: false\n")
        .run_ruby("job = Document.create!(name: \"a\").later\nraise job.inspect unless job.persisted?\n");
    run.assert_passes();
}

/// An owner of any class: the gem's queue row is one only where the app says so.
#[test]
fn an_owner_of_any_class_is_not_taken_for_a_job() {
    let errors = |call: &str| {
        app()
            // The shared app names the job in this one file.
            .write("app/models/enqueuer.rb", "class Enqueuer\nend\n")
            .write("app/models/slip.rb", "class Slip < ApplicationRecord\n  self.table_name = \"documents\"\n  belongs_to :owner, polymorphic: true, optional: true\nend\n")
            .write("app/models/caller.rb", &format!("class Caller\n  def self.call = {call}\nend\n"))
            .write("db/schema.rb", &include_str!("../support/delayed_job/schema.rb").replacen("create_table \"documents\", force: :cascade do |t|\n", "create_table \"documents\", force: :cascade do |t|\n    t.string \"owner_type\"\n    t.bigint \"owner_id\"\n", 1))
            .emit(BuildTarget::Ruby)
            .1
    };
    let found = errors("Slip.first&.owner&.name");
    assert!(found.is_empty(), "{found:#?}");
    let found = errors("[Delayed::Job.first, Slip.first&.owner&.name]");
    assert!(found.iter().any(|e| e.contains("`Delayed::Job`'s `name`")), "{found:#?}");
}
