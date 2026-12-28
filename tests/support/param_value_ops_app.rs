//! What a request parameter answers as the list, the number or the uploaded file it holds. Expected values: Rails 8.1.4.

use super::emit_and_run;

const CONTROLLER: &str = r##"class ReturnsController < ApplicationController
  def lists
    loan = params[:loan]
    loan[:rows].map! { |row| row["copies"] = 1 if row["copies"].to_i > 1; row }
    kept = loan[:ids].dup.delete_if { |id| id == "1" }.size
    years = loan[:ids].dup.map! { Time.at(0) }.first.utc.year
    ranked = []
    start = loan[:ids].size
    loan[:ids].each.with_index(1) { |id, rank| ranked << "#{rank}#{id}" }
    loan[:ids].each.with_index(start) { |id, rank| ranked << "#{rank}#{id}" }
    render plain: [
      (loan[:ids] - ["2"]).join("+"),
      (loan[:ids] & ["2"]).join("+"),
      (loan[:ids] | ["4"]).join("+"),
      loan[:rows].map { |row| row[:copies] }.join("+"),
      ranked.join("+"),
      kept,
      years
    ].join(",")
  end

  def numbers
    render plain: [params[:loan][:count] - 2, params[:loan][:count].between?(0, 5)].join(",")
  end

  def files
    names = params[:loan][:files].map(&:original_filename)
    params[:loan][:files].each { |file| names << File.basename(file.original_filename, ".*") }
    render plain: names.join("+")
  end

  def text
    render plain: params[:loan][:files].original_filename
  rescue NoMethodError
    render plain: "raised"
  end
end
"##;

pub const SCRIPT: &str = r##"
def probe(action, params)
  c = ReturnsController.new
  c.params = { "loan" => params }
  c.process_action(action)
  c.response_body
end

file = ActionDispatch::Http::UploadedFile.new("abc", "a.txt", "text/plain")
got = [
  probe(:lists, JSON.parse('{ "ids": ["1", "2", "3"], "rows": [{ "copies": "2" }, { "copies": "1" }] }')),
  probe(:numbers, JSON.parse('{ "count": 5 }')),
  probe(:files, { "files" => [file] }),
  probe(:text, { "files" => "a.txt" })
]
want = ["1+3,2,1+2+3+4,1+1,11+22+33+31+42+53,2,1970", "3,true", "a.txt+a", "raised"]
raise got.inspect unless got == want
puts "param value ops passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    let routes: String = ["lists", "numbers", "files", "text"]
        .map(|a| format!("  post \"/returns/{a}\", to: \"returns#{a}\"\n"))
        .concat();
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &format!("  root \"articles#index\"\n{routes}"))
        .write("app/controllers/returns_controller.rb", CONTROLLER)
}
