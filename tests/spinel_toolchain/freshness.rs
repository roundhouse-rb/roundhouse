//! `freshness_app` answered by the server `spin build` makes.

use super::{freshness_app, native_http};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_page_is_fresh_when_rails_says_so() {
    let tree = freshness_app::app().native_http_tree();
    let server = native_http::Server::start(&tree);
    freshness_app::check(&|path, headers| {
        let response = server.get_with_headers(path, headers);
        assert!(response.status < 500, "{path}: {}", server.log());
        let header = |name: &str| response.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).unwrap_or_default();
        (response.status, header("ETag"), header("Last-Modified"))
    });
}
