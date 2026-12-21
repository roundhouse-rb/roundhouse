class ItemsController < ApplicationController
  def index
    respond_to do |format|
      format.json { render plain: "index:json" }
      format.html { render plain: "index:html" }
    end
  end

  def show
    respond_to do |format|
      format.json { render plain: "show:#{params[:id]}:json" }
      format.html { render plain: "show:#{params[:id]}:html" }
    end
  end

  def feed
    render plain: "feed:#{params[:format]}"
  end

  def links
    render plain: [api_v1_items_path, api_v1_item_path(5), api_v1_plain_path, api_v1_feed_path, order_path].join("|")
  end

  def zero = render(plain: "zero")
  def first = render(plain: "first")
  def second = render(plain: "second")
  def third = render(plain: "third")
end
