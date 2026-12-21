use super::action_mailer_smtp_app::{RAILS_COMMANDS, RAILS_MESSAGE, SCRIPT, app, read_session, start_sink};

#[test]
fn an_smtp_delivery_sends_what_rails_sends() {
    let dir = super::scratch::dir("roundhouse-smtp-sink");
    let (port, out, mut sink) = start_sink(&dir);
    let port = port.to_string();
    let run = app().run_ruby_env(SCRIPT, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", &port)]);
    // Not waited on unbounded: a run that sent nothing leaves the sink accepting.
    for _ in 0..100 {
        if sink.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = sink.kill();
    run.assert_passes();
    let (commands, message) = read_session(&out);
    assert_eq!(commands, RAILS_COMMANDS);
    assert_eq!(message, RAILS_MESSAGE);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_delivery_writes_what_mail_writes() {
    let run = super::action_mailer_smtp_app::file_app()
        .run_ruby_env(super::action_mailer_smtp_app::FILE_SCRIPT, &[("RAILS_ENV", "production")]);
    run.assert_passes();
    let (files, message) = run.stdout.split_once('\n').expect("the files, then the message");
    assert_eq!(files, "ann@blog.example,audit@blog.example,cc@blog.example");
    let message: String =
        message.split_inclusive("\r\n").filter(|l| !l.starts_with("Date: ") && !l.starts_with("Message-ID: ")).collect();
    // Not the sink's text with a blank line: SMTP's DATA ends the message with a CRLF of its own, which the file has not.
    assert_eq!(message, format!("{RAILS_MESSAGE}\r\n"));
}

#[test]
fn an_assigned_smtp_settings_hash_takes_mail_s_defaults_for_what_it_leaves_out() {
    let dir = super::scratch::dir("roundhouse-smtp-sink");
    let (port, out, mut sink) = start_sink(&dir);
    let port = port.to_string();
    let run = app()
        .edit("config/environments/production.rb", ", domain: \"blog.example\" }", " }")
        .run_ruby_env(SCRIPT, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", &port)]);
    for _ in 0..100 {
        if sink.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = sink.kill();
    run.assert_passes();
    let (commands, _) = read_session(&out);
    // Mail's `SMTP::DEFAULTS` domain, as Rails says EHLO with it.
    assert_eq!(commands[0], "EHLO localhost.localdomain");
    assert_eq!(commands[1..], RAILS_COMMANDS[1..]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_smtp_settings_hash_reading_the_configure_block_s_locals_sends_with_them() {
    let dir = super::scratch::dir("roundhouse-smtp-sink");
    let (port, out, mut sink) = start_sink(&dir);
    let port = port.to_string();
    let run = app()
        .edit(
            "config/environments/production.rb",
            "  config.action_mailer.smtp_settings = { address: \"127.0.0.1\", port: Integer(ENV.fetch(\"SMTP_SINK_PORT\"))",
            "  sink_host = \"127.0.0.1\"\n  sink = { host: sink_host, port: Integer(ENV.fetch(\"SMTP_SINK_PORT\")) }\n  config.action_mailer.smtp_settings = { address: sink[:host], port: sink[:port]",
        )
        .run_ruby_env(SCRIPT, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", &port)]);
    for _ in 0..100 {
        if sink.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = sink.kill();
    run.assert_passes();
    assert_eq!(read_session(&out).0, RAILS_COMMANDS);
    let _ = std::fs::remove_dir_all(&dir);
}

const COLLECTS: &str = "NoticeMailer.notice(\"ann@blog.example\").deliver_now\nraise \"not collected\" unless ActionMailer::Base.deliveries.size == 1\nputs \"collected\"\n";

#[test]
fn an_environment_of_the_app_s_own_names_its_delivery() {
    let run = app()
        .write("config/environments/staging.rb", "Rails.application.configure do\n  config.action_mailer.delivery_method = :test\nend\n")
        .run_ruby_env(COLLECTS, &[("RAILS_ENV", "staging")]);
    run.assert_passes();
    assert!(run.stdout.contains("collected"), "{}", run.stdout);
}

#[test]
fn an_initializer_s_delivery_method_wins_over_the_environment_s() {
    let run = app()
        .write("config/initializers/mail_delivery.rb", "Rails.application.config.action_mailer.delivery_method = :test\n")
        .run_ruby_env(COLLECTS, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", "1")]);
    run.assert_passes();
    assert!(run.stdout.contains("collected"), "{}", run.stdout);
}

#[test]
fn a_file_delivery_writes_each_listed_mailbox_and_encodes_header_line_breaks_as_mail_does() {
    let run = super::action_mailer_smtp_app::file_app()
        .write(
            "app/mailers/edge_mailer.rb",
            "class EdgeMailer < ApplicationMailer\n  default from: \"\\\"Zoé \\\\\\\"Q\\\\\\\" Lee\\\" <bot@blog.example>\"\n\n  def edge\n    headers[\"X-Priority\"] = \"1\\r\\nX-Evil: 2\"\n    headers(\"Bcc\" => \"audit@blog.example\")\n    mail(to: \"Alice <a@blog.example>, \\\"Bob, Jr\\\" <b@blog.example>\", reply_to: \"ok@blog.example\\r\\nX-Injected: yes\", subject: \"ok\\r\\nX-Injected: yes\", body: \"x\")\n  end\nend\n",
        )
        .run_ruby_env(
            "require \"fileutils\"\nFileUtils.rm_rf(\"tmp/mails\")\nEdgeMailer.edge.deliver_now\nprint Dir.children(\"tmp/mails\").sort.join(\",\") + \"\\n\" + File.read(\"tmp/mails/b@blog.example\")\n",
            &[("RAILS_ENV", "production")],
        );
    run.assert_passes();
    let (files, message) = run.stdout.split_once('\n').expect("the files, then the message");
    assert_eq!(files, "a@blog.example,audit@blog.example,b@blog.example");
    let message: String =
        message.split_inclusive("\r\n").filter(|l| !l.starts_with("Date: ") && !l.starts_with("Message-ID: ")).collect();
    // What Rails 8.1.4.1 (Mail 2.9.1) writes for the same mailer.
    assert_eq!(
        message,
        "From: =?UTF-8?B?Wm/DqSAiUSIgTGVl?= <bot@blog.example>\r\nReply-To: ok@blog.example=0D=0AX-Injected: yes\r\nTo: Alice <a@blog.example>, \r\n \"Bob, Jr\" <b@blog.example>\r\nSubject: ok=0D=0AX-Injected: yes\r\nMIME-Version: 1.0\r\nContent-Type: text/plain;\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\nX-Priority: 1=0D=0AX-Evil: 2\r\n\r\nx\r\n\r\n"
    );
}

#[test]
fn an_initializer_s_action_mailer_base_smtp_settings_is_what_the_delivery_sends_with() {
    let dir = super::scratch::dir("roundhouse-smtp-sink");
    let (port, out, mut sink) = start_sink(&dir);
    let port = port.to_string();
    let run = super::action_mailer_smtp_app::initializer_app()
        .run_ruby_env(SCRIPT, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", &port)]);
    for _ in 0..100 {
        if sink.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = sink.kill();
    run.assert_passes();
    let (commands, message) = read_session(&out);
    // Rails' EHLO names the initializer's domain: the initializer runs after the environment's config.
    assert_eq!(commands[0], "EHLO init.example");
    assert_eq!(commands[1..], RAILS_COMMANDS[1..]);
    assert_eq!(message, RAILS_MESSAGE);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_initializer_s_action_mailer_base_delivery_method_collects() {
    let run = app()
        .write("config/initializers/email.rb", "ActionMailer::Base.delivery_method = :test\n")
        .run_ruby_env(COLLECTS, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", "1")]);
    run.assert_passes();
    assert!(run.stdout.contains("collected"), "{}", run.stdout);
}

#[test]
fn a_configure_block_s_settings_local_keeps_the_keys_it_adds_under_a_condition() {
    let dir = super::scratch::dir("roundhouse-smtp-sink");
    let (port, out, mut sink) = start_sink(&dir);
    let port = port.to_string();
    let run = super::action_mailer_smtp_app::configure_block_app()
        .run_ruby_env(SCRIPT, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", &port), ("SMTP_DOMAIN", "1")]);
    for _ in 0..100 {
        if sink.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = sink.kill();
    run.assert_passes();
    let (commands, message) = read_session(&out);
    assert_eq!(commands[0], "EHLO chat.example");
    assert_eq!(commands[1..], RAILS_COMMANDS[1..]);
    assert_eq!(message, RAILS_MESSAGE);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_delivery_method_assigned_under_a_condition_answers_where_it_holds() {
    let run = super::action_mailer_smtp_app::configure_block_app()
        .run_ruby_env(COLLECTS, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", "1"), ("COLLECT", "1")]);
    run.assert_passes();
    assert!(run.stdout.contains("collected"), "{}", run.stdout);
}

#[test]
fn a_condition_reading_a_local_of_the_configure_block_sees_its_write() {
    let run = app()
        .edit(
            "config/environments/production.rb",
            "  config.action_mailer.delivery_method = :smtp\n",
            "  config.action_mailer.delivery_method = :smtp\n  collect = ENV[\"COLLECT\"] == \"1\"\n  config.action_mailer.delivery_method = :test if collect\n",
        )
        .run_ruby_env(COLLECTS, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", "1"), ("COLLECT", "1")]);
    run.assert_passes();
    assert!(run.stdout.contains("collected"), "{}", run.stdout);
}

#[test]
fn a_value_reads_the_local_its_condition_wrote() {
    let run = app()
        .edit(
            "config/environments/production.rb",
            "  config.action_mailer.delivery_method = :smtp\n",
            "  config.action_mailer.delivery_method = :smtp\n  delivery = :smtp\n  if (delivery = ENV[\"MAIL_DELIVERY\"]&.to_sym)\n    config.action_mailer.delivery_method = delivery\n  end\n",
        )
        .run_ruby_env(COLLECTS, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", "1"), ("MAIL_DELIVERY", "test")]);
    run.assert_passes();
    assert!(run.stdout.contains("collected"), "{}", run.stdout);
}

#[test]
fn a_configure_block_runs_as_written_for_the_setting_it_assigns() {
    // Each answers `:test` in Ruby: through an intermediate local, after a change made under the condition, and from
    // a condition whose branch only configures another setting.
    for shape in [
        "  delivery = :smtp\n  if (delivery = :test)\n    chosen = delivery\n    config.action_mailer.delivery_method = chosen\n  end\n",
        "  if (delivery = :sendmail)\n    delivery = :test\n    config.action_mailer.delivery_method = delivery\n  end\n",
        "  if (delivery = :test)\n    config.action_mailer.perform_deliveries = true\n  end\n  config.action_mailer.delivery_method = delivery\n",
    ] {
        let run = app()
            .edit(
                "config/environments/production.rb",
                "  config.action_mailer.delivery_method = :smtp\n",
                &format!("  config.action_mailer.delivery_method = :smtp\n{shape}"),
            )
            .run_ruby_env(COLLECTS, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", "1")]);
        run.assert_passes();
        assert!(run.stdout.contains("collected"), "{shape}\n{}", run.stdout);
    }
}

#[test]
fn a_configure_block_does_not_see_a_sibling_block_s_locals() {
    // Each configure block is a block of its own: `delivery` of the first is not defined in the second.
    let run = app()
        .edit(
            "config/environments/production.rb",
            "  config.action_mailer.delivery_method = :smtp\n",
            "end\n\nRails.application.configure do\n  delivery = :smtp\nend\n\nRails.application.configure do\n  config.action_mailer.delivery_method = defined?(delivery) ? delivery : :test\n",
        )
        .run_ruby_env(COLLECTS, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", "1")]);
    run.assert_passes();
    assert!(run.stdout.contains("collected"), "{}", run.stdout);
}

#[test]
fn each_config_file_keeps_its_own_locals_and_a_body_reads_the_setting_it_builds() {
    // `defined?(delivery)` in production.rb does not see application.rb's local, as Rails loads each file in a scope
    // of its own; a read of the setting being built answers what was assigned so far.
    let run = app()
        .edit(
            "config/application.rb",
            "    config.load_defaults 8.1\n",
            "    config.load_defaults 8.1\n    delivery = :smtp\n    config.action_mailer.delivery_method = delivery\n",
        )
        .edit(
            "config/environments/production.rb",
            "  config.action_mailer.delivery_method = :smtp\n",
            "  unless defined?(delivery)\n    delivery = :test\n  end\n  config.action_mailer.delivery_method = delivery\n  chosen = Rails.application.config.action_mailer.delivery_method\n  again = Rails.configuration.action_mailer.delivery_method\n  config.action_mailer.delivery_method = chosen == again ? chosen : :smtp\n",
        )
        .run_ruby_env(COLLECTS, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", "1")]);
    run.assert_passes();
    assert!(run.stdout.contains("collected"), "{}", run.stdout);
}

#[test]
fn a_file_delivery_writes_message_id_fields_and_a_quoted_angle_as_mail_does() {
    let run = super::action_mailer_smtp_app::file_app()
        .write(
            "app/mailers/ref_mailer.rb",
            "class RefMailer < ApplicationMailer\n  default from: \"bot@blog.example\"\n\n  def reply\n    headers[\"References\"] = [\"<a1@blog.example>\", \"b2@blog.example\"]\n    headers[\"In-Reply-To\"] = \"c3@blog.example (parent)\"\n    mail(to: \"\\\"Ann <boss>\\\" <ann@blog.example>\", subject: \"s\", body: \"x\")\n  end\nend\n",
        )
        .run_ruby_env(
            "require \"fileutils\"\nFileUtils.rm_rf(\"tmp/mails\")\nRefMailer.reply.deliver_now\nprint Dir.children(\"tmp/mails\").sort.join(\",\") + \"\\n\" + File.read(\"tmp/mails/ann@blog.example\")\n",
            &[("RAILS_ENV", "production")],
        );
    run.assert_passes();
    let (files, message) = run.stdout.split_once('\n').expect("the files, then the message");
    // The envelope's address is the one outside the quoted name.
    assert_eq!(files, "ann@blog.example");
    let message: String =
        message.split_inclusive("\r\n").filter(|l| !l.starts_with("Date: ") && !l.starts_with("Message-ID: ")).collect();
    // What Rails 8.1.4.1 (Mail 2.9.1) writes for the same mailer.
    assert_eq!(
        message,
        "From: bot@blog.example\r\nTo: \"Ann <boss>\" <ann@blog.example>\r\nIn-Reply-To: <c3@blog.example>\r\nReferences: <a1@blog.example>\r\n <b2@blog.example>\r\nSubject: s\r\nMIME-Version: 1.0\r\nContent-Type: text/plain;\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\nx\r\n\r\n"
    );
}

#[test]
fn an_initializer_conditioned_on_a_mailer_setting_runs_at_boot() {
    // Rails reads the environment's `:smtp` in the condition, then the initializer's write wins: the mail is collected.
    let run = app()
        .write(
            "config/initializers/email.rb",
            "if ActionMailer::Base.delivery_method == :smtp && ::Rails.env.production?\n  ActionMailer::Base.delivery_method = :test\nend\n",
        )
        .run_ruby_env(COLLECTS, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", "1")]);
    run.assert_passes();
    assert!(run.stdout.contains("collected"), "{}", run.stdout);
}

#[test]
fn a_message_id_list_through_headers_folds_and_a_quoted_bare_id_stays_as_written() {
    let run = super::action_mailer_smtp_app::file_app()
        .write(
            "app/mailers/ref_mailer.rb",
            "class RefMailer < ApplicationMailer\n  default from: \"bot@blog.example\"\n\n  def reply\n    headers(\"References\" => [\"<a1@blog.example>\", \"b2@blog.example\"])\n    headers[\"In-Reply-To\"] = \"\\\"a b\\\"@blog.example\"\n    mail(to: \"ann@blog.example\", subject: \"s\", body: \"x\")\n  end\nend\n",
        )
        .run_ruby_env(
            "require \"fileutils\"\nFileUtils.rm_rf(\"tmp/mails\")\nRefMailer.reply.deliver_now\nprint File.read(\"tmp/mails/ann@blog.example\")\n",
            &[("RAILS_ENV", "production")],
        );
    run.assert_passes();
    let message: String =
        run.stdout.split_inclusive("\r\n").filter(|l| !l.starts_with("Date: ") && !l.starts_with("Message-ID: ")).collect();
    // What Rails 8.1.4.1 (Mail 2.9.1) writes for the same mailer: Mail does not read `"a b"@x` as an id.
    assert_eq!(
        message,
        "From: bot@blog.example\r\nTo: ann@blog.example\r\nIn-Reply-To: \"a b\"@blog.example\r\nReferences: <a1@blog.example>\r\n <b2@blog.example>\r\nSubject: s\r\nMIME-Version: 1.0\r\nContent-Type: text/plain;\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\nx\r\n\r\n"
    );
}

#[test]
fn quotes_inside_a_comment_leave_the_id_bracketed() {
    let run = super::action_mailer_smtp_app::file_app()
        .write(
            "app/mailers/ref_mailer.rb",
            "class RefMailer < ApplicationMailer\n  default from: \"bot@blog.example\"\n\n  def reply\n    headers[\"In-Reply-To\"] = 'c3@blog.example (\"parent\")'\n    mail(to: \"ann@blog.example\", subject: \"s\", body: \"x\")\n  end\nend\n",
        )
        .run_ruby_env(
            "require \"fileutils\"\nFileUtils.rm_rf(\"tmp/mails\")\nRefMailer.reply.deliver_now\nprint File.read(\"tmp/mails/ann@blog.example\")\n",
            &[("RAILS_ENV", "production")],
        );
    run.assert_passes();
    // Mail 2.9.1 drops the comment and brackets the id.
    assert!(run.stdout.contains("In-Reply-To: <c3@blog.example>\r\n"), "{}", run.stdout);
}

/// `mail(delivery_method_options:)` goes over the class's settings for that mail, as Rails' `wrap_delivery_behavior!`
/// merges them: the environment's port is a dead one, the mail's own reaches the sink, and the domain stays the class's.
#[test]
fn a_mail_s_own_delivery_options_go_over_the_class_settings() {
    let dir = super::scratch::dir("roundhouse-smtp-sink-options");
    let (port, out, mut sink) = start_sink(&dir);
    let port = port.to_string();
    let run = app()
        .edit("app/mailers/notice_mailer.rb", "body: \"Bonjour\\nle monde\")", "body: \"Bonjour\\nle monde\", delivery_method_options: { port: Integer(ENV.fetch(\"SMTP_SINK_PORT\")) })")
        .edit("config/environments/production.rb", "port: Integer(ENV.fetch(\"SMTP_SINK_PORT\"))", "port: 1")
        .run_ruby_env(SCRIPT, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", &port)]);
    for _ in 0..100 {
        if sink.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = sink.kill();
    run.assert_passes();
    let (commands, message) = read_session(&out);
    assert_eq!(commands, RAILS_COMMANDS);
    assert_eq!(message, RAILS_MESSAGE);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A mail's own `delivery_method: :file` writes it where the environment collects, and a mailer's
/// `self.perform_deliveries = false` turns delivery off for every mailer, as Rails' `cattr_accessor` does
/// (ActionMailer 8.1.4.1 answers 0 deliveries for both mails).
#[test]
fn a_mail_s_own_delivery_method_and_an_instance_perform_deliveries() {
    let run = super::emit_and_run::real_blog()
        .write(
            "app/mailers/file_mailer.rb",
            "class FileMailer < ApplicationMailer\n  def note\n    mail(from: \"bot@blog.example\", to: \"filed@blog.example\", subject: \"s\", body: \"x\", delivery_method: :file)\n  end\n\n  def located\n    options = { location: \"tmp/custom\" }\n    built = mail(from: \"bot@blog.example\", to: \"located@blog.example\", subject: \"s\", body: \"x\", delivery_method: :file, delivery_method_options: options)\n    options[:location] = \"tmp/elsewhere\"\n    built\n  end\nend\n",
        )
        .write(
            "app/mailers/quiet_mailer.rb",
            "class QuietMailer < ApplicationMailer\n  before_action :quiet\n\n  def note\n    mail(from: \"bot@blog.example\", to: \"quiet@blog.example\", subject: \"s\", body: \"x\")\n  end\n\n  private\n\n  def quiet\n    self.perform_deliveries = false\n  end\nend\n",
        )
        .run_ruby_env(
            "require \"fileutils\"\nFileUtils.rm_rf(\"tmp/mails\")\nFileMailer.note.deliver_now\nputs \"filed #{File.exist?(\"tmp/mails/filed@blog.example\")} #{ActionMailer::Base.deliveries.size}\"\nFileUtils.rm_rf(\"tmp/custom\")\nFileMailer.located.deliver_now\nputs \"located #{File.exist?(\"tmp/custom/located@blog.example\")} #{File.exist?(\"tmp/elsewhere\")}\"\nQuietMailer.note.deliver_now\nFileMailer.note.deliver_now\nputs \"quiet #{ActionMailer::Base.deliveries.size} #{ActionMailer::Base.perform_deliveries}\"\n",
            &[("RAILS_ENV", "test")],
        );
    run.assert_passes();
    assert!(run.stdout.contains("filed true 0"), "{}", run.stdout);
    assert!(run.stdout.contains("quiet 0 false"), "{}", run.stdout);
    assert!(run.stdout.contains("located true false"), "{}", run.stdout);
}

/// [`delivery_class_app`](super::action_mailer_smtp_app::delivery_class_app): a concern chooses the app's delivery
/// class and changes the settings in place, as Rails does.
#[test]
fn a_concern_chooses_the_app_s_delivery_class_and_changes_the_settings_in_place() {
    let run = super::action_mailer_smtp_app::delivery_class_app().run_ruby_env("MailProbe.run\n", &[("RAILS_ENV", "test")]);
    run.assert_passes();
    for line in super::action_mailer_smtp_app::DELIVERY_CLASS_LINES {
        assert!(run.stdout.contains(&format!("{line}\n")), "{line}\n{}", run.stdout);
    }
}


/// A nil choice reads the mail's delivery, as Mail's `delivery_method(nil, …)` does, so the mail goes out by the
/// configured `:file` method; an app's own `delivery_method` on another receiver is its own method, left as written.
#[test]
fn a_nil_delivery_choice_reads_the_mail_s_delivery_and_another_receiver_keeps_its_method() {
    let run = super::action_mailer_smtp_app::delivery_class_app()
        .edit(
            "app/mailers/concerns/deliverable.rb",
            "      klass = params[:via] == \"event\" ? DeliveryMethods::Event : DeliveryMethods::Api\n      message.delivery_method(klass, { tag: params[:via] })\n",
            "      message.delivery_method(params[:via] == \"api\" ? DeliveryMethods::Api : nil, { tag: params[:via] })\n      Router.new.delivery_method(DeliveryMethods::Event)\n",
        )
        .edit(
            "app/mailers/note_mailer.rb",
            "  def skipped\n    nil\n  end\n",
            "  def skipped\n    nil\n  end\n\n  def rerouted\n    m = mail(from: \"from@example.com\", to: \"d@example.com\", subject: \"Rerouted\", body: \"w\")\n    m = Router.new\n    m.delivery_method(DeliveryMethods::Api)\n  end\n\n  def aliased\n    m = mail(from: \"from@example.com\", to: \"c@example.com\", subject: \"Aliased\", body: \"z\")\n    held = m\n    held.delivery_method(DeliveryMethods::Event, { tag: \"aliased\" })\n  end\n\n  def direct\n    mail(from: \"from@example.com\", to: \"b@example.com\", subject: \"Direct\", body: \"y\").delivery_method(DeliveryMethods::Event, { tag: \"direct\" })\n  end\n",
        )
        .write("app/models/router.rb", "class Router\n  def delivery_method(kind)\n    puts \"router #{kind.name}\"\n  end\nend\n")
        .write(
            "app/models/mail_probe.rb",
            "require \"fileutils\"\n\nclass MailProbe\n  def self.run\n    ActionMailer::Base.delivery_method = :file\n    FileUtils.rm_rf(\"tmp/mails\")\n    NoteMailer.with(via: \"none\", loud: true).note.deliver_now\n    puts \"filed #{File.exist?(\"tmp/mails/a@example.com\")}\"\n    NoteMailer.with(via: \"api\", loud: true).note.deliver_now\n    NoteMailer.with(loud: true).direct.deliver_now\n    NoteMailer.with(loud: true).aliased.deliver_now\n    NoteMailer.with(loud: true).rerouted.deliver_now\n  end\nend\n",
        )
        .run_ruby_env("MailProbe.run\n", &[("RAILS_ENV", "test")]);
    run.assert_passes();
    for line in ["router DeliveryMethods::Event", "filed true", "api a@example.com Hi api api true from@example.com", "event b@example.com direct y", "event c@example.com aliased z", "router DeliveryMethods::Api"] {
        assert!(run.stdout.contains(&format!("{line}\n")), "{line}\n{}", run.stdout);
    }
}


/// A concern's `included do` callbacks run where the mailer includes it: after the callbacks declared above the
/// `include`, before those below it, and `include A, B` runs B's hook first, as ActionMailer 8.1.4.1 runs them.
#[test]
fn a_concern_s_callbacks_run_at_its_include() {
    let run = super::emit_and_run::real_blog()
        .write("app/mailers/concerns/tracing.rb", "module Tracing\n  extend ActiveSupport::Concern\n\n  included do\n    before_action :traced\n  end\n\n  def traced\n    puts \"traced #{@who}\"\n  end\nend\n")
        .write("app/mailers/concerns/marking.rb", "module Marking\n  extend ActiveSupport::Concern\n\n  included do\n    before_action :marked\n  end\n\n  def marked\n    puts \"marked\"\n  end\nend\n")
        .write(
            "app/mailers/order_mailer.rb",
            "class OrderMailer < ApplicationMailer\n  before_action :own\n  include Tracing, Marking\n  before_action :late\n\n  def own\n    @who = \"own\"\n    puts \"own\"\n  end\n\n  def late\n    puts \"late\"\n  end\n\n  def note\n    mail(to: \"a@example.com\", subject: \"Hi\", body: \"x\")\n  end\nend\n",
        )
        .run_ruby_env("OrderMailer.note.message\n", &[("RAILS_ENV", "test")]);
    run.assert_passes();
    assert!(run.stdout.contains("own\nmarked\ntraced own\nlate\n"), "{}", run.stdout);
}


/// Attachments as Mail 2.9.1 writes them: a type from the filename's extension (base64 for a binary one, 7bit when a
/// text one can be), a Hash's `mime_type:`, a quoted filename, Mail's part order, and a multipart/alternative body
/// inside the multipart/mixed. Each file is the one Rails 8.1.4.1 writes.
#[test]
fn attachments_are_written_as_mail_writes_them() {
    let run = super::action_mailer_smtp_app::attachment_app().run_ruby_env("AttachmentProbe.run\n", &[("RAILS_ENV", "production")]);
    run.assert_passes();
    assert!(run.stdout.contains(super::action_mailer_smtp_app::ATTACHMENT_LINE), "{}", run.stdout);
    let files = super::action_mailer_smtp_app::attachment_files(&run.stdout);
    for (name, want) in super::action_mailer_smtp_app::ATTACHMENT_FILES {
        let got = files.iter().find(|(n, _)| n == name).map(|(_, t)| t.as_str()).unwrap_or_else(|| panic!("{name}: no file\n{}", run.stdout));
        assert_eq!(got, want, "{name}");
    }
}
