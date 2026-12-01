//! `ERB::Util.json_escape`, which ActiveSupport adds to the stdlib module: a
//! model escapes a `JSON.generate` document for a `<script>` tag. The expected
//! text is what ActiveSupport 8.1.4 answers for the same document.

pub const SOURCE: &str = r#"module ScriptData
  def self.document(id, title)
    ERB::Util.json_escape(JSON.generate({ id: id, title: title })).to_s
  end
end
"#;

pub const ASSERTIONS: &str = r#"
escaped = ScriptData.document(7, "<b>Tom & Jerry</b>\u2028\u2029\"q\" 'x'")
expected = "{\"id\":7,\"title\":\"\\u003cb\\u003eTom \\u0026 Jerry\\u003c/b\\u003e\\u2028\\u2029\\\"q\\\" 'x'\"}"
raise "json_escape differs from rails: #{escaped}" unless escaped == expected
puts "json_escape passed"
"#;
