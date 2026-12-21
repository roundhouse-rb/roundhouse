//! The Spinel HTTP half of `emit_and_run::route_files`: the server built by
//! `spin build` answers the appended route files and the scope's format as
//! Rails 8.1.4 does (`support/route_files/expected.json`).

use super::native_http;
use super::route_files_contract::{EXPECTED, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn appended_route_files_and_a_scope_format_dispatch_as_rails_does_on_spinel() {
    let tree = app().native_http_tree();
    let server = native_http::Server::start(&tree);
    let expected: serde_json::Value = serde_json::from_str(EXPECTED).expect("expected.json parses");
    for (key, answer) in expected.as_object().expect("an object") {
        let (path, accept) = key.split_once('|').map_or((key.as_str(), None), |(p, a)| (p, Some(a)));
        let headers: Vec<(&str, &str)> = accept.map(|a| vec![("Accept", a)]).unwrap_or_default();
        let response = server.get_with_headers(path, &headers);
        let status = answer[0].as_u64().expect("a status") as u16;
        assert_eq!(response.status, status, "{key}: {}\n{}", response.body, server.log());
        if status == 200 {
            assert_eq!(response.body, answer[1].as_str().expect("a body"), "{key}\n{}", server.log());
        }
    }
}
