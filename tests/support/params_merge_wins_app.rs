//! What a controller merges into `params` stands over what the request sent. The answers are Rails 8.1.4.1's. The reads
//! are shared with the Spinel lane, which has no `permit` on such a Hash.

use super::emit_and_run;

pub const READS: &str = "test/controllers/merged_reads_controller_test.rb";
pub const PERMITS: &str = "test/controllers/merged_permits_controller_test.rb";

const READ_ROUTES: &str = r####"  root "articles#index"
  get "/merged_reads/read", to: "merged_reads#read"
  get "/merged_reads/bang_values", to: "merged_reads#bang_values"
  get "/merged_reads/empty", to: "merged_reads#empty"
  get "/merged_reads/empty_var", to: "merged_reads#empty_var"
  get "/merged_reads/chained", to: "merged_reads#chained"
  get "/merged_reads/var", to: "merged_reads#var"
  get "/merged_reads/bang", to: "merged_reads#bang"
  get "/merged_reads/new_key", to: "merged_reads#new_key"
  get "/merged_reads/kept", to: "merged_reads#kept"
"####;

const READ_CONTROLLER: &str = r####"class MergedReadsController < ApplicationController
  def bang_values
    render plain: [params.merge!(z: "1").values_at(:z, :admin), params.merge!(z: "2").slice(:z).values].flatten.join(",")
  end

  def empty
    render plain: [params.merge(z: "1")[:z], params.merge(z: "1").slice(:z).values].join(",")
  end

  def empty_var
    ours = { z: "1" }
    render plain: params.merge(ours)[:z]
  end

  def chained
    ours = { z: "1", admin: "0" }
    render plain: params.merge(x: "a").merge(ours).values_at(:x, :z, :admin, :page).join(",")
  end

  def read
    render plain: params.merge(admin: "0")[:admin].to_s
  end

  def var
    ours = { admin: "0", z: "1" }
    merged = params.merge(ours)
    render plain: [merged[:admin], merged[:z], merged[:page]].join(",")
  end

  def bang
    params.merge!(admin: "0")
    render plain: params[:admin].to_s
  end

  def new_key
    render plain: params.merge(z: "1")[:z].to_s
  end

  def kept
    render plain: params.merge(z: "1")[:page].to_s
  end
end
"####;

const READ_CASES: &str = r####"require "test_helper"

class MergedReadsControllerTest < ActionDispatch::IntegrationTest
  test "bang_values" do
    get "/merged_reads/bang_values?admin=1"
    assert_equal "1,1,2", response.body
  end

  test "empty" do
    get "/merged_reads/empty"
    assert_equal "1,1", response.body
  end

  test "empty_var" do
    get "/merged_reads/empty_var"
    assert_equal "1", response.body
  end

  test "chained" do
    get "/merged_reads/chained?admin=1&page=2&title=theirs"
    assert_equal "a,1,0,2", response.body
  end

  test "read" do
    get "/merged_reads/read?admin=1&page=2&title=theirs"
    assert_equal "0", response.body
  end

  test "var" do
    get "/merged_reads/var?admin=1&page=2&title=theirs"
    assert_equal "0,1,2", response.body
  end

  test "bang" do
    get "/merged_reads/bang?admin=1&page=2&title=theirs"
    assert_equal "0", response.body
  end

  test "new_key" do
    get "/merged_reads/new_key?admin=1&page=2&title=theirs"
    assert_equal "1", response.body
  end

  test "kept" do
    get "/merged_reads/kept?admin=1&page=2&title=theirs"
    assert_equal "2", response.body
  end
end
"####;

const PERMIT_ROUTES: &str = r####"  root "articles#index"
  get "/merged_permits/p_var", to: "merged_permits#p_var"
  get "/merged_permits/splat", to: "merged_permits#splat"
  get "/merged_permits/twice", to: "merged_permits#twice"
  get "/merged_permits/handed", to: "merged_permits#handed"
  get "/merged_permits/p_bang", to: "merged_permits#p_bang"
  get "/merged_permits/p_later", to: "merged_permits#p_later"
  get "/merged_permits/p_splat", to: "merged_permits#p_splat"
  get "/merged_permits/p_helper", to: "merged_permits#p_helper"
  get "/merged_permits/p_expect", to: "merged_permits#p_expect"
  get "/merged_permits/p_new", to: "merged_permits#p_new"
  get "/merged_permits/p_defaults", to: "merged_permits#p_defaults"
"####;

const PERMIT_CONTROLLER: &str = r####"class MergedPermitsController < ApplicationController
  def splat
    ours = [{ admin: "0" }]
    render plain: params.merge(*ours).permit(:admin, :z).to_h.values.join(",")
  end

  def twice
    render plain: params.merge({ z: "a", "z" => "b", y: "c" }).permit(:z, :y).to_h.values.join(",")
  end

  def handed
    render plain: ParamsReader.new(params.merge(admin: "0")).read
  end

  def p_var
    ours = { admin: "0" }
    render plain: params.merge(ours).permit(:admin)[:admin].to_s
  end

  def p_bang
    params.merge!(admin: "0")
    render plain: params.permit(:admin)[:admin].to_s
  end

  def p_later
    merged = params.merge(admin: "0")
    render plain: merged.permit(:admin)[:admin].to_s
  end

  def p_splat
    ours = { admin: "0" }
    render plain: params.merge(**ours).permit(:admin)[:admin].to_s
  end

  def p_helper
    render plain: forced.permit(:admin)[:admin].to_s
  end

  def p_expect
    render plain: params.merge(admin: "0").expect(:admin).to_s
  end

  def p_new
    render plain: Article.new(params.merge(title: "ours").permit(:title)).title
  end

  def p_defaults
    render plain: params.with_defaults(admin: "0", z: "d").permit(:admin, :z).to_h.values.join(",")
  end

  private

  def forced
    params.merge(admin: "0")
  end
end
"####;

const READER: &str = r####"class ParamsReader
  def initialize(options)
    @options = options
  end

  def read
    [@options[:admin], @options[:page], @options.slice(:page, :admin).values].join(",")
  end
end
"####;

const PERMIT_CASES: &str = r####"require "test_helper"

class MergedPermitsControllerTest < ActionDispatch::IntegrationTest
  test "splat" do
    get "/merged_permits/splat?admin=1"
    assert_equal "0", response.body
  end

  test "twice" do
    get "/merged_permits/twice"
    assert_equal "b,c", response.body
  end

  test "handed" do
    get "/merged_permits/handed?admin=1&page=2&title=theirs"
    assert_equal "0,2,2,0", response.body
  end

  test "p_var" do
    get "/merged_permits/p_var?admin=1&page=2&title=theirs"
    assert_equal "0", response.body
  end

  test "p_bang" do
    get "/merged_permits/p_bang?admin=1&page=2&title=theirs"
    assert_equal "0", response.body
  end

  test "p_later" do
    get "/merged_permits/p_later?admin=1&page=2&title=theirs"
    assert_equal "0", response.body
  end

  test "p_splat" do
    get "/merged_permits/p_splat?admin=1&page=2&title=theirs"
    assert_equal "0", response.body
  end

  test "p_helper" do
    get "/merged_permits/p_helper?admin=1&page=2&title=theirs"
    assert_equal "0", response.body
  end

  test "p_expect" do
    get "/merged_permits/p_expect?admin=1&page=2&title=theirs"
    assert_equal "0", response.body
  end

  test "p_new" do
    get "/merged_permits/p_new?admin=1&page=2&title=theirs"
    assert_equal "ours", response.body
  end

  test "p_defaults" do
    get "/merged_permits/p_defaults?admin=1&page=2&title=theirs"
    assert_equal "1,d", response.body
  end
end
"####;

pub fn reads() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", READ_ROUTES)
        .write("app/controllers/merged_reads_controller.rb", READ_CONTROLLER)
        .write(READS, READ_CASES)
}

#[allow(dead_code)]
pub fn permits() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", PERMIT_ROUTES)
        .write("app/controllers/merged_permits_controller.rb", PERMIT_CONTROLLER)
        .write("app/models/params_reader.rb", READER)
        .write(PERMITS, PERMIT_CASES)
}
