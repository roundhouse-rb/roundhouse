//! The native half of `emit_and_run::action_mailer_smtp`: the Spinel build sends the same SMTP session Rails does,
//! and a test delivery still collects.

use super::action_mailer_smtp_app::{RAILS_COMMANDS, RAILS_MESSAGE, SCRIPT, app, read_session, start_sink};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_smtp_delivery_sends_what_rails_sends_natively() {
    let dir = super::scratch::dir("roundhouse-smtp-sink");
    let (port, out, mut sink) = start_sink(&dir);
    let port = port.to_string();
    let run = app().run_spinel_env(SCRIPT, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", &port)]);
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
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_test_delivery_collects_natively() {
    let collected = "NoticeMailer.notice(\"ann@blog.example\").deliver_now\nraise \"not collected\" unless ActionMailer::Base.deliveries.size == 1\nputs \"collected\"\n";
    let run = app().run_spinel(collected);
    run.assert_passes();
    assert!(run.stdout.contains("collected"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_initializer_s_smtp_settings_is_what_the_native_delivery_sends_with() {
    let dir = super::scratch::dir("roundhouse-smtp-sink");
    let (port, out, mut sink) = start_sink(&dir);
    let port = port.to_string();
    let run = super::action_mailer_smtp_app::initializer_app()
        .run_spinel_env(SCRIPT, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", &port)]);
    for _ in 0..100 {
        if sink.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = sink.kill();
    run.assert_passes();
    let (commands, message) = read_session(&out);
    assert_eq!(commands[0], "EHLO init.example");
    assert_eq!(commands[1..], RAILS_COMMANDS[1..]);
    assert_eq!(message, RAILS_MESSAGE);
    let _ = std::fs::remove_dir_all(&dir);
}
