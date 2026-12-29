//! `render_to_string` with the layout Rails gives it, and a `respond_to` arm for each request variant. The answers are Rails 8.1.4's.

use super::emit_and_run;

/// path, status, body
pub const ANSWERS: &[(&str, u16, &str)] = &[
    ("/dev_first", 200, "first"),
    ("/dev_blockless", 200, "any"),
    ("/xml_string", 200, "xml 1\n"),
    ("/dev_two", 200, "tab"),
    ("/dev_tpl", 200, "<html><p>tpl</p>\n</html>\n"),
    ("/dev_all", 200, "rest"),
    ("/dev_tpl?v=phone", 200, "<html><p>tpl</p>\n</html>\n"),
    ("/dev_tpl?v=tablet", 200, "tab"),
    ("/dev_tpl?v=x", 200, "<html><p>tpl</p>\n</html>\n"),
    ("/dev_all?v=phone", 200, "ph"),
    ("/dev_all?v=x", 200, "rest"),
    ("/by_action", 200, "<p>index 1</p>\n"),
    ("/by_symbol", 200, "<p>other 1</p>\n"),
    ("/by_name", 200, "<p>other 1</p>\n"),
    ("/by_template", 200, "<p>other 1</p>\n"),
    ("/with_layout", 200, "<html><p>index 1</p>\n</html>\n"),
    ("/partial", 200, "<b>a&amp;b</b>\n"),
    ("/plain_text", 200, "hi"),
    ("/bare", 200, "<html><p>bare</p>\n</html>\n"),
    ("/twice", 200, "<p>index 1</p>\n<p>other 1</p>\n"),
    ("/formats", 200, "xml 1\n"),
    ("/then_render", 200, "<html><p>index 1</p>\n</html>\n"),
    ("/then_send", 200, "{\"a\": 1}\n"),
    ("/doc", 200, "<html><p>doc</p>\n</html>\n"),
    ("/dev", 200, "<html><p>desk</p>\n</html>\n"),
    ("/dev_block", 200, "none"),
    ("/dev_inline", 200, "none"),
    ("/dev_any", 200, "none"),
    ("/doc?v=plain", 200, "<html><p>doc plain</p>\n</html>\n"),
    ("/doc?v=phone", 200, "<html><p>doc plain</p>\n</html>\n"),
    ("/doc?v=tablet", 200, "<html><p>doc plain</p>\n</html>\n"),
    ("/dev?v=plain", 200, "<html><p>desk</p>\n</html>\n"),
    ("/dev?v=phone", 200, "<html><p>phone</p>\n</html>\n"),
    ("/dev?v=tablet", 200, "<html><p>desk</p>\n</html>\n"),
    ("/dev_block?v=plain", 406, ""),
    ("/dev_block?v=phone", 200, "ph"),
    ("/dev_block?v=tablet", 406, ""),
    ("/dev_inline?v=plain", 406, ""),
    ("/dev_inline?v=phone", 200, "ph"),
    ("/dev_inline?v=tablet", 406, ""),
    ("/dev_any?v=plain", 406, ""),
    ("/dev_any?v=phone", 200, "ph"),
    ("/dev_any?v=tablet", 200, "any"),
];

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/pages_controller.rb", r##"class PagesController < ApplicationController
  before_action { @x = 1 }

  def by_action = render(plain: render_to_string(action: "index", layout: false))
  def by_symbol = render(plain: render_to_string(:other, layout: false))
  def by_name = render(plain: render_to_string("pages/other", layout: false))
  def by_template = render(plain: render_to_string(template: "pages/other", layout: false))
  def with_layout = render(plain: render_to_string(action: "index"))
  def partial = render(plain: render_to_string(partial: "shared/tag", locals: { name: "a&b" }))
  def plain_text = render(plain: render_to_string(plain: "hi"))
  def bare = render(plain: render_to_string)
  def twice = render(plain: render_to_string(action: "index", layout: false) + render_to_string(action: "other", layout: false))
  def formats = render(plain: render_to_string(action: "feed", formats: [:xml], layout: false))

  def then_render
    @html = render_to_string(partial: "shared/tag", locals: { name: "z" })
    render :index
  end

  def then_send
    data = render_to_string(action: "data", formats: [:json], layout: false)
    send_data data, filename: "f.json", type: "application/json"
  end

  def doc
    request.variant = :plain if params[:v]
  end

  def dev
    request.variant = params[:v].to_sym if params[:v]
    respond_to do |format|
      format.html
      format.json { render json: { v: request.variant } }
    end
  end

  def dev_block
    request.variant = params[:v].to_sym if params[:v]
    respond_to do |format|
      format.html do |variant|
        variant.phone { render plain: "ph" }
        variant.none { render plain: "none" }
      end
    end
  end

  def dev_inline
    request.variant = params[:v].to_sym if params[:v]
    respond_to do |format|
      format.html.phone { render plain: "ph" }
      format.html.none { render plain: "none" }
    end
  end

  def dev_any
    request.variant = params[:v].to_sym if params[:v]
    respond_to do |format|
      format.html do |variant|
        variant.any(:tablet, :phone) { render plain: "any" }
        variant.phone { render plain: "ph" }
        variant.none { render plain: "none" }
      end
    end
  end

  def dev_tpl
    request.variant = params[:v].to_sym if params[:v]
    respond_to do |format|
      format.html do |variant|
        variant.phone
        variant.tablet { render plain: "tab" }
      end
      format.json { render json: 1 }
    end
  end

  def dev_all
    request.variant = params[:v].to_sym if params[:v]
    respond_to do |format|
      format.json { render json: 1 }
      format.html.phone { render plain: "ph" }
      format.html.any { render plain: "rest" }
    end
  end

  def dev_first
    request.variant = :phone
    respond_to do |format|
      format.html { |v| v.phone { render plain: "first" } }
      format.html { |v| v.phone { render plain: "second" } }
    end
  end

  def dev_blockless
    request.variant = :phone
    respond_to do |format|
      format.html do |v|
        v.phone
        v.any { render plain: "any" }
      end
    end
  end

  def xml_string = render(plain: render_to_string(action: "feed", formats: [:xml]))

  def dev_two
    request.variant = [:tablet, :phone]
    respond_to do |format|
      format.html.phone { render plain: "ph" }
      format.html.tablet { render plain: "tab" }
    end
  end

end
"##)
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  get "/by_action", to: "pages#by_action"
  get "/by_symbol", to: "pages#by_symbol"
  get "/by_name", to: "pages#by_name"
  get "/by_template", to: "pages#by_template"
  get "/with_layout", to: "pages#with_layout"
  get "/partial", to: "pages#partial"
  get "/plain_text", to: "pages#plain_text"
  get "/bare", to: "pages#bare"
  get "/twice", to: "pages#twice"
  get "/formats", to: "pages#formats"
  get "/then_render", to: "pages#then_render"
  get "/then_send", to: "pages#then_send"
  get "/doc", to: "pages#doc"
  get "/dev", to: "pages#dev"
  get "/dev_block", to: "pages#dev_block"
  get "/dev_inline", to: "pages#dev_inline"
  get "/dev_any", to: "pages#dev_any"
  get "/dev_tpl", to: "pages#dev_tpl"
  get "/dev_all", to: "pages#dev_all"
  get "/dev_first", to: "pages#dev_first"
  get "/dev_blockless", to: "pages#dev_blockless"
  get "/xml_string", to: "pages#xml_string"
  get "/dev_two", to: "pages#dev_two"
end
"##)
        .write("app/views/layouts/application.html.erb", r##"<html><%= yield %></html>
"##)
        .write("app/views/pages/bare.html.erb", r##"<p>bare</p>
"##)
        .write("app/views/pages/data.json.erb", r##"{"a": <%= @x.to_json.html_safe %>}
"##)
        .write("app/views/pages/dev.html+phone.erb", r##"<p>phone</p>
"##)
        .write("app/views/pages/dev.html.erb", r##"<p>desk</p>
"##)
        .write("app/views/pages/dev_tpl.html.erb", r##"<p>tpl</p>
"##)
        .write("app/views/pages/doc.html+plain.erb", r##"<p>doc plain</p>
"##)
        .write("app/views/pages/doc.html.erb", r##"<p>doc</p>
"##)
        .write("app/views/pages/feed.xml.erb", r##"xml <%= @x %>
"##)
        .write("app/views/pages/index.html.erb", r##"<p>index <%= @x %></p>
"##)
        .write("app/views/pages/other.html.erb", r##"<p>other <%= @x %></p>
"##)
        .write("app/views/shared/_tag.html.erb", r##"<b><%= name %></b>
"##)
}
