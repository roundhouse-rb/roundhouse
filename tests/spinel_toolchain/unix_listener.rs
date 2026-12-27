use super::{emit_and_run, native_http};
use std::process::Command;

fn rows_without_the_wal(tree: &std::path::Path) -> Option<i64> {
    let copy = tree.join("checkpointed.sqlite3");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", copy.display()));
    }
    std::fs::copy(tree.join("native_http.sqlite3"), &copy).ok()?;
    let count = "import sqlite3, sys\nprint(sqlite3.connect(sys.argv[1]).execute('select count(*) from articles').fetchone()[0])";
    let output = Command::new("python3").args(["-c", count]).arg(&copy).output().ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn unix_and_tcp_connections_keep_their_transport() {
    let (tree, errors) = emit_and_run::real_blog()
        .write("app/controllers/listener_controller.rb", "class ListenerController < ApplicationController\n  skip_forgery_protection\n  def show\n    headers[\"X-Worker\"] = Process.pid.to_s\n    render plain: request.env[\"roundhouse.listener\"].to_s\n  end\n\n  def write\n    50.times { |i| Article.create!(title: \"t#{i}\", body: \"a body long enough\") }\n    render plain: \"#{Process.pid} #{Article.count}\"\n  end\nend\n")
        .write("config/routes.rb", r#"Rails.application.routes.draw do
  root "articles#index"
  resources :articles do
    resources :comments, only: [:create, :destroy]
  end
  get '/listener', to: 'listener#show'
  get '/write', to: 'listener#write'
  post '/listener', to: 'listener#show'
end
"#)
        .emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    // The compile root starts the server; `main.rb` only defines it.
    let main = tree.join("bin/blog.rb");
    let source = std::fs::read_to_string(&main).unwrap();
    let at = source.find("Main.start(ARGV)").unwrap();
    let direct = r#"
if ENV["TEP_DIRECT"] == "1"
  port = ENV["PORT"].to_i
  workers = ENV["WORKERS"].to_i
  Tep::APP.bind_host = ENV["BINDING"].to_s
  unix_listener = Tep::UnixListener.new(ARGV[1])
  unix_listener.open
  Main.configure_default_adapter!
  if ENV["TEP_SERVER"] == "blocking"
    Tep::Server.new(MainApp.new).run(port, workers, false, unix_listener)
  elsif ENV["TEP_SERVER"] == "fiber"
    Tep::Server::Scheduled.new(MainApp.new).run(port, workers, false, unix_listener)
  else
    Tep::Server::Threaded.new(MainApp.new).run(port, workers, false, unix_listener)
  end
else
"#;
    std::fs::write(
        &main,
        format!("{}{}{}\nend\n", &source[..at], direct, &source[at..]),
    )
    .unwrap();
    native_http::build(&tree);
    // `--workers N` (#79, #1518): each worker opens the database for itself after the fork, and the file is checkpointed.
    let server = native_http::Server::start_with_env(&tree, &[("WORKERS", "2"), ("BINDING", "0.0.0.0")]);
    let mut pids = std::collections::BTreeSet::new();
    let mut rows = 0;
    for _ in 0..40 {
        let page = server.get("/write");
        assert_eq!(page.status, 200, "{}\n{}", page.body, server.log());
        let (pid, count) = page.body.trim().split_once(' ').expect("pid and count");
        pids.insert(pid.to_string());
        rows = count.parse::<i64>().expect("count");
    }
    assert_eq!(rows, 2_000);
    assert_eq!(pids.len(), 2, "one worker answered every request");
    // Not the WAL's size: a checkpoint leaves the file as long as it grew (a busy runner failed), and with no checkpoint loop it stayed small.
    let mut checkpointed = None;
    for _ in 0..60 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        checkpointed = rows_without_the_wal(&tree);
        if checkpointed == Some(rows) {
            break;
        }
    }
    assert_eq!(checkpointed, Some(rows), "rows in the database file alone, which only a checkpoint writes\n{}", server.log());
    server.terminate();

    let output = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/tep_unix_http.py"
        ))
        .arg(tree.join("build/bin/blog"))
        .arg(&*tree)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
