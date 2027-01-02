class UserDrop < Liquid::Drop
  def initialize(name)
    @name = name
  end

  def name = @name
  def shout = @name.upcase
end

class ListDrop < Liquid::Drop
  def each
    yield 1
    yield 2
  end
end

class MissingDrop < Liquid::Drop
  def liquid_method_missing(name) = "no #{name}"
end

module LoudFilter
  def loud(input, n = 1) = input.to_s.upcase + "!" * n
  def tagged(input) = "#{@context.registers[:tag]}#{input}"
end

class ShoutTag < Liquid::Tag
  def initialize(tag_name, markup, options)
    super
    @markup = markup.strip
  end

  def render(_context) = @markup.upcase
end

class WrapBlock < Liquid::Block
  def initialize(tag_name, markup, tokens)
    super
    @with = markup.strip
  end

  def render(context) = "<#{@with}>#{super}</#{@with}>"
end

class LiquidForms
  def show(label)
    v = begin
      yield
    rescue StandardError => e
      "#{e.class} #{e.message}"
    end
    puts "#{label}: #{v.inspect}"
  end

  def run
    r = ->(text, vars = {}) { Liquid::Template.parse(text).render(vars) }
    show("plain") { r.call("hi") }
    show("var") { r.call("Hello {{ name }}!", { "name" => "Bob" }) }
    show("missing") { r.call("[{{ nope }}]") }
    show("dot") { r.call("{{ user.name }} {{ user['age'] }}", { "user" => { "name" => "Al", "age" => 3 } }) }
    show("index") { r.call("{{ xs[0] }} {{ xs.first }} {{ xs.last }} {{ xs.size }}", { "xs" => [1, 2, 3] }) }
    show("filters") { r.call("{{ 'a b' | upcase | replace: 'A', 'z' | append: '!' }}") }
    show("strings") { r.call("{{ ' ab ' | strip | capitalize }} {{ 'abc' | truncate: 2, '' }} {{ 'a,b' | split: ',' | join: '-' }} {{ 'abc' | slice: 1, 2 }}") }
    show("escape") { r.call("{{ '<a>&' | escape }} {{ '&lt;<' | escape_once }} {{ 'a b' | url_encode }} {{ '<b>x</b>' | strip_html }}") }
    show("math") { r.call("{{ 5 | plus: 2 }} {{ 5 | minus: 2 }} {{ 5 | times: 2 }} {{ 5 | divided_by: 2 }} {{ 5 | modulo: 2 }} {{ 5.0 | divided_by: 2 }} {{ 1.26 | round: 1 }} {{ 1.2 | ceil }} {{ -3 | abs }}") }
    show("default") { r.call("{{ nope | default: 'd' }} {{ '' | default: 'e' }} {{ 'x' | default: 'f' }}") }
    show("date") { r.call("{{ d | date: '%Y-%m-%d' }}", { "d" => "2024-05-06" }) }
    show("arrays") { r.call("{{ xs | sort | join: ' ' }} {{ xs | reverse | join: ' ' }} {{ xs | uniq | size }} {{ xs | first }}", { "xs" => [3, 1, 2, 1] }) }
    show("map") { r.call("{{ xs | map: 'n' | join: ',' }} {{ xs | where: 'n', 2 | size }}", { "xs" => [{ "n" => 1 }, { "n" => 2 }] }) }
    show("if") { r.call("{% if a > 1 and b == 'x' %}yes{% elsif a %}el{% else %}no{% endif %}", { "a" => 2, "b" => "x" }) }
    show("elsif") { r.call("{% if a > 5 %}yes{% elsif a %}el{% else %}no{% endif %}", { "a" => 2 }) }
    show("unless") { r.call("{% unless a %}u{% endunless %}") }
    show("contains") { r.call("{% if 'abc' contains 'b' %}c{% endif %}{% if xs contains 2 %}d{% endif %}", { "xs" => [1, 2] }) }
    show("empty") { r.call("{% if xs == empty %}e{% endif %}{% if s == blank %}b{% endif %}", { "xs" => [], "s" => "" }) }
    show("case") { r.call("{% case x %}{% when 1, 2 %}a{% when 3 %}b{% else %}c{% endcase %}", { "x" => 2 }) }
    show("for") { r.call("{% for x in xs %}{{ forloop.index }}:{{ x }}{% unless forloop.last %},{% endunless %}{% endfor %}", { "xs" => %w[a b c] }) }
    show("for opts") { r.call("{% for x in xs limit: 2 offset: 1 reversed %}{{ x }}{% endfor %}", { "xs" => [1, 2, 3, 4] }) }
    show("for range") { r.call("{% for i in (1..3) %}{{ i }}{% endfor %}") }
    show("for else") { r.call("{% for i in xs %}{{ i }}{% else %}none{% endfor %}", { "xs" => [] }) }
    show("for hash") { r.call("{% for p in h %}{{ p[0] }}={{ p[1] }};{% endfor %}", { "h" => { "a" => 1, "b" => 2 } }) }
    show("break") { r.call("{% for i in (1..5) %}{% if i == 2 %}{% continue %}{% endif %}{% if i == 4 %}{% break %}{% endif %}{{ i }}{% endfor %}") }
    show("assign") { r.call("{% assign a = 'x' | upcase %}{{ a }}{% capture b %}[{{ a }}]{% endcapture %}{{ b }}") }
    show("increment") { r.call("{% increment n %}{% increment n %}{% decrement m %}") }
    show("cycle") { r.call("{% for i in (1..3) %}{% cycle 'a', 'b' %}{% endfor %}") }
    show("raw") { r.call("{% raw %}{{ x }}{% endraw %}{% comment %}no{% endcomment %}") }
    show("trim") { r.call("a {{- 1 -}} b {%- if true -%} c {%- endif -%} d") }
    show("tablerow") { r.call("{% tablerow i in (1..3) cols: 2 %}{{ i }}{% endtablerow %}") }
    show("nested tags") { r.call("{% for a in (1..2) %}{% for b in (1..2) %}{{ a }}{{ b }} {% endfor %}{% endfor %}") }
    show("bad tag") { r.call("{% bogus %}") }
    show("unclosed") { r.call("{% if a %}x") }
    show("bad filter") { r.call("{{ 1 | nofilter }}") }
    show("zero") { r.call("{{ 1 | divided_by: 0 }}") }
    show("errors") { t = Liquid::Template.parse("{{ 1 | divided_by: 0 }}"); t.render; t.errors.map { |e| e.class.name } }
    show("render!") { Liquid::Template.parse("{{ 1 | divided_by: 0 }}").render! }
    show("strict vars") { t = Liquid::Template.parse("{{ x }}"); t.render({}, { strict_variables: true }); t.errors.map(&:message) }
    show("strict parse") { Liquid::Template.parse("{{ a b }}", error_mode: :strict) ; "ok" }
    show("syntax") { Liquid::Template.parse("{% for %}x{% endfor %}") ; "ok" }
    show("line numbers") { Liquid::Template.parse("a\n{% bogus %}", line_numbers: true) }
    show("assigns") { t = Liquid::Template.parse("{{ a }}{{ b }}"); t.assigns["a"] = 1; t.render("b" => 2) }
    show("drop") { r.call("{{ u.name }} {{ u.shout }} {{ u.nope }}", { "u" => UserDrop.new("bo") }) }
    show("drop each") { r.call("{% for x in l %}{{ x }}{% endfor %}", { "l" => ListDrop.new }) }
    show("drop missing") { r.call("{{ m.anything }}", { "m" => MissingDrop.new }) }
    show("filter module") { Liquid::Template.parse("{{ 'a' | loud: 2 }}").render({}, filters: [LoudFilter]) }
    show("registers") { Liquid::Template.parse("{{ 'a' | tagged }}").render({}, filters: [LoudFilter], registers: { tag: "T" }) }
    Liquid::Template.register_tag("shout", ShoutTag)
    Liquid::Template.register_tag("wrap", WrapBlock)
    show("tag") { r.call("{% shout hey %}") }
    show("block") { r.call("{% wrap b %}in {{ x }}{% endwrap %}", { "x" => 1 }) }
    show("roots") { Liquid::Template.parse("{{ a }}b").root.nodelist.size }
  end
end
