//! The Spinel twin of `tests/emit_and_run/params_sent_nil.rs`.

use super::{native_http, params_sent_nil_app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_nil_the_request_sends_reaches_a_model_natively() {
    let tree = params_sent_nil_app::app().native_http_tree();
    let server = native_http::Server::start(&tree);
    for (path, body, expected) in params_sent_nil_app::CASES {
        let response = server.post_without_session(path, "application/json", body);
        assert_eq!((response.status, response.body.as_str()), (200, *expected), "{path} {body}\n{}", server.log());
    }
}
