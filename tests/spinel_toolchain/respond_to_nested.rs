//! `respond_to` arms registered from inside other code, over the native
//! HTTP server; the Ruby-lane twin is `respond_to_nested_arms.rs`.

use super::native_http;
use super::respond_to_nested_contract as contract;

#[test]
#[ignore = "requires Spinel; run in its CI lane"]
fn nested_arms_answer_what_rails_answers_natively() {
    let tree = contract::overlay().native_http_tree();
    let server = native_http::Server::start(&tree);
    let rows: Vec<serde_json::Value> = serde_json::from_str(contract::EXPECTED).expect("expected.json");
    let mut failures = Vec::new();
    for row in &rows {
        let path = row["path"].as_str().expect("path");
        let mut headers = Vec::new();
        if let Some(accept) = row["accept"].as_str() {
            headers.push(("Accept", accept));
        }
        let got = server.request("POST", path, &headers, "");
        let norm = |s: &str| s.to_ascii_lowercase().replace(' ', "");
        let want_type = norm(row["content_type"].as_str().unwrap_or(""));
        let got_type = norm(got.headers.get("content-type").map(String::as_str).unwrap_or(""));
        if got.status as u64 != row["status"].as_u64().expect("status")
            || got_type != want_type
            || got.body != row["body"].as_str().expect("body")
        {
            failures.push(format!(
                "{}: rails {} {want_type} {:?} / ours {} {got_type} {:?}",
                row["name"], row["status"], row["body"], got.status, got.body
            ));
        }
    }
    assert!(failures.is_empty(), "{} differ:\n{}\n{}", failures.len(), failures.join("\n"), server.log());
}
