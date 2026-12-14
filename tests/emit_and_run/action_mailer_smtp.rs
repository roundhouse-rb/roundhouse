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
