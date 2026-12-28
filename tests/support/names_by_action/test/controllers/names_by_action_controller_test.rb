require "test_helper"

# The answers are Rails 8.1.4's.
class NamesByActionControllerTest < ActionDispatch::IntegrationTest
  test "shop catalogs" do
    get "/shop/catalogs"
    assert_response :success
    assert_includes response.body, "index 3"
  end

  test "shop catalogs 3" do
    get "/shop/catalogs/3"
    assert_response :success
    assert_includes response.body, "<p>catalog-3</p><i>catalog-3</i>"
  end

  test "shop catalogs 3 edit" do
    get "/shop/catalogs/3/edit"
    assert_response :success
    assert_includes response.body, "edit none"
  end

  test "shop widgets 4" do
    get "/shop/widgets/4"
    assert_response :success
    assert_includes response.body, "<p>widget-4</p>"
  end

  test "shop renamed show" do
    get "/shop/renamed/show"
    assert_response :success
    assert_includes response.body, "special"
  end

  test "shop memos first" do
    get "/shop/memos/first"
    assert_response :success
    assert_includes response.body, "first"
  end

  test "shop memos second" do
    get "/shop/memos/second"
    assert_response :success
    assert_includes response.body, "second two"
  end

  test "shop memos third" do
    get "/shop/memos/third"
    assert_response :success
    assert_includes response.body, "none"
  end

  test "shop gets show" do
    get "/shop/gets/show"
    assert_response :success
    assert_includes response.body, "got got"
  end

  test "shop safes show" do
    get "/shop/safes/show"
    assert_response :success
    assert_includes response.body, "safe"
  end

  test "shop safes other" do
    get "/shop/safes/other"
    assert_response :success
    assert_includes response.body, "nothing"
  end

  test "shop loud show" do
    get "/shop/loud/show"
    assert_response :success
    assert_includes response.body, "LOUD"
  end

  test "shop loud other names no class" do
    assert_raises(NameError) { get "/shop/loud/other" }
  end

  test "shop memos fourth" do
    get "/shop/memos/fourth"
    assert_response :success
    assert_includes response.body, "<p>fourth</p>"
  end

  test "products product show id 3" do
    get "/products/product/show?id=3"
    assert_response :success
    assert_includes response.body, "show 4 4"
  end

  test "products product listing action show" do
    get "/products/product/listing?action=show"
    assert_response :success
    assert_includes response.body, "listing a,b"
  end

  test "products product plain" do
    get "/products/product/plain"
    assert_response :success
    assert_includes response.body, "none ApplicationPresenter"
  end

  test "shop aliased show" do
    get "/shop/aliased/show"
    assert_response :success
    assert_includes response.body, "aliased custom"
  end

  test "shop kids show" do
    get "/shop/kids/show"
    assert_response :success
    assert_includes response.body, "inherited"
  end

  test "shop readers show" do
    get "/shop/readers/show"
    assert_response :success
    assert_includes response.body, "reader reader"
  end

  test "shop readers edit" do
    get "/shop/readers/edit"
    assert_response :success
    assert_includes response.body, "editing editing"
  end
end
