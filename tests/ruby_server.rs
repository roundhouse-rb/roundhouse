//! The Ruby that CI's `unit` jobs keep for `run_ruby` scripts (`tests/support/emit_and_run/ruby_server.rb`) answers as a
//! Ruby of the script's own would, and leaves the script to one where it could hide a missing `require`.
#![cfg(unix)]

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Server {
    process: Child,
    dir: PathBuf,
}

impl Server {
    fn start() -> Self {
        // Not `std::env::temp_dir()`: on macOS its path leaves a Unix socket's name no room.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // Not the process id alone: a killed run leaves its directory, and ids come round again.
        let now = std::time::UNIX_EPOCH.elapsed().expect("a clock").as_nanos();
        let dir = PathBuf::from(format!("/tmp/rh-ruby-{now}-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&dir).expect("mkdir");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/emit_and_run/ruby_server.rb");
        let process = Command::new("ruby").arg(script).arg(dir.join("socket")).spawn().expect("spawn ruby");
        let server = Server { process, dir };
        for _ in 0..600 {
            if server.socket().exists() {
                return server;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the server did not start");
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("socket")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const SETUP: &str = "require File.expand_path(\"main\", Dir.pwd)\nMain.configure_default_adapter!\n";

#[test]
fn a_served_script_answers_as_in_a_ruby_of_its_own() {
    let run = emit_and_run::real_blog().run_ruby("puts Article.name");
    run.assert_passes();
    let server = Server::start();
    let served = |script: &str| emit_and_run::served_ruby(&server.socket(), &run.emitted, SETUP, script);
    // The blog requires every library the server loads: with one it does not, no script would be served.
    let ok = served("puts Article.name\np __FILE__, $0, ARGV, __LINE__, self, binding.local_variables").expect("served");
    assert_eq!(String::from_utf8_lossy(&ok.stdout), "Article\n\"-e\"\n\"-e\"\n[]\n4\nmain\n[]\n");
    assert!(ok.status.success());
    // One script's program is not the next one's.
    assert!(served("class Article < ApplicationRecord; def self.name = \"other\"; end").expect("served").status.success());
    assert_eq!(String::from_utf8_lossy(&served("puts Article.name").expect("served").stdout), "Article\n");
    let exit = served("at_exit { puts 1 }\nexit 3").expect("served");
    assert_eq!((exit.status.code(), String::from_utf8_lossy(&exit.stdout).as_ref()), (Some(3), "1\n"));
    let in_block = served("[1].each { raise \"no\" }").expect("served");
    assert!(String::from_utf8_lossy(&in_block.stderr).contains("'block in <main>'"), "{}", String::from_utf8_lossy(&in_block.stderr));
    // Not taken for the server's own word that it left the script alone.
    assert_eq!(served("exit 213").expect("served").status.code(), Some(213));
    // What `ruby -e` does with a program: a top-level `return`, a `BEGIN` before the app is there, a late child's output.
    let returned = served("puts 1\nreturn\nputs 2").expect("served");
    assert_eq!((returned.status.code(), String::from_utf8_lossy(&returned.stdout).as_ref()), (Some(0), "1\n"));
    assert!(served("BEGIN { Article }\nputs 1").is_none());
    assert_eq!(String::from_utf8_lossy(&served("# frozen_string_literal: true\ns = \"a\"\ns << \"b\"\nputs s").expect("served").stdout), "ab\n");
    assert_eq!(String::from_utf8_lossy(&served("fork { sleep 0.3; puts 2 }\nputs 1").expect("served").stdout), "1\n2\n");
    let raised = served("def boom = raise(ArgumentError, \"no\")\nboom").expect("served");
    assert_eq!(raised.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&raised.stderr), "-e:3:in 'Object#boom': no (ArgumentError)\n\tfrom -e:4:in '<main>'\n");
}

#[test]
fn an_app_that_does_not_require_a_library_itself_is_left_to_a_fresh_ruby() {
    let run = emit_and_run::real_blog().run_ruby("puts 1");
    run.assert_passes();
    let mut dropped = 0;
    let mut dirs = vec![run.emitted.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("readdir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "rb") {
                let text = std::fs::read_to_string(&path).expect("read");
                let kept: Vec<&str> = text.lines().filter(|l| l.trim() != "require \"openssl\"").collect();
                if kept.len() != text.lines().count() {
                    dropped += 1;
                    std::fs::write(&path, kept.join("\n")).expect("write");
                }
            }
        }
    }
    assert!(dropped > 0);
    let server = Server::start();
    assert!(emit_and_run::served_ruby(&server.socket(), &run.emitted, SETUP, "p OpenSSL").is_none());
    assert!(emit_and_run::served_ruby(&server.socket(), &run.emitted, "raise \"no\"\n", "p 1").is_none());
}
