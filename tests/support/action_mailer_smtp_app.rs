//! ActionMailer's `:smtp` delivery sends a mail as Rails 8.1.4.1 does: EHLO the settings' domain, MAIL FROM the first
//! From address, RCPT TO each of To, Cc and Bcc, then the encoded message, its Bcc left out. The production
//! environment names the delivery and a local SMTP sink records the session. Shared by
//! `emit_and_run::action_mailer_smtp` (ruby) and the Spinel lane.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/mailers/notice_mailer.rb",
            "class NoticeMailer < ApplicationMailer\n  default from: \"Blog Bot <bot@blog.example>\"\n\n  def notice(to)\n    mail(to: to, cc: \"cc@blog.example\", bcc: \"audit@blog.example\", subject: \"Nouvel article \u{e9}\", body: \"Bonjour\\nle monde\")\n  end\nend\n",
        )
        .edit(
            "config/environments/production.rb",
            "  # config.action_mailer.smtp_settings = {",
            "  config.action_mailer.delivery_method = :smtp\n  config.action_mailer.smtp_settings = { address: \"127.0.0.1\", port: Integer(ENV.fetch(\"SMTP_SINK_PORT\")), domain: \"blog.example\" }\n  # config.action_mailer.smtp_settings = {",
        )
        // Not left out: `initializer_app` writes this file, and in one shared build its settings would send for this app too.
        .write("config/initializers/email.rb", "# frozen_string_literal: true\n")
}

/// The same app with lobsters' shape of SMTP setup: an initializer assigning `ActionMailer::Base.smtp_settings` under
/// `Rails.env.production?`, over the environment's own settings.
#[allow(dead_code)]
pub fn initializer_app() -> emit_and_run::Overlay {
    app().write(
        "config/initializers/email.rb",
        "if Rails.env.production?\n  ActionMailer::Base.smtp_settings = {\n    address: \"127.0.0.1\",\n    port: Integer(ENV.fetch(\"SMTP_SINK_PORT\")),\n    domain: \"init.example\"\n  }\nend\n",
    )
}

/// The same app with chatwoot's shape: a configure block in an initializer building the settings in a local, a key
/// added under a condition, and the delivery method assigned under conditions.
#[allow(dead_code)]
pub fn configure_block_app() -> emit_and_run::Overlay {
    app().write(
        "config/initializers/mailer.rb",
        "Rails.application.configure do\n  smtp_settings = {\n    address: \"127.0.0.1\",\n    port: Integer(ENV.fetch(\"SMTP_SINK_PORT\"))\n  }\n  smtp_settings[:domain] = \"chat.example\" if ENV[\"SMTP_DOMAIN\"]\n\n  config.action_mailer.delivery_method = :smtp unless Rails.env.test?\n  config.action_mailer.smtp_settings = smtp_settings\n  config.action_mailer.delivery_method = :test if ENV[\"COLLECT\"]\nend\n",
    )
}

#[allow(dead_code)]
pub const SCRIPT: &str = "NoticeMailer.notice(\"ann@blog.example\").deliver_now\nputs \"sent\"\n";

/// What Rails 8.1.4.1 sends the sink for the same mailer, its Date and Message-ID left out.
#[allow(dead_code)]
pub const RAILS_COMMANDS: &[&str] = &[
    "EHLO blog.example",
    "MAIL FROM:<bot@blog.example>",
    "RCPT TO:<ann@blog.example>",
    "RCPT TO:<cc@blog.example>",
    "RCPT TO:<audit@blog.example>",
    "DATA",
    "QUIT",
];
#[allow(dead_code)]
pub const RAILS_MESSAGE: &str = "From: Blog Bot <bot@blog.example>\r\nTo: ann@blog.example\r\nCc: cc@blog.example\r\nSubject: =?UTF-8?Q?Nouvel_article_=C3=A9?=\r\nMIME-Version: 1.0\r\nContent-Type: text/plain;\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\nBonjour\r\nle monde\r\n";

/// A one-session SMTP sink: answers each command and writes the commands, then the DATA, to `out`.
#[allow(dead_code)]
pub const SINK: &str = r#"require "socket"
server = TCPServer.new("127.0.0.1", Integer(ARGV[0]))
File.write(ARGV[1] + ".ready", "")
c = server.accept
cmds = []
data = +""
c.write "220 sink ESMTP\r\n"
while (line = c.gets)
  cmd = line.chomp
  cmds << cmd
  case cmd
  when /\AEHLO/i then c.write "250-sink\r\n250 SIZE 10000000\r\n"
  when /\AMAIL FROM/i, /\ARCPT TO/i then c.write "250 OK\r\n"
  when /\ADATA/i
    c.write "354 go\r\n"
    while (l = c.gets)
      break if l == ".\r\n"
      data << l
    end
    c.write "250 queued\r\n"
  when /\AQUIT/i then c.write "221 bye\r\n"; break
  else c.write "250 OK\r\n"
  end
end
c.close
File.write(ARGV[1], cmds.join("\n") + "\n\n" + data)
"#;

/// The sink's record split into its commands and its message, the message's Date and Message-ID lines left out.
#[allow(dead_code)]
pub fn read_session(path: &std::path::Path) -> (Vec<String>, String) {
    let text = std::fs::read_to_string(path).expect("the sink recorded a session");
    let (cmds, data) = text.split_once("\n\n").expect("commands, then the message");
    let message = data.split_inclusive("\r\n").filter(|l| !l.starts_with("Date: ") && !l.starts_with("Message-ID: ")).collect();
    (cmds.lines().map(str::to_string).collect(), message)
}

/// A free local port and a running sink on it, recording to `out`.
#[allow(dead_code)]
pub fn start_sink(dir: &std::path::Path) -> (u16, std::path::PathBuf, std::process::Child) {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let out = dir.join("smtp-session.txt");
    let child = std::process::Command::new("ruby")
        .args(["-e", SINK, &port.to_string(), out.to_str().unwrap()])
        .spawn()
        .expect("spawn the SMTP sink");
    let ready = out.with_extension("txt.ready");
    for _ in 0..100 {
        if ready.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    (port, out, child)
}

/// The same mailer with the production environment's `:file` delivery: the message, then a blank line, under
/// `tmp/mails/<address>` for each distinct recipient, as Mail's FileDelivery writes it.
#[allow(dead_code)]
pub fn file_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/mailers/notice_mailer.rb",
            "class NoticeMailer < ApplicationMailer\n  default from: \"Blog Bot <bot@blog.example>\"\n\n  def notice(to)\n    mail(to: to, cc: \"cc@blog.example\", bcc: \"audit@blog.example\", subject: \"Nouvel article \u{e9}\", body: \"Bonjour\\nle monde\")\n  end\nend\n",
        )
        .edit(
            "config/environments/production.rb",
            "  # config.action_mailer.smtp_settings = {",
            "  config.action_mailer.delivery_method = :file\n  # config.action_mailer.smtp_settings = {",
        )
}

#[allow(dead_code)]
pub const FILE_SCRIPT: &str = "require \"fileutils\"\nFileUtils.rm_rf(\"tmp/mails\")\nNoticeMailer.notice(\"ann@blog.example\").deliver_now\nprint Dir.children(\"tmp/mails\").sort.join(\",\") + \"\\n\" + File.read(\"tmp/mails/audit@blog.example\")\n";

/// Mail's own delivery API from a mailer's concern, as forem's `Deliverable` uses it: an after_action chooses the app's
/// delivery class through `message.delivery_method(klass, options)` (a class held in a local), turns the mail's own
/// `perform_deliveries` back on over the class's, or changes `mail.delivery_method.settings` in place. `MailProbe.run`
/// prints [`DELIVERY_CLASS_LINES`], which Rails 8.1.4.1 prints for the same classes (ActionMailer standalone).
pub fn delivery_class_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/services/delivery_methods/api.rb",
            "module DeliveryMethods\n  class Api\n    attr_accessor :settings\n\n    def initialize(options = {})\n      self.settings = { tracked: true }.merge(options)\n    end\n\n    def deliver!(mail)\n      puts \"api #{mail.to.join(\",\")} #{mail.subject} #{settings[:tag]} #{settings[:tracked]} #{mail.from.first}\"\n    end\n  end\nend\n",
        )
        .write(
            "app/services/delivery_methods/event.rb",
            "module DeliveryMethods\n  class Event\n    attr_accessor :settings\n\n    def initialize(options = {})\n      self.settings = options\n    end\n\n    def deliver!(mail)\n      puts \"event #{mail.to.first} #{settings[:tag]} #{mail.body}\"\n    end\n  end\nend\n",
        )
        .write(
            "app/mailers/concerns/deliverable.rb",
            "module Deliverable\n  extend ActiveSupport::Concern\n\n  included do\n    before_action :quiet\n    after_action :set_delivery_options\n  end\n\n  def quiet\n    self.perform_deliveries = params[:loud] == true\n  end\n\n  def set_delivery_options\n    return unless @_mail_was_called\n\n    if params[:via]\n      message.perform_deliveries = true\n      klass = params[:via] == \"event\" ? DeliveryMethods::Event : DeliveryMethods::Api\n      message.delivery_method(klass, { tag: params[:via] })\n    else\n      mail.delivery_method.settings.merge!(location: \"tmp/merged\")\n    end\n  end\nend\n",
        )
        .write(
            "app/mailers/note_mailer.rb",
            "class NoteMailer < ApplicationMailer\n  include Deliverable\n\n  def note\n    mail(from: \"from@example.com\", to: \"a@example.com\", subject: \"Hi #{params[:via]}\", body: \"x\")\n  end\n\n  def skipped\n    nil\n  end\nend\n",
        )
        .write(
            "app/models/mail_probe.rb",
            "require \"fileutils\"\n\nclass MailProbe\n  def self.run\n    ActionMailer::Base.delivery_method = :file\n    FileUtils.rm_rf(\"tmp/merged\")\n    FileUtils.rm_rf(\"tmp/mails\")\n    NoteMailer.with(via: \"api\").note.deliver_now\n    NoteMailer.with(via: \"event\").note.deliver_now\n    NoteMailer.with(loud: true).note.deliver_now\n    puts \"merged #{File.exist?(\"tmp/merged/a@example.com\")} #{File.exist?(\"tmp/mails/a@example.com\")}\"\n    FileUtils.rm_rf(\"tmp/merged\")\n    NoteMailer.with(loud: false).note.deliver_now\n    NoteMailer.with(via: \"api\").skipped.deliver_now\n    puts \"quiet #{File.exist?(\"tmp/merged/a@example.com\")} #{ActionMailer::Base.perform_deliveries}\"\n  end\nend\n",
        )
}

pub const DELIVERY_CLASS_LINES: [&str; 4] =
    ["api a@example.com Hi api api true from@example.com", "event a@example.com event x", "merged true false", "quiet false false"];

/// Mail 2.9.1's attachments, as Rails 8.1.4.1's `:file` delivery writes them (ActionMailer standalone, the same
/// mailer): each mail's file with its Date and Message-ID lines left out and each boundary named in order.
#[allow(dead_code)]
pub const ATTACHMENT_FILES: [(&str, &str); 3] = [
    ("zip", "From: bot@blog.example\r\nTo: zip@blog.example\r\nSubject: Export\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed;\r\n boundary=\"BOUNDARY1\";\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\n\r\n--BOUNDARY1\r\nContent-Type: text/plain;\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\nYour export\r\n--BOUNDARY1\r\nContent-Type: application/zip;\r\n filename=devto-export-2026.zip\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment;\r\n filename=devto-export-2026.zip\r\n\r\nUEsDBHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4\r\neHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHg=\r\n\r\n--BOUNDARY1--\r\n\r\n\r\n"),
    ("txt", "From: bot@blog.example\r\nTo: txt@blog.example\r\nSubject: Notes\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed;\r\n boundary=\"BOUNDARY1\";\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\n\r\n--BOUNDARY1\r\nContent-Type: text/plain;\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\nSee notes\r\n--BOUNDARY1\r\nContent-Type: text/plain;\r\n charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment;\r\n filename=notes.txt\r\n\r\nY2Fmw6kKbGF0dGU=\r\n\r\n--BOUNDARY1--\r\n\r\n\r\n"),
    ("alt", "From: bot@blog.example\r\nTo: alt@blog.example\r\nSubject: Both\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed;\r\n boundary=\"BOUNDARY1\";\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\n\r\n--BOUNDARY1\r\nContent-Type: multipart/alternative;\r\n boundary=\"BOUNDARY2\"\r\nContent-Transfer-Encoding: 7bit\r\n\r\n\r\n--BOUNDARY2\r\nContent-Type: text/plain;\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\nText body\r\n--BOUNDARY2\r\nContent-Type: text/html;\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\n<p>Html body</p>\r\n--BOUNDARY2--\r\n\r\n--BOUNDARY1\r\nContent-Type: text/plain;\r\n charset=UTF-8;\r\n filename=run.log\r\nContent-Transfer-Encoding: 7bit\r\nContent-Disposition: attachment;\r\n filename=run.log\r\n\r\nok\r\n\r\n--BOUNDARY1\r\nContent-Type: text/csv;\r\n charset=UTF-8;\r\n filename=\"my report.csv\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment;\r\n filename=\"my report.csv\"\r\n\r\nYSxiCjEsMg==\r\n\r\n--BOUNDARY1--\r\n\r\n\r\n"),
];

#[allow(dead_code)]
pub const ATTACHMENT_LINE: &str = "attachment devto-export-2026.zip application/zip application/zip; filename=devto-export-2026.zip 74";

/// A mailer that attaches files (forem's export, chatwoot's Hash form), delivered to files: `AttachmentProbe.run`
/// prints the attachment the delivery class reads, then each mail's file under a `== name` line.
#[allow(dead_code)]
pub fn attachment_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/mailers/export_mailer.rb",
            "class ExportMailer < ActionMailer::Base\n  default from: \"bot@blog.example\"\n\n  def zipped\n    attachments[\"devto-export-#{2026}.zip\"] = \"PK\\x03\\x04\" + (\"x\" * 70)\n    mail(to: \"zip@blog.example\", subject: \"Export\", body: \"Your export\")\n  end\n\n  def noted\n    attachments[\"notes.txt\"] = { mime_type: \"text/plain\", content: \"caf\u{e9}\\nlatte\" }\n    mail(to: \"txt@blog.example\", subject: \"Notes\", body: \"See notes\")\n  end\n\n  def both\n    attachments[\"my report.csv\"] = \"a,b\\n1,2\"\n    attachments[\"run.log\"] = \"ok\\n\"\n    mail(to: \"alt@blog.example\", subject: \"Both\")\n  end\nend\n",
        )
        .write("app/views/export_mailer/both.text.erb", "Text body")
        .write("app/views/export_mailer/both.html.erb", "<p>Html body</p>")
        .write(
            "app/models/attachment_probe.rb",
            "require \"fileutils\"\n\nclass AttachmentProbe\n  def self.run\n    FileUtils.rm_rf(\"tmp/mails\")\n    ExportMailer.zipped.deliver_now\n    ExportMailer.noted.deliver_now\n    ExportMailer.both.deliver_now\n    ExportMailer.zipped.message.attachments.each { |a| puts \"attachment #{a.filename} #{a.mime_type} #{a.content_type} #{a.body.to_s.bytesize}\" }\n    [\"zip\", \"txt\", \"alt\"].each { |n| print \"== #{n}\\n\" + File.read(\"tmp/mails/#{n}@blog.example\") }\n  end\nend\n",
        )
        .edit(
            "config/environments/production.rb",
            "  # config.action_mailer.smtp_settings = {",
            "  config.action_mailer.delivery_method = :file\n  # config.action_mailer.smtp_settings = {",
        )
}

/// Each `== name` file of [`attachment_app`]'s output, its Date and Message-ID lines left out and its boundaries named in
/// order, as [`ATTACHMENT_FILES`] holds Rails'.
#[allow(dead_code)]
pub fn attachment_files(stdout: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for section in stdout.split("== ").skip(1) {
        let (name, text) = section.split_once('\n').expect("a name, then the file");
        let text: String = text.split_inclusive("\r\n").filter(|l| !l.starts_with("Date: ") && !l.starts_with("Message-ID: ")).collect();
        let mut seen: Vec<String> = Vec::new();
        let mut named = String::new();
        let mut rest = text.as_str();
        while let Some(at) = rest.find("--==_mimepart_") {
            named.push_str(&rest[..at]);
            let tail = &rest[at + "--==_mimepart_".len()..];
            let len = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(tail.len());
            // Not with its `--`: a closing delimiter is its opening boundary's, so a mismatched one names another.
            let (token, closing) = match tail[..len].strip_suffix("--") {
                Some(open) => (open, "--"),
                None => (&tail[..len], ""),
            };
            let n = match seen.iter().position(|t| t == token) {
                Some(i) => i + 1,
                None => {
                    seen.push(token.to_string());
                    seen.len()
                }
            };
            named.push_str(&format!("BOUNDARY{n}{closing}"));
            rest = &tail[len..];
        }
        named.push_str(rest);
        out.push((name.to_string(), named));
    }
    out
}
