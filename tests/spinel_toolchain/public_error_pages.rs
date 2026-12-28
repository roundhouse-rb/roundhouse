//! `public_error_pages_app` answered by the server `spin build` makes.

use super::native_http;
use super::public_error_pages_app::{ANSWERS, FORGED, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_error_is_answered_with_the_apps_own_page() {
    let tree = app().native_http_tree();
    let server = native_http::Server::start(&tree);
    for (path, accept, status, kind, body) in ANSWERS {
        let headers: Vec<(&str, &str)> = if accept.is_empty() { Vec::new() } else { vec![("Accept", accept)] };
        let response = server.get_with_headers(path, &headers);
        assert_eq!((response.status, response.body.as_str()), (*status, *body), "{path} {accept}\n{}", server.log());
        let sent = response.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("content-type")).map(|(_, value)| value.as_str());
        assert_eq!(sent, Some(*kind), "{path} {accept}");
    }
    for (accept, kind, body) in FORGED {
        let response = server.request("POST", "/forged", &[("Accept", accept), ("Content-Type", "application/x-www-form-urlencoded")], "a=1");
        assert_eq!((response.status, response.body.as_str()), (422, *body), "forged {accept}\n{}", server.log());
        let sent = response.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("content-type")).map(|(_, value)| value.as_str());
        assert_eq!(sent.map(str::to_lowercase), Some(kind.to_lowercase()), "forged {accept}");
    }
}
