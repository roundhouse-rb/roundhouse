//! The native half of `emit_and_run::mail_hooks`: the Spinel build calls the same hooks and sends the mail they leave.

use super::action_mailer_smtp_app::{read_session, start_sink};
use super::mail_hooks_app::{RAILS_COMMANDS, RAILS_LINES, RAILS_MESSAGE, SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_mail_goes_where_the_interceptor_sends_it_natively() {
    let dir = super::scratch::dir("roundhouse-hooks-sink");
    let (port, out, mut sink) = start_sink(&dir);
    let port = port.to_string();
    let run = app().run_spinel_env(SCRIPT, &[("RAILS_ENV", "production"), ("SMTP_SINK_PORT", &port), ("MAIL_HOOKS", "1")]);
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
