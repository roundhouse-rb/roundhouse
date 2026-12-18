//! X-Request-Id and X-Runtime over the native HTTP server; the
//! Ruby-lane twin is `emit_and_run/request_id_runtime.rs`.

use super::native_http;
use super::request_id_runtime_contract as contract;

#[test]
#[ignore = "requires Spinel; run in its CI lane"]
fn responses_carry_request_id_and_runtime_natively() {
    let tree = contract::overlay().native_http_tree();
    let server = native_http::Server::start(&tree);
    let header = |r: &native_http::Response, name: &str| r.headers.get(name).cloned().unwrap_or_default();

    let page = server.get("/articles");
    assert_eq!(page.status, 200, "{}", server.log());
    assert!(contract::is_uuid(&header(&page, "x-request-id")), "{:?}", page.headers);
    assert!(contract::is_runtime(&header(&page, "x-runtime")), "{:?}", page.headers);
    let again = server.get("/articles");
    assert_ne!(header(&again, "x-request-id"), header(&page, "x-request-id"));

    let client = server.get_with_headers("/articles", &[("X-Request-Id", contract::CLIENT_ID)]);
    assert_eq!(header(&client, "x-request-id"), contract::CLEANED_ID);

    let controller = server.get("/request-id");
    assert_eq!(controller.status, 200, "{}", server.log());
    let id = header(&controller, "x-request-id");
    assert!(contract::is_uuid(&id), "{:?}", controller.headers);
    assert_eq!(controller.body, id);
    assert_eq!(header(&controller, "x-seen-request-id"), id);
    assert_eq!(header(&controller, "x-seen-uuid"), id);
    assert_eq!(header(&controller, "x-notification-id"), id);
    let next = server.get("/request-id");
    assert_ne!(header(&next, "x-request-id"), id);

    let cleaned = server.get_with_headers("/request-id", &[("X-Request-Id", contract::CLIENT_ID)]);
    assert_eq!(cleaned.status, 200, "{}", server.log());
    assert_eq!(cleaned.body, contract::CLEANED_ID);
    assert_eq!(header(&cleaned, "x-request-id"), cleaned.body);
    assert_eq!(header(&cleaned, "x-raw-request-id"), contract::CLIENT_ID);
    let long_id = "a".repeat(300);
    let limited = server.get_with_headers("/request-id", &[("X-Request-Id", &long_id)]);
    assert_eq!(limited.body, "a".repeat(255));
    assert_eq!(header(&limited, "x-request-id"), limited.body);
    let empty = server.get_with_headers("/request-id", &[("X-Request-Id", "!!!")]);
    assert_eq!(empty.status, 200, "{}", server.log());
    assert_eq!(empty.body, "");
    assert!(empty.headers.contains_key("x-request-id"));
    assert_eq!(header(&empty, "x-request-id"), "");
    let assigned = server.get("/request-id/replace");
    assert_eq!(assigned.body, "application-id");
    assert_eq!(header(&assigned, "x-request-id"), assigned.body);
    assert_eq!(header(&assigned, "x-notification-id"), assigned.body);

    let redirect = server.get_with_headers("/request-id/redirect", &[("X-Request-Id", contract::CLIENT_ID)]);
    assert_eq!(redirect.status, 302, "{}", server.log());
    assert_eq!(header(&redirect, "x-redirect-notification-id"), header(&redirect, "x-request-id"));
    assert_eq!(header(&redirect, "x-request-id"), contract::CLEANED_ID);

    let missing = server.get("/no-such-page");
    assert_eq!(missing.status, 404, "{}", server.log());
    assert!(contract::is_uuid(&header(&missing, "x-request-id")), "{:?}", missing.headers);
    assert!(contract::is_runtime(&header(&missing, "x-runtime")), "{:?}", missing.headers);

    // ActionDispatch::Static answers ahead of both middleware.
    let file = server.get("/robots.txt");
    assert_eq!(file.status, 200, "{}", server.log());
    assert!(!file.headers.contains_key("x-request-id"), "{:?}", file.headers);
    assert!(!file.headers.contains_key("x-runtime"), "{:?}", file.headers);
}

#[cfg(unix)]
#[test]
#[ignore = "requires Spinel; run in its CI lane"]
fn admission_sees_the_socket_and_the_controllers_request_id_before_the_drain() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let (tree, errors) = contract::overlay()
        .edit(
            "app/controllers/request_ids_controller.rb",
            "  def show\n",
            "  def show\n    response.headers[\"X-Listener\"] = request.env[\"roundhouse.listener\"].to_s\n",
        )
        .emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    // Register at boot like a package. Main.start selects thread or fiber;
    // the standalone blocking server takes the same app directly.
    let entry = tree.join("bin/blog.rb");
    let source = std::fs::read_to_string(&entry).unwrap();
    let start = r#"
class ChangeCopies < RequestHooks::Hook
  def admit(view)
    $stderr.puts("first=" + view.request_id)
    view.request_method << "!"
    view.path << "!"
    view.listener_transport << "!"
    view.header("Roundhouse.Listener") << "!"
    view.header("X-Request-Id") << "!"
    view.request_id << "!"
    0
  end
end

class CheckAdmission < RequestHooks::Hook
  def admit(view)
    return 200 if view.path == "/invalid"
    raise NotImplementedError if view.path == "/error"
    if view.request_method == "POST" && view.path == "/upload"
      return 403 if view.listener_transport == "unix" && view.header("roundhouse.listener") == "tcp"
    end
    $stderr.puts("admitted=" + view.listener_transport + "/" +
                 view.header("roundhouse.listener") + "/" + view.request_id)
    0
  end
end
RequestHooks.register(ChangeCopies.new, admission: true)
RequestHooks.register(CheckAdmission.new, admission: true)
if ENV["TEP_SERVER"] == "blocking"
  unix = Tep::UnixListener.new(ENV["UNIX_BIND"].to_s)
  unix.open
  Main.configure_default_adapter!
  Tep::Server.new(MainApp.new).run(ENV["PORT"].to_i, 1, false, unix)
else
  Main.start(ARGV)
end
"#;
    std::fs::write(&entry, source.replace("Main.start(ARGV)", start)).unwrap();
    native_http::build(&tree);

    for mode in ["thread", "fiber", "blocking"] {
        let socket = tree.join(format!("{mode}.sock"));
        let url = format!("unix://{}", socket.display());
        let server = native_http::Server::start_with_env(&tree, &[("TEP_SERVER", mode), ("UNIX_BIND", &url)]);
        for raw in [None, Some(""), Some(contract::CLIENT_ID), Some("!!!")] {
            let mut headers = vec![("roundhouse.listener", "unix")];
            if let Some(id) = raw {
                headers.push(("X-Request-Id", id));
            }
            let r = server.get_with_headers("/request-id", &headers);
            assert_eq!(r.status, 200, "{}", server.log());
            assert_eq!(r.headers["x-listener"], "tcp");
            assert_eq!(r.headers["x-request-id"], r.body);
            assert_eq!(r.headers["x-raw-request-id"], raw.unwrap_or_default());
            match raw {
                None | Some("") => assert!(contract::is_uuid(&r.body)),
                Some("!!!") => assert_eq!(r.body, ""),
                _ => assert_eq!(r.body, contract::CLEANED_ID),
            }
            let log = server.log();
            for prefix in ["first=", "admitted=tcp/unix/"] {
                let id = log.lines().rev().find_map(|s| s.strip_prefix(prefix));
                assert_eq!(id, Some(r.body.as_str()), "{mode}: {log}");
            }
        }
        for path in ["/invalid", "/error"] {
            assert_eq!(server.get(path).status, 500, "{mode}: {path}");
        }
        let assigned = server.get("/request-id/replace");
        assert_eq!(assigned.body, "application-id");
        assert_eq!(assigned.headers["x-request-id"], assigned.body);

        // The opposite spoof on Unix. Leave the write side open without
        // sending a body. A drain would wait 30s, not answer and close.
        for framing in ["Content-Length: 8", "Transfer-Encoding: chunked"] {
            let mut stream = UnixStream::connect(&socket).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            write!(
                stream,
                "POST /upload?q=1 HTTP/1.1\r\nHost: localhost\r\nroundhouse.listener: tcp\r\n{framing}\r\n\r\n"
            )
            .unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            assert!(reply.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{mode}: {reply}");
            assert!(reply.contains("Connection: close\r\n") && reply.ends_with("\r\n\r\n"));
        }
    }
}
