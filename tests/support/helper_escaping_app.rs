//! What an app helper answers is escaped unless it is marked safe, and markup is escaped once, as in Rails.
//! The expected page is Action View 8.1.4's own, for a title of `<i>`.

use super::emit_and_run;

const HELPERS: &str = r##"module ArticlesHelper
  def p_same(text) = text
  def p_up(text) = text.upcase
  def p_interp(text) = "hi #{text}"
  def p_cond(text) = text.size > 100 ? "<b>".html_safe : text
  def p_early(text)
    return "x".html_safe if text.empty?
    text
  end
  def p_local(text)
    out = text + "!"
    out
  end
  def p_call(text) = p_same(text)
  def p_mix(text) = p_cond(p_same(text))
  def p_join(text) = [text, "a"].join(", ")
  def p_tag(text) = content_tag(:p, text)
  def p_tag_block(text) = content_tag(:p) { text }
  def p_tag_same(text) = content_tag(:p, p_same(text))
  def p_tag_attr(text) = tag.p("x", title: text, data: { a: text })
  def p_link(text) = link_to(text, "/?q=#{text}")
  def p_link_block(text) = link_to("/") { text }
  def p_mail(text) = mail_to(text, text)
  def p_hash(text) = { a: text }[:a]
  def p_each(text) = [text].map { |t| p_same(t) }.first
  def p_const(text) = %w[a b].include?(text) ? "k" : text
  def p_raw(text) = raw(text)
  def p_concat(text)
    content_tag(:div) do
      concat text
      concat tag.b("x")
    end
  end
  def p_yield = content_tag(:p) { yield }
  def h_plus(text) = "<b>".html_safe + text
  def h_shovel(text)
    out = "<b>".html_safe
    out << text
    out
  end
  def h_concat(text) = "<b>".html_safe.concat(text)
  def h_tag_plus(text) = content_tag(:b, "x") + text
  def h_tag_plus2(text) = tag.b("x") + " " + text
  def h_join(text) = safe_join([tag.b("x"), text])
  def h_plain_join(text) = [tag.b("x"), text].join
  def h_interp(text) = "<b>#{text}</b>".html_safe
  def h_ivar(text)
    parts = "".html_safe
    [text].each { |t| parts += t }
    parts
  end
  def h_link_plus(text) = link_to("a", "/") + text
  def h_capture(text) = capture { text }
  def h_format(text) = "<b>%s</b>".html_safe % text

  def q_nested(text) = content_tag(:ul) { safe_join(%w[a b].map { |x| content_tag(:li, x + text) }) }
  def q_links(text)
    links = []
    links << link_to("a", "/a")
    links << link_to(text, "/b") if text.present?
    safe_join(links, " | ")
  end
  def q_join_html(text) = [link_to("a", "/a"), content_tag(:b, text)].join(" ").html_safe
  def q_out(text)
    out = +""
    out << content_tag(:i, text)
    out << "&nbsp;"
    out.html_safe
  end
  def q_buffer(text)
    out = "".html_safe
    out << content_tag(:i, text)
    out << text
    out
  end
  def q_ternary(text) = text.blank? ? "none" : link_to(text, "/")
  def q_unless(text)
    return "-" if text.nil?
    return content_tag(:em, "empty") if text.empty?
    "#{text}!"
  end
  def q_icon(name) = content_tag(:svg, "", class: "icon-#{name}")
  def q_with_icon(text) = q_icon("x") + " " + text
  def q_with_icon2(text) = "#{q_icon("x")} #{text}".html_safe
  def q_wrap(text) = content_tag(:div, q_icon(text), class: "w")
  def q_wrap2(text) = content_tag(:div, q_with_icon(text))
  def q_attr(text) = link_to("a", "/", title: q_ternary_text(text))
  def q_ternary_text(text) = text.blank? ? "none" : text
  def q_case(text)
    case text.size
    when 0 then "zero"
    when 3 then content_tag(:b, text)
    else text
    end
  end
  def q_memo(text)
    label = text.upcase
    label = content_tag(:b, label) if text.size > 1
    label
  end
  def q_each(text)
    html = "".html_safe
    [text, "b"].each { |t| html += content_tag(:p, t) }
    html
  end
  def q_inject(text) = [text, "b"].inject("".html_safe) { |acc, t| acc + content_tag(:p, t) }
  def q_h(text) = h(text) + "<br>".html_safe
  def q_br(text) = h(text).gsub("&", "&").html_safe
  def q_simple(text) = raw("<u>") + text + raw("</u>")
  def q_num(text) = 5
  def q_nil(text) = nil
  def q_sym(text) = :"a<b"
  def q_pass(content) = content
  def q_block_tag(text, &block) = content_tag(:section, capture(&block), title: text)
  def q_or(text) = nil || text
  def q_and(text) = text && content_tag(:b, text)
  def q_presence(text) = content_tag(:b, text).presence || text
  def q_rescue(text)
    content_tag(:b, text)
  rescue StandardError
    text
  end
  def q_kw(text, label: content_tag(:b, "k")) = label + text
  def q_flat(text) = safe_join([link_to("a", "/"), text, "c"], raw("<br>"))
  def q_num_join(text) = safe_join([1, text, nil, :s], ", ")

  def r_cached(text) = Rails.cache.fetch("r_cached") { content_tag(:b, text) }
  def r_cached_text(text) = Rails.cache.fetch("r_cached_text") { text.dup }
  def r_lambda(text)
    build = -> { content_tag(:b, text) }
    text.empty? ? "" : build.call
  end
  def r_presenter(text) = TitlePresentation.new(text).render
  def r_presented_text(text) = TitlePresentation.new(text).plain
end
"##;

const PRESENTATION: &str = r##"class TitlePresentation
  def initialize(title)
    @title = title
  end

  def render = title.empty? ? nil : paragraph
  def plain = title.upcase

  private
    attr_reader :title

    def paragraph = "<p>#{ERB::Util.html_escape(title)}</p>".html_safe
end
"##;

const VIEW: &str = r##"[p_same]<%= p_same(@article.title) %>
[p_up]<%= p_up(@article.title) %>
[p_interp]<%= p_interp(@article.title) %>
[p_cond]<%= p_cond(@article.title) %>
[p_early]<%= p_early(@article.title) %>
[p_local]<%= p_local(@article.title) %>
[p_call]<%= p_call(@article.title) %>
[p_mix]<%= p_mix(@article.title) %>
[p_join]<%= p_join(@article.title) %>
[p_tag]<%= p_tag(@article.title) %>
[p_tag_block]<%= p_tag_block(@article.title) %>
[p_tag_same]<%= p_tag_same(@article.title) %>
[p_tag_attr]<%= p_tag_attr(@article.title) %>
[p_link]<%= p_link(@article.title) %>
[p_link_block]<%= p_link_block(@article.title) %>
[p_mail]<%= p_mail(@article.title) %>
[p_hash]<%= p_hash(@article.title) %>
[p_each]<%= p_each(@article.title) %>
[p_const]<%= p_const(@article.title) %>
[p_raw]<%= p_raw(@article.title) %>
[p_concat]<%= p_concat(@article.title) %>
[py]<%= p_yield { @article.title } %>
[plus]<%= h_plus(@article.title) %>
[shovel]<%= h_shovel(@article.title) %>
[concat]<%= h_concat(@article.title) %>
[tag_plus]<%= h_tag_plus(@article.title) %>
[tag_plus2]<%= h_tag_plus2(@article.title) %>
[join]<%= h_join(@article.title) %>
[plain_join]<%= h_plain_join(@article.title) %>
[interp]<%= h_interp(@article.title) %>
[ivar]<%= h_ivar(@article.title) %>
[link_plus]<%= h_link_plus(@article.title) %>
[capture]<%= h_capture(@article.title) %>
[format]<%= h_format(@article.title) %>
[view_plus]<%= "<b>".html_safe + @article.title %>
[q_nested]<%= q_nested(@article.title) %>
[q_links]<%= q_links(@article.title) %>
[q_join_html]<%= q_join_html(@article.title) %>
[q_out]<%= q_out(@article.title) %>
[q_buffer]<%= q_buffer(@article.title) %>
[q_ternary]<%= q_ternary(@article.title) %>
[q_unless]<%= q_unless(@article.title) %>
[q_with_icon]<%= q_with_icon(@article.title) %>
[q_with_icon2]<%= q_with_icon2(@article.title) %>
[q_wrap]<%= q_wrap(@article.title) %>
[q_wrap2]<%= q_wrap2(@article.title) %>
[q_attr]<%= q_attr(@article.title) %>
[q_case]<%= q_case(@article.title) %>
[q_memo]<%= q_memo(@article.title) %>
[q_each]<%= q_each(@article.title) %>
[q_inject]<%= q_inject(@article.title) %>
[q_h]<%= q_h(@article.title) %>
[q_br]<%= q_br(@article.title) %>
[q_simple]<%= q_simple(@article.title) %>
[q_num]<%= q_num(@article.title) %>
[q_nil]<%= q_nil(@article.title) %>
[q_sym]<%= q_sym(@article.title) %>
[q_or]<%= q_or(@article.title) %>
[q_and]<%= q_and(@article.title) %>
[q_presence]<%= q_presence(@article.title) %>
[q_rescue]<%= q_rescue(@article.title) %>
[q_kw]<%= q_kw(@article.title) %>
[q_flat]<%= q_flat(@article.title) %>
[q_num_join]<%= q_num_join(@article.title) %>
[pass_link]<%= q_pass(link_to("a", "/")) %>
[pass_text]<%= q_pass(@article.title) %>
[blk]<%= q_block_tag(@article.title) do %><b><%= @article.title %></b><% end %>
[view_join]<%= safe_join([q_icon("x"), @article.title]) %>
[view_tag]<%= content_tag(:p, q_icon("x")) %>
[view_tag2]<%= content_tag(:p, q_or(@article.title)) %>
[view_cond]<%= @article.title.blank? ? "a" : q_icon("x") %>
[view_link]<%= link_to q_with_icon("x"), "/" %>
[view_interp]<%= "#{q_icon("x")}" %>
[view_attr]<p title="<%= q_ternary_text(@article.title) %>"></p>
[r_cached]<%= r_cached(@article.title) %>
[r_cached_text]<%= r_cached_text(@article.title) %>
[r_lambda]<%= r_lambda(@article.title) %>
[r_presenter]<%= r_presenter(@article.title) %>
[r_presented_text]<%= r_presented_text(@article.title) %>
"##;

const WANT: &str = r##"[p_same]&lt;i&gt;
[p_up]&lt;I&gt;
[p_interp]hi &lt;i&gt;
[p_cond]&lt;i&gt;
[p_early]&lt;i&gt;
[p_local]&lt;i&gt;!
[p_call]&lt;i&gt;
[p_mix]&lt;i&gt;
[p_join]&lt;i&gt;, a
[p_tag]<p>&lt;i&gt;</p>
[p_tag_block]<p>&lt;i&gt;</p>
[p_tag_same]<p>&lt;i&gt;</p>
[p_tag_attr]<p title="&lt;i&gt;" data-a="&lt;i&gt;">x</p>
[p_link]<a href="/?q=&lt;i&gt;">&lt;i&gt;</a>
[p_link_block]<a href="/">&lt;i&gt;</a>
[p_mail]<a href="mailto:%3Ci%3E">&lt;i&gt;</a>
[p_hash]&lt;i&gt;
[p_each]&lt;i&gt;
[p_const]&lt;i&gt;
[p_raw]<i>
[p_concat]<div>&lt;i&gt;<b>x</b></div>
[py]<p>&lt;i&gt;</p>
[plus]<b>&lt;i&gt;
[shovel]<b>&lt;i&gt;
[concat]<b>&lt;i&gt;
[tag_plus]<b>x</b>&lt;i&gt;
[tag_plus2]<b>x</b> &lt;i&gt;
[join]<b>x</b>&lt;i&gt;
[plain_join]&lt;b&gt;x&lt;/b&gt;&lt;i&gt;
[interp]<b><i></b>
[ivar]&lt;i&gt;
[link_plus]<a href="/">a</a>&lt;i&gt;
[capture]&lt;i&gt;
[format]<b>&lt;i&gt;</b>
[view_plus]<b>&lt;i&gt;
[q_nested]<ul><li>a&lt;i&gt;</li><li>b&lt;i&gt;</li></ul>
[q_links]<a href="/a">a</a> | <a href="/b">&lt;i&gt;</a>
[q_join_html]<a href="/a">a</a> <b>&lt;i&gt;</b>
[q_out]<i>&lt;i&gt;</i>&nbsp;
[q_buffer]<i>&lt;i&gt;</i>&lt;i&gt;
[q_ternary]<a href="/">&lt;i&gt;</a>
[q_unless]&lt;i&gt;!
[q_with_icon]<svg class="icon-x"></svg> &lt;i&gt;
[q_with_icon2]<svg class="icon-x"></svg> <i>
[q_wrap]<div class="w"><svg class="icon-&lt;i&gt;"></svg></div>
[q_wrap2]<div><svg class="icon-x"></svg> &lt;i&gt;</div>
[q_attr]<a title="&lt;i&gt;" href="/">a</a>
[q_case]<b>&lt;i&gt;</b>
[q_memo]<b>&lt;I&gt;</b>
[q_each]<p>&lt;i&gt;</p><p>b</p>
[q_inject]<p>&lt;i&gt;</p><p>b</p>
[q_h]&lt;i&gt;<br>
[q_br]&lt;i&gt;
[q_simple]<u>&lt;i&gt;</u>
[q_num]5
[q_nil]
[q_sym]a&lt;b
[q_or]&lt;i&gt;
[q_and]<b>&lt;i&gt;</b>
[q_presence]<b>&lt;i&gt;</b>
[q_rescue]<b>&lt;i&gt;</b>
[q_kw]<b>k</b>&lt;i&gt;
[q_flat]<a href="/">a</a><br>&lt;i&gt;<br>c
[q_num_join]1, &lt;i&gt;, , s
[pass_link]<a href="/">a</a>
[pass_text]&lt;i&gt;
[blk]<section title="&lt;i&gt;"><b>&lt;i&gt;</b></section>
[view_join]<svg class="icon-x"></svg>&lt;i&gt;
[view_tag]<p><svg class="icon-x"></svg></p>
[view_tag2]<p>&lt;i&gt;</p>
[view_cond]<svg class="icon-x"></svg>
[view_link]<a href="/"><svg class="icon-x"></svg> x</a>
[view_interp]&lt;svg class=&quot;icon-x&quot;&gt;&lt;/svg&gt;
[view_attr]<p title="&lt;i&gt;"></p>
[r_cached]<b>&lt;i&gt;</b>
[r_cached_text]&lt;i&gt;
[r_lambda]<b>&lt;i&gt;</b>
[r_presenter]<p>&lt;i&gt;</p>
[r_presented_text]&lt;I&gt;
"##;

pub const SCRIPT: &str = r##"page = Views::Articles.show(Article.new(title: "<i>", body: "A body long enough."))
want = WANT_PAGE
page.split("\n").zip(want.split("\n")).each { |got, line| raise "want #{line}\ngot  #{got}" unless got == line }
raise "size" unless page.split("\n").size == want.split("\n").size
puts "helper escaping passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/helpers/articles_helper.rb", HELPERS)
        .write("app/helpers/title_presentation.rb", PRESENTATION)
        .write("app/views/articles/show.html.erb", VIEW)
}

pub fn script() -> String {
    SCRIPT.replace("WANT_PAGE", &format!("{WANT:?}"))
}
