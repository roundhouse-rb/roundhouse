//! ActionMailer's interceptors and observers (`ingest::mail_hooks`, `runtime/ruby/action_mailer_hooks.rb`; #2642). A
//! registration that did nothing sent a staging mail to its real address.

use super::action_mailer_smtp_app::{read_session, start_sink};
use super::emit_and_run::{Overlay, empty_app, real_blog};
use super::mail_hooks_app::{RAILS_COMMANDS, RAILS_LINES, RAILS_MESSAGE, SCRIPT, app};
use roundhouse::project::BuildTarget;

#[test]
fn a_mail_goes_where_the_interceptor_sends_it() {
    let dir = super::scratch::dir("roundhouse-hooks-sink");
    let (port, out, mut sink) = start_sink(&dir);
    let port = port.to_string();
    let run = app().run_ruby_env(SCRIPT, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", &port), ("MAIL_HOOKS", "1")]);
    // Not waited on unbounded: a run that sent nothing leaves the sink accepting.
    for _ in 0..100 {
        if sink.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = sink.kill();
    run.assert_passes();
    assert!(run.stdout.contains(RAILS_LINES), "{}", run.stdout);
    let (commands, message) = read_session(&out);
    assert_eq!(commands, RAILS_COMMANDS);
    assert_eq!(message, RAILS_MESSAGE);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Each hook prints its name, so a run lists them in the order Mail calls them.
fn hook(name: &str) -> String {
    format!(
        "class {name}\n  def self.delivering_email(message)\n    puts \"{name} #{{message.to.inspect}}\"\n  end\n\n  def self.delivered_email(message)\n    puts \"after {name}\"\n  end\nend\n"
    )
}

fn hooked(names: &[&str]) -> Overlay {
    let mut app = empty_app()
        .write("config/application.rb", "require \"rails/all\"\nmodule Demo\n  class Application < Rails::Application\n    config.load_defaults 8.1\n  end\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write("config/environments/test.rb", "Rails.application.configure do\n  config.action_mailer.delivery_method = :test\nend\n")
        .write("app/mailers/application_mailer.rb", "class ApplicationMailer < ActionMailer::Base\n  default from: \"bot@blog.example\"\nend\n")
        .write("app/mailers/note_mailer.rb", "class NoteMailer < ApplicationMailer\n  def hi\n    mail(to: \"ann@blog.example\", subject: \"S\", body: \"B\")\n  end\nend\n");
    for name in names {
        app = app.write(&format!("app/interceptors/{}.rb", name.to_lowercase()), &hook(name));
    }
    app
}

const SEND: &str = "NoteMailer.hi.deliver_now\n";

fn called(app: Overlay) -> String {
    let run = app.run_ruby(SEND);
    run.assert_passes();
    run.stdout.lines().filter_map(|l| l.strip_suffix(" [\"ann@blog.example\"]").or_else(|| l.strip_prefix("after "))).collect::<Vec<_>>().join(" ")
}

/// Every spelling Rails takes, in the order it registers them: the configured list as ActionMailer::Base loads, each
/// initializer statement and `on_load` in place, `to_prepare` after the initializers.
#[test]
fn each_way_to_register_runs_in_rails_order() {
    let app = hooked(&["First", "Second", "Third", "Fourth", "Fifth", "Sixth", "Seventh", "Listed", "Gone"])
        .edit("config/environments/test.rb", "= :test\n", "= :test\n  config.action_mailer.interceptors = %w[Listed]\n  config.action_mailer.observers = [:listed] if Rails.env.test?\n")
        .write(
            "config/initializers/mail.rb",
            "ActionMailer::Base.register_interceptor(First)\n\
             ActionMailer::Base.register_interceptor(Gone) if Rails.env.staging?\n\
             unless Rails.env.production?\n  ActionMailer::Base.register_interceptor(\"second\")\nend\n\
             Rails.application.config.to_prepare do\n  ActionMailer::Base.register_interceptor(Sixth)\nend\n\
             ActiveSupport.on_load(:action_mailer) { register_interceptor Third }\n\
             Rails.application.configure do\n  ActionMailer::Base.register_interceptors(Fourth, [\"Gone\", :first])\nend\n\
             if Rails.env.test?\n  ActiveSupport.on_load(:action_mailer) { register_observer First }\nend\n\
             Mail.register_interceptor(Fifth)\n\
             ActionMailer::Base.unregister_interceptor(Gone)\n",
        )
        .edit("app/mailers/application_mailer.rb", "end\n", "  register_interceptor Seventh\nend\n");
    assert_eq!(called(app), "Listed First Second Third Fourth Fifth Sixth Seventh Listed First");
}

#[test]
fn an_after_initialize_block_and_an_engine_register_too() {
    let run = hooked(&["First"])
        .write("config/initializers/mail.rb", "Rails.application.config.after_initialize do\n  ActionMailer::Base.register_interceptor(First)\nend\n")
        .run_ruby(&format!("AppInitializers.run(false)\n{SEND}"));
    run.assert_passes();
    assert!(run.stdout.contains("First [\"ann@blog.example\"]"), "{}", run.stdout);

    let lock = std::fs::read_to_string(roundhouse::fixtures::real_blog().join("Gemfile.lock"))
        .expect("the fixture's lock")
        .replacen("DEPENDENCIES\n", "DEPENDENCIES\n  telemetry!\n", 1);
    let run = real_blog()
        .write("Gemfile.lock", &format!("PATH\n  remote: engines/telemetry\n  specs:\n    telemetry (0.1.0)\n\n{lock}"))
        .write(
            "engines/telemetry/lib/telemetry/engine.rb",
            "module Telemetry\n  class Engine < ::Rails::Engine\n    initializer \"telemetry.mail\" do\n      ActionMailer::Base.register_observer(Telemetry::Probe)\n    end\n  end\nend\n",
        )
        .write("engines/telemetry/app/models/telemetry/probe.rb", "module Telemetry\n  class Probe\n    def self.delivered_email(message)\n      puts \"heard #{message.subject}\"\n    end\n  end\nend\n")
        .write("app/mailers/note_mailer.rb", "class NoteMailer < ApplicationMailer\n  def hi\n    mail(to: \"ann@blog.example\", subject: \"S\", body: \"B\")\n  end\nend\n")
        .run_ruby(SEND);
    run.assert_passes();
    assert!(run.stdout.contains("heard S"), "{}", run.stdout);
}

/// The hook's class may be written beside its registration, and a method may register one.
#[test]
fn a_class_of_the_initializer_and_a_method_s_registration_run() {
    let app = hooked(&["First"])
        .write("config/initializers/mail.rb", &format!("{}ActionMailer::Base.register_interceptor(Inline)\n", hook("Inline")))
        .write("app/services/setup.rb", "class Setup\n  def self.run\n    ActionMailer::Base.register_interceptor(First)\n  end\nend\n");
    let run = app.run_ruby(&format!("Setup.run\n{SEND}"));
    run.assert_passes();
    assert!(run.stdout.contains("Inline [\"ann@blog.example\"]\nFirst [\"ann@blog.example\"]\n"), "{}", run.stdout);
}

/// A hook's own error reaches the mailer's `rescue_from`, a class may inherit its hook, and `deliver_now!` needs none
/// registered to deliver past `perform_deliveries`, as in Rails.
#[test]
fn a_raising_hook_is_rescued_and_deliver_now_bang_delivers() {
    let run = hooked(&["First"])
        .write("app/interceptors/common.rb", "class Common\n  def self.delivering_email(message)\n    message.to << \"more@blog.example\"\n    raise \"no: #{message.to.last}\"\n  end\nend\n")
        .write("app/interceptors/refuse.rb", "class Refuse < Common\nend\n")
        .write("config/initializers/mail.rb", "ActionMailer::Base.register_interceptor(Refuse)\n")
        .edit("app/mailers/application_mailer.rb", "end\n", "  rescue_from(RuntimeError) { |e| puts \"rescued #{e.message}\" }\nend\n")
        .run_ruby(SEND);
    run.assert_passes();
    assert!(run.stdout.contains("rescued no: more@blog.example"), "{}", run.stdout);

    let run = hooked(&[])
        .edit("config/environments/test.rb", "= :test\n", "= :test\n  config.action_mailer.perform_deliveries = false\n")
        .write("app/services/sender.rb", "class Sender\n  def self.run\n    NoteMailer.hi.deliver_now\n    NoteMailer.hi.deliver_now!\n  end\nend\n")
        .run_ruby("Sender.run\nputs \"sent #{ActionMailer::Base.deliveries.size}\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("sent 1"), "{}", run.stdout);
}

/// What names no class of the app, or is written where nothing reads it, is an error: never a hook that silently does nothing.
#[test]
fn a_registration_that_would_not_run_is_an_error() {
    let not_read = "this registration is not read";
    let by_name = "only a class named in the source is carried";
    let initializers = [
        ("ActionMailer::Base.register_interceptor(First.new)\n", by_name),
        ("hook = First\nActionMailer::Base.register_interceptor(hook)\n", by_name),
        ("[First].each { |hook| ActionMailer::Base.register_interceptor(hook) }\n", by_name),
        ("ActionMailer::Base.register_observer(Roadie::Hook)\n", "`Roadie::Hook` is not a class the app defines"),
        ("ActionMailer::Base.register_interceptor(\"Missing\")\n", "`Missing` is not a class the app defines"),
        ("base = ActionMailer::Base\nbase.register_interceptor(First)\n", not_read),
        ("ActionMailer::Base.send(:register_interceptor, First)\n", not_read),
        ("ActiveSupport.on_load(:action_mailer) { |base| base.register_interceptor(First) }\n", not_read),
        ("ActionMailer::Base.smtp_settings = {}\nRails.application.config.action_mailer.interceptors = %w[First]\n", "Rails ignores this assignment"),
    ];
    let mut missed = Vec::new();
    for (source, want) in initializers {
        let (_, errors) = hooked(&["First"]).write("config/initializers/mail.rb", source).emit(BuildTarget::Ruby);
        if !errors.iter().any(|e| e.contains(want)) {
            missed.push(format!("{source}{errors:#?}"));
        }
    }
    let list = "only an assignment of a list of class names is carried";
    let settings = [
        ("config.action_mailer.interceptors ||= %w[First]", list),
        ("config.action_mailer[:interceptors] = %w[First]", list),
        ("config.action_mailer.observers = ENV[\"HOOKS\"].to_s.split(\",\")", by_name),
        ("config.after_initialize { ActionMailer::Base.register_interceptor(First) }", not_read),
    ];
    for (setting, want) in settings {
        let (_, errors) = hooked(&["First"]).edit("config/environments/test.rb", "= :test\n", &format!("= :test\n  {setting}\n")).emit(BuildTarget::Ruby);
        if !errors.iter().any(|e| e.contains(want)) {
            missed.push(format!("{setting}\n{errors:#?}"));
        }
    }
    assert!(missed.is_empty(), "{}", missed.join("\n"));
}

#[test]
fn a_target_with_no_mailer_runtime_reports_each_registration() {
    for target in [BuildTarget::Rust, BuildTarget::Go, BuildTarget::Typescript, BuildTarget::Python] {
        for line in ["ActionMailer::Base.register_interceptor(First)\n", "Rails.application.config.action_mailer.observers = %w[First]\n"] {
            let (_, errors) = hooked(&["First"]).write("config/initializers/mail.rb", line).emit(target);
            assert!(errors.iter().any(|e| e.contains("only the Ruby targets run a mail's interceptors and observers")), "{target:?} {line}: {errors:#?}");
        }
    }
}

/// An app that registers none has none of it, whatever it mails.
#[test]
fn an_app_without_one_carries_none_of_it() {
    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        let (emitted, errors) = hooked(&[]).emit(target);
        assert!(errors.is_empty(), "{errors:#?}");
        assert!(!emitted.join("runtime/action_mailer_hooks.rb").exists());
        let mailer = std::fs::read_to_string(emitted.join("runtime/action_mailer.rb")).unwrap();
        assert!(!mailer.contains("hooks") && !mailer.contains("__set_headers"), "{target:?}");
    }
}
