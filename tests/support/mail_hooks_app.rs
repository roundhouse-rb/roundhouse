//! Mail's interceptors and observers: the app and its answers `emit_and_run::mail_hooks` and its Spinel lane share.
//! Every expected line is Rails 8.1.4's (Mail 2.9.1), from the same files run under it with the same SMTP sink.

use super::emit_and_run;

const FILES: &[(&str, &str)] = &[
    (
        "app/interceptors/staging_redirect.rb",
        r##"class StagingRedirect
  class << self
    attr_accessor :mode
  end

  def self.delivering_email(message)
    puts "redirect #{message.to.inspect} #{message.body.decoded.length}"
    raise "refused" if mode == "raise"
    message.perform_deliveries = false if mode == "hold"
    return if mode == "watch"
    message["X-Original-To"] = message.to.join(", ")
    message.to = mode == "blank" ? nil : ["Staging <staging@blog.example>"]
    message.cc = nil
    message.bcc = mode == "blank" ? nil : "audit@blog.example"
    message.bcc << "log@blog.example" unless mode == "blank"
    message[:reply_to] = "reply@blog.example"
    message.header["X-Env"] = "staging"
    message.subject = "[staging] #{message.subject}"
    message.body = "#{message.body}\nRedirected.\n"
  end
end
"##,
    ),
    (
        "app/interceptors/second_look.rb",
        r##"class SecondLook
  def self.delivering_email(message)
    puts "second #{message.to.inspect} #{message["X-Original-To"]}"
  end
end
"##,
    ),
    (
        "app/observers/mail_log.rb",
        r##"class MailLog
  def self.delivered_email(message)
    puts "log #{message.to.inspect} #{message.perform_deliveries} #{message.subject}"
  end
end
"##,
    ),
    (
        "app/mailers/hooked_mailer.rb",
        r##"class HookedMailer < ApplicationMailer
  before_deliver { puts "before" }
  after_deliver { puts "after" }

  def notice
    mail(from: "Blog <bot@blog.example>", to: ["Ann <ann@blog.example>", "bob@blog.example"], cc: "cc@blog.example", subject: "News", body: "Hello")
  end

  def nothing
  end
end
"##,
    ),
    (
        "config/initializers/mail_hooks.rb",
        r##"if ENV["MAIL_HOOKS"] == "1"
  ActionMailer::Base.register_interceptors(StagingRedirect, "second_look")
  ActionMailer::Base.register_interceptor(:staging_redirect)
  ActionMailer::Base.register_observer(MailLog)
end
"##,
    ),
    (
        "app/services/hook_probe.rb",
        r##"class HookProbe
  def self.attempt(mode, quiet = false)
    StagingRedirect.mode = mode
    ActionMailer::Base.raise_delivery_errors = !quiet
    ActionMailer::Base.deliveries.clear
    yield
    puts "#{mode} sent #{ActionMailer::Base.deliveries.size}"
  rescue StandardError => e
    puts "#{mode} #{e.class}: #{e.message} #{ActionMailer::Base.deliveries.size}"
  end

  def self.run
    ActionMailer::Base.delivery_method = :test
    attempt("plain") { HookedMailer.notice.deliver_now }
    attempt("hold") { HookedMailer.notice.deliver_now }
    attempt("hold") { HookedMailer.notice.deliver_now! }
    attempt("raise", true) { HookedMailer.notice.deliver_now }
    attempt("blank") { HookedMailer.notice.deliver_now }
    attempt("blank", true) { HookedMailer.notice.deliver_now }
    attempt("blank", true) { HookedMailer.notice.deliver_now! }
    attempt("watch") { HookedMailer.nothing.deliver_now }
    ActionMailer::Base.unregister_observer(MailLog)
    attempt("watch") { HookedMailer.notice.deliver_now }
    ActionMailer::Base.unregister_interceptors("SecondLook")
    ActionMailer::Base.delivery_method = :smtp
    attempt("smtp") { HookedMailer.notice.deliver_now }
    nil
  end
end
"##,
    ),
];

/// Registered only under `MAIL_HOOKS=1`: a Spinel build shared with other mailers' cases leaves their mails alone.
pub fn app() -> emit_and_run::Overlay {
    FILES.iter().fold(super::action_mailer_smtp_app::app(), |app, (path, text)| app.write(path, text))
}

pub const SCRIPT: &str = "HookProbe.run\n";

pub const RAILS_LINES: &str = r##"before
redirect ["ann@blog.example", "bob@blog.example"] 5
second ["staging@blog.example"] ann@blog.example, bob@blog.example
log ["staging@blog.example"] true [staging] News
after
plain sent 1
before
redirect ["ann@blog.example", "bob@blog.example"] 5
second ["staging@blog.example"] ann@blog.example, bob@blog.example
log ["staging@blog.example"] false [staging] News
after
hold sent 0
before
redirect ["ann@blog.example", "bob@blog.example"] 5
second ["staging@blog.example"] ann@blog.example, bob@blog.example
log ["staging@blog.example"] false [staging] News
after
hold sent 1
before
redirect ["ann@blog.example", "bob@blog.example"] 5
raise RuntimeError: refused 0
before
redirect ["ann@blog.example", "bob@blog.example"] 5
second nil ann@blog.example, bob@blog.example
blank ArgumentError: SMTP To address may not be blank: [] 0
before
redirect ["ann@blog.example", "bob@blog.example"] 5
second nil ann@blog.example, bob@blog.example
log nil true [staging] News
after
blank sent 0
before
redirect ["ann@blog.example", "bob@blog.example"] 5
second nil ann@blog.example, bob@blog.example
blank ArgumentError: SMTP To address may not be blank: [] 0
before
after
watch sent 0
before
redirect ["ann@blog.example", "bob@blog.example"] 5
second ["ann@blog.example", "bob@blog.example"] 
after
watch sent 1
before
redirect ["ann@blog.example", "bob@blog.example"] 5
after
smtp sent 0
"##;

/// The session of the last mail, sent through SMTP: the envelope the interceptor left, not the one the mailer built.
pub const RAILS_COMMANDS: &[&str] = &[
    "EHLO blog.example",
    "MAIL FROM:<bot@blog.example>",
    "RCPT TO:<staging@blog.example>",
    "RCPT TO:<audit@blog.example>",
    "RCPT TO:<log@blog.example>",
    "DATA",
    "QUIT",
];

pub const RAILS_MESSAGE: &str = "From: Blog <bot@blog.example>\r\nReply-To: reply@blog.example\r\nTo: Staging <staging@blog.example>\r\nSubject: [staging] News\r\nMIME-Version: 1.0\r\nContent-Type: text/plain;\r\n charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\nX-Original-To: ann@blog.example, bob@blog.example\r\nX-Env: staging\r\n\r\nHello\r\nRedirected.\r\n";
