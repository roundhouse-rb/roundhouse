//! A `direct` helper whose `route_for` writes one query key (Campfire's
//! `fresh_user_avatar_path`, twenty calls on its sidebar) builds its URL
//! as one interpolation after `?key=`, not through a list of pieces joined
//! with `&`. Same URL: the value encoded, a nil value dropping the query.
//! Per call, for a value with nothing to encode (Campfire's is a
//! timestamp's digits, which `url_encode` hands back as they are), one
//! object for the query, the URL, where the list made eight: measured
//! against the same helper shape with its value nil, which pays the call,
//! its options Hash and the path.

use super::emit_and_run;

const ROUTES: &str = r#"  resources :articles do
    resources :comments, only: [:create, :destroy]
  end

  direct :titled_article do |id, title, options|
    route_for :article, id, t: title
  end

  direct :sized_article do |id, options|
    route_for :article, id, size: options[:size]
  end
"#;

const SCRIPT: &str = r##"
a = Article.create!(title: "Tom & \"Jerry\" <x> é", body: "A body long enough to pass validation.")
id = a.id
title = a.title
want = "/articles/#{id}?t=" + ActionView::ViewHelpers.url_encode(title)
got = RouteHelpers.titled_article_path(id, title)
raise "FAILED: titled_article_path is #{got.inspect}, want #{want.inspect}" unless got == want
got = RouteHelpers.titled_article_path(id, nil)
raise "FAILED: a nil value kept a query: #{got.inspect}" unless got == "/articles/#{id}"
got = RouteHelpers.sized_article_path(id)
raise "FAILED: sized_article_path is #{got.inspect}" unless got == "/articles/#{id}"
got = RouteHelpers.sized_article_path(id, { size: 48 })
raise "FAILED: sized_article_path(size: 48) is #{got.inspect}" unless got == "/articles/#{id}?size=48"

per_call = lambda do |&blk|
  50.times(&blk)
  before = GC.stat(:total_allocated_objects)
  500.times(&blk)
  (GC.stat(:total_allocated_objects) - before).fdiv(500)
end
plain = "20261204123456"
raise "FAILED: url_encode copied a value with nothing to encode" unless ActionView::ViewHelpers.url_encode(plain).equal?(plain)
no_query = per_call.() { RouteHelpers.sized_article_path(id) }
query = per_call.() { RouteHelpers.titled_article_path(id, plain) }
extra = query - no_query
raise "FAILED: a one-key query costs #{extra} objects a call, want 1" unless (extra - 1).abs < 0.05
puts "one-key query ok"
"##;

#[test]
fn a_direct_helper_with_one_query_key_writes_its_url_in_one_piece() {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  resources :articles do\n    resources :comments, only: [:create, :destroy]\n  end\n",
            ROUTES,
        )
        .run_ruby(SCRIPT)
        .assert_passes();
}

const ARRAY: &str = r##"
urls = {
  [10, 20, 30] => "/articles?picked_ids%5B%5D=10&picked_ids%5B%5D=20&picked_ids%5B%5D=30",
  [10] => "/articles?picked_ids%5B%5D=10", [] => "/articles", nil => "/articles",
  ["a b", "&", "", "c"] => "/articles?picked_ids%5B%5D=a+b&picked_ids%5B%5D=%26&picked_ids%5B%5D=&picked_ids%5B%5D=c",
}
urls.each do |ids, want|
  got = RouteHelpers.articles_path(picked_ids: ids)
  raise "FAILED: articles_path(picked_ids: #{ids.inspect}) is #{got.inspect}, want #{want.inspect}" unless got == want
end
{ [10, 20] => "/articles?page=2&picked_ids%5B%5D=10&picked_ids%5B%5D=20", [] => "/articles?page=2" }.each do |ids, want|
  got = RouteHelpers.articles_path(page: 2, picked_ids: ids)
  raise "FAILED: beside another key, #{ids.inspect} is #{got.inspect}, want #{want.inspect}" unless got == want
end
{ [7] => "/articles/new?tag_ids%5B%5D=7", [7, 8] => "/articles/new?tag_ids%5B%5D=7&tag_ids%5B%5D=8", [] => "/articles/new" }.each do |ids, want|
  got = RouteHelpers.new_article_path(tag_ids: ids)
  raise "FAILED: a helper's only key, #{ids.inspect} is #{got.inspect}, want #{want.inspect}" unless got == want
end

per_call = lambda do |&blk|
  50.times(&blk)
  GC.disable
  before = GC.stat(:total_allocated_objects)
  500.times(&blk)
  (GC.stat(:total_allocated_objects) - before).fdiv(500)
ensure
  GC.enable
end
few, many = (100..101).to_a, (100..121).to_a
each_id = (per_call.() { RouteHelpers.articles_path(picked_ids: many) } - per_call.() { RouteHelpers.articles_path(picked_ids: few) }) / 20
raise "FAILED: each id of an Array key costs #{each_id} objects, want 1 (its digits)" unless (each_id - 1).abs < 0.05
puts "array key ok"
"##;

/// Campfire's sidebar links each person it lists as `rooms_directs_path(user_ids: [ user.id ])`: the key is written
/// in the URL once per id, not first in a String of its own.
#[test]
fn an_array_key_is_written_in_one_piece() {
    emit_and_run::real_blog()
        .edit(
            "app/controllers/articles_controller.rb",
            "class ArticlesController < ApplicationController\n",
            "class ArticlesController < ApplicationController\n  def picked = redirect_to(articles_path(page: 1, picked_ids: [ 1 ]))\n\n  def tagged = redirect_to(new_article_path(tag_ids: [ 1 ]))\n",
        )
        .run_ruby(ARRAY)
        .assert_passes();
}
