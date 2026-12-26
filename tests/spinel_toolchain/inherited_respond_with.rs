//! The Spinel twin of `tests/emit_and_run/inherited_respond_with.rs`.

use super::{inherited_respond_with_app as shared, native_http};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_inherited_respond_with_answers_the_subclasss_formats_natively() {
    let tree = shared::app().native_http_tree();
    let server = native_http::Server::start(&tree);
    for (verb, path, body, accept, status, location, part) in shared::CASES {
        let headers = [("Content-Type", "application/json"), ("Accept", *accept)];
        let response = server.request(verb, path, &headers, body);
        let sent = response.headers.get("location").map_or("", String::as_str);
        assert!(
            response.status == *status && sent.ends_with(location) && sent.is_empty() == location.is_empty() && response.body.contains(part),
            "{verb} {path} {body} ({accept}): {} {sent:?} {}\n{}",
            response.status,
            response.body,
            server.log()
        );
    }
}
