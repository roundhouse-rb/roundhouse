# Optional coverage survey for the Rust application binding. Run the Rails oracle once for both modes.
require "fileutils"
require "open3"
require "tmpdir"
require_relative "fixtures"

def write_app(root, c)
  files = {
    "db/schema.rb" => RelationMatrix.schema(c),
    "config/routes.rb" => "Rails.application.routes.draw do\n  resources :articles, only: [:index]\nend\n",
    "config/importmap.rb" => "pin \"application\"\n",
    "app/controllers/articles_controller.rb" => c["controller"] ||
      "class ArticlesController < ActionController::Base\n  def index\n  end\nend\n",
    "app/views/articles/index.html.erb" => "<p>Articles</p>\n"
  }
  RelationMatrix.models(c).each { |name, body| files["app/models/#{name}.rb"] = body }
  files["app/services/article_filter.rb"] = c["service"] if c["service"]
  files.each do |name, body|
    path = File.join(root, name)
    FileUtils.mkdir_p(File.dirname(path))
    File.write(path, body)
  end
end

# The Rust compiler infers argument types from the generated method. Keep JSON
# scalars, arrays and null distinct, including when a single method takes all three.
def driver(c, method)
  instance = method.match?(/\Apub fn \w+\(&self\b/)
  receiver = instance ? "receiver." : "Article::"
  result = case method.lines.first
           when /-> Option<Article>/ then 'row.map(|r| format!("Article#{}", r.id))'
           when /-> Vec<Article>/ then 'row.iter().map(|r| format!("Article#{}", r.id)).collect::<Vec<_>>()'
           when /-> Vec<Vec<Note>>/
             'row.iter().map(|ns| ns.iter().map(|n| format!("Note#{}", n.id)).collect::<Vec<_>>()).collect::<Vec<_>>()'
           when /-> \(Vec<Article>, Vec<Note>\)/
             '(row.0.iter().map(|r| format!("Article#{}", r.id)).collect::<Vec<_>>(),
               row.1.iter().map(|n| format!("Note#{}", n.id)).collect::<Vec<_>>())'
           else "row"
           end
  calls = c.fetch("examples").map do |args, _|
    values = args.map { |arg| "serde_json::from_str(#{JSON.generate(JSON.generate(arg))}).unwrap()" }
    <<~RS
      #{RelationMatrix.seed(c).map { |sql| "Db::exec(#{JSON.generate(sql)});" }.join("\n")}
      #{"let receiver = Article::find(1);" if instance}
      Db::capture_sql_start();
      let row = #{receiver}#{c.fetch("name")}(#{values.join(", ")});
      let sql = Db::capture_sql_take();
      println!("{}", serde_json::json!([#{result}, sql]));
    RS
  end
  <<~RS
    use app::{db::{setup_test_db, Db}, models::Article, schema_sql::CREATE_TABLES};
    fn main() {
      setup_test_db(CREATE_TABLES);
      #{calls.join}
    }
  RS
end

# A library elsewhere in the app is insufficient. Follow the query entry
# through named scopes, helpers and service constructors to a shared call.
def shared_call?(project, article, method)
  library = File.join(project, "src/relation.rs")
  return false unless File.file?(library) && File.read(library).include?("bind_model!(crate::models::Article);")

  pending = [method]
  seen = {}
  until pending.empty?
    body = pending.pop
    next if seen[body]
    seen[body] = true
    return true if body.match?(/Article::(?:r#where|where_not|where_not_subquery|where_subquery|where_sql|where_values|where_from|order_key|order_column|group_column|_shared_relation|none|joins|left_joins|left_outer_joins|where_missing|where_associated|includes|preload)\(/)
    return true if body.include?(".notes_relation(") && body.include?(".first_or_create(")
    body.scan(/(?:Article::|Self::|self\.)(\w+)\(/).flatten.each do |name|
      helper = article[/pub fn #{name}\(.*?\n    }/m]
      pending << helper if helper&.include?("-> crate::relation::Relation<Article>")
    end
    body.scan(/(Article\w+)::new\(/).flatten.each do |class_name|
      file = class_name.gsub(/([a-z])([A-Z])/, '\1_\2').downcase
      source = File.read(File.join(project, "src/models/#{file}.rs"))
      constructor = source[/pub fn new\(.*?\n    }/m]
      pending << constructor if constructor
    end
  end
  false
end

def probe(cli, root, target, c, mode, operations)
  write_app(File.join(root, "input"), c)
  flags = mode == "off" ? ["--query-optimization=off"] : []
  out, err, status = Open3.capture3(cli, "--target", "rust", "--with-ar-shared-runtime",
                                   *flags, "input", "-o", "rust", chdir: root)
  errors = err.lines.grep(/error\[/)
  unless status.success?
    raise "unexpected CLI failure: #{out}#{err}" unless status.exitstatus == 1 && !errors.empty?
    if c.fetch("key") == "pluck-dynamic" && errors.one? &&
       errors.first.include?("error[unsupported]: dynamic_pluck not supported (rust):")
      return ["expected_diagnostic", errors.first.strip]
    end
    return ["rejected", errors.map(&:strip)]
  end
  return ["unexpected_diagnostics", errors] unless errors.empty?

  project = File.join(root, "rust")
  model = File.read(File.join(project, "src/models/article.rs"))
  method = model[/pub fn #{Regexp.escape(c.fetch("name"))}\(.*?\n    }/m]
  return ["missing_method", c.fetch("name")] unless method
  return ["ordinary", method] unless shared_call?(project, model, method)

  FileUtils.mkdir_p(File.join(project, "examples"))
  File.write(File.join(project, "examples/matrix.rs"), driver(c, method))
  # All generated packages are called app. Reuse dependencies, never the previous app.
  _, err, status = Open3.capture3("cargo", "clean", "-q", "-p", "app", "--target-dir", target, chdir: project)
  return ["build_failed", err] unless status.success?
  out, err, status = Open3.capture3("cargo", "run", "--quiet", "--target-dir", target,
                                   "--example", "matrix", chdir: project)
  unless status.success?
    state = err.include?("could not compile") ? "build_failed" : "execution_failed"
    return [state, err.lines.last(60).join]
  end

  actual = out.lines.map do |line|
    value, sql = JSON.parse(line)
    [value, sql.map { |statement| statement.split.first.upcase }]
  end
  expected = c.fetch("examples").map(&:last).zip(operations)
  return ["mismatch", { expected: expected, actual: actual }] unless actual.eql?(expected)
  ["shared", actual]
end

abort "usage: ruby rust.rb PATH_TO_ROUNDHOUSE" unless ARGV.size == 1
cli = File.realpath(ARGV.first)
reference, status = Open3.capture2(RbConfig.ruby, File.join(__dir__, "oracle.rb"), "--operations")
exit(status.exitstatus || 1) unless status.success?
operations = JSON.parse(reference)
results = {}
Dir.mktmpdir("relation-matrix") do |dir|
  target = File.join(dir, "target")
  RelationMatrix.cases.each do |c|
    key = c.fetch("key")
    results[key] = %w[off on].to_h do |mode|
      Dir.mktmpdir("app", dir) do |root|
        state, details = probe(cli, root, target, c, mode, operations.fetch(key))
        warn "#{key} #{mode}: #{state}"
        [mode, { status: state, details: details }]
      end
    end
  end
end
puts JSON.pretty_generate(results)
complete = results.all? do |key, modes|
  expected = key == "pluck-dynamic" ? "expected_diagnostic" : "shared"
  modes.values.all? { |result| result[:status] == expected }
end
exit 1 unless complete
