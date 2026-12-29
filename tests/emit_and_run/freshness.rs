//! `freshness_app` on CRuby.

use super::freshness_app::{ANSWERS, TAGS, app};

const SCRIPT: &str = r##"
ASK = lambda do |path, extra = {}|
  env = { "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "HTTP_HOST" => "x", "REMOTE_ADDR" => "1.1.1.1", "HTTP_ACCEPT" => "text/html", "rack.input" => StringIO.new("") }
  status, headers, = Main.run_rack(env.merge(extra))
  headers = headers.to_h.transform_keys(&:downcase)
  [status.to_i, headers["etag"].to_s, headers["last-modified"].to_s]
end
OLD = "Mon, 05 Jan 2015 00:00:00 GMT"
ASK.("/seed")
held = PATHS.map do |path|
  status, tag, at = ASK.(path)
  again = [
    tag.empty? ? 0 : ASK.(path, "HTTP_IF_NONE_MATCH" => tag)[0],
    at.empty? ? 0 : ASK.(path, "HTTP_IF_MODIFIED_SINCE" => at)[0],
    at.empty? ? 0 : ASK.(path, "HTTP_IF_MODIFIED_SINCE" => OLD)[0],
    ASK.(path, "HTTP_IF_NONE_MATCH" => "\"zz\"", "HTTP_IF_MODIFIED_SINCE" => at.empty? ? OLD : at)[0]
  ]
  puts "#{path} #{status} [#{at}] #{again.inspect} #{tag}"
  [path, tag]
end
forever = ASK.("/c/forever")[1]
ann = ASK.("/u/one", "HTTP_X_USER" => "ann")[1]
puts "forever #{ASK.("/c/forever", "HTTP_IF_NONE_MATCH" => forever)[0]}"
puts "ann #{ASK.("/u/one", "HTTP_X_USER" => "ann", "HTTP_IF_NONE_MATCH" => ann)[0]} bob #{ASK.("/u/one", "HTTP_X_USER" => "bob", "HTTP_IF_NONE_MATCH" => ann)[0]}"
shared = Main.run_rack({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/c/shared", "QUERY_STRING" => "", "HTTP_HOST" => "x", "REMOTE_ADDR" => "1.1.1.1", "rack.input" => StringIO.new("") })[1].to_h.transform_keys(&:downcase)["cache-control"]
puts "shared #{shared.split(", ").sort.join(",")}"
ASK.("/change")
held.each { |path, tag| puts "after #{path} #{ASK.(path, "HTTP_IF_NONE_MATCH" => tag)[0]}" unless tag.empty? }
"##;

#[test]
fn a_page_is_fresh_when_rails_says_so() {
    let paths: Vec<&str> = ANSWERS.iter().map(|(path, ..)| *path).collect();
    let run = app().run_ruby(&format!("require \"stringio\"\nPATHS = %w[{}]\n{SCRIPT}", paths.join(" ")));
    run.assert_passes();
    let mut want: Vec<String> = ANSWERS.iter().map(|(path, at, again, _)| format!("{path} 200 [{at}] {again:?} ")).collect();
    want.extend(TAGS.iter().map(|(_, tag)| format!("] {tag}\n")));
    want.extend(["forever 304\n".to_string(), "ann 304 bob 200\n".to_string(), "shared max-age=60,public,s-maxage=30\n".to_string()]);
    want.extend(ANSWERS.iter().filter(|(_, _, again, _)| again[0] != 0).map(|(path, _, _, after)| format!("after {path} {after}\n")));
    for line in want {
        assert!(run.stdout.contains(&line), "{line}\n{}", run.stdout);
    }
}

/// Left out, one user's ETag would answer another's request.
#[test]
fn an_etag_block_no_method_can_hold_is_an_error() {
    let errors = super::emit_and_run::real_blog()
        .edit("app/controllers/articles_controller.rb", "  def index\n", "  etag { |&block| block.nil? }\n\n  def index\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("`etag` block")), "{errors:?}");
}
