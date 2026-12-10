use super::emit_and_run;

#[test]
fn request_put_predicate_runs_in_emitted_cruby() {
    let run = emit_and_run::real_blog().run_ruby(
        r#"request = ActionDispatch::Request.new("REQUEST_METHOD" => "GET")
raise "GET request matched PUT" if request.put?
request = ActionDispatch::Request.new("REQUEST_METHOD" => "PUT")
raise "PUT request did not match" unless request.put?
raise "PUT request matched GET" if request.get?
request = ActionDispatch::Request.new("REQUEST_METHOD" => "put")
raise "lowercase method matched PUT" if request.put?
puts "ActionDispatch::Request#put? passed"
"#,
    );
    run.assert_passes();
    assert!(run.stdout.contains("ActionDispatch::Request#put? passed"));
}

#[test]
fn request_raw_post_reads_raw_body_without_moving_body_cursor_in_emitted_cruby() {
    let run = emit_and_run::real_blog().run_ruby(
        r#"require "stringio"

req = ActionDispatch::Request.new("RAW_POST_DATA" => '{"ok":true}')
raise "RAW_POST_DATA mismatch: #{req.raw_post.inspect}" unless req.raw_post == '{"ok":true}'
raise "body after raw_post mismatch" unless req.body.read == '{"ok":true}'

req2 = ActionDispatch::Request.new({})
req2.body = "hello world"
raise "partial body read mismatch" unless req2.body.read(5) == "hello"
raise "raw_post moved or truncated: #{req2.raw_post.inspect}" unless req2.raw_post == "hello world"
raise "body cursor moved: #{req2.body.read.inspect}" unless req2.body.read == " world"

req3 = ActionDispatch::Request.new("rack.input" => StringIO.new("from rack"))
raise "rack.input raw_post mismatch" unless req3.raw_post == "from rack"
raise "rack.input body mismatch" unless req3.body.read == "from rack"
raise "rack.input raw_post after body mismatch" unless req3.raw_post == "from rack"

req4 = ActionDispatch::Request.new({})
raise "empty raw_post mismatch" unless req4.raw_post == ""

puts "ActionDispatch::Request#raw_post passed"
"#,
    );
    run.assert_passes();
    assert!(run.stdout.contains("ActionDispatch::Request#raw_post passed"));
}
