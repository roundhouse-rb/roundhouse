//! A method whose body ends in `.html_safe` is written unescaped in a
//! template only on a receiver that has that definition: its class, a
//! subclass of it, or the module itself. Another class's method of the
//! same name is escaped, as Rails 8.1.4 escapes it. Each line of `VIEW`
//! is tagged, and `RENDERS` is what Rails 8.1.4 renders for it.

use super::emit_and_run;

pub const VIEW: &str = concat!(
    "A:<%= @article.label %>\n",
    "C:<%= @comment.label %>\n",
    "F:<%= Formatting.badge %>\n",
    "P:<%= Plain.badge %>\n",
    "U:<%= @article.tag_html %>\n",
    "X:<% x = @comment.nil? ? @article : @comment %><%= x.label %>\n",
    "Z:<% z = @comment.nil? ? @article : @comment %><%= z.tag_html %>\n",
    "B:<%= @base.label %>\n",
    "S:<%= @special.label %>\n",
    "M:<%= @mixed.label %>\n",
    "Y:<%= @article.shiny %>\n",
    "T:<%= Twin1.badge %>\n",
    "W:<%= Twin2.badge %>\n",
    "I:<%= @twin2.badge %>\n",
    "R:<%= @fronted.label %>\n",
    "E:<%= @readered.label %>\n",
    "G:<%= @delegating.label %>\n",
    "K:<% @article.body = \"<k>\" %><%= @article.body %>\n",
    "Q:<% @comment.note_html = \"<q>\" %><%= @comment.note_html %>\n",
    "N:<%= @shelf.first %>\n",
    "O:<%= Loud.badge %>\n",
    "V:<%= Fmt.badge %>\n",
    "H:<%= @recon.label %>\n",
    "L:<%= @relaid.label %>\n",
    "J:<%= content_tag(:span, @comment.label) %>\n",
    "D:<%= content_tag(:span, @article.label) %>\n",
    "w1:<%= @opted.label %>\n",
    "w2:<%= @opted2.label %>\n",
    "s1:<%= @sent.inner_label %>\n",
    "s2:<%= @sent2.inner_label %>\n",
    "c1:<%= content_tag(:p, @article.label + pluralize(1, @comment.label)) %>\n",
    "c2:<%= content_tag(:p, truncate(@article.label, length: 5)) %>\n",
    "c3:<%= content_tag(:p, truncate(@comment.label, length: 20)) %>\n",
    "c4:<%= content_tag(:p, @comment.label + truncate(\"<b>xx</b>\", length: 5)) %>\n",
    "c5:<%= content_tag(:p, pluralize(1, @article.label)) %>\n",
    "c6:<%= content_tag(:p, @article.label + truncate(\"<b>xx</b>\", length: 5)) %>\n",
    "c7:<%= @article.label + pluralize(1, @comment.label) %>\n",
    "c8:<%= link_to @article.label + pluralize(1, @comment.label), \"/x\" %>\n",
    "c9:<%= tag.p(@article.label + pluralize(1, @comment.label)) %>\n",
    "c10:<% x = @comment.nil? ? @article : @comment %><%= content_tag(:p, x.label + \"!\") %>\n",
    "i1:<%= link_to Safe.html_escape(\"<s>\"), \"/z\" %>\n",
    "i2:<%= link_to_if true, Safe.html_escape(\"<r>\"), \"/z\" %>\n",
    "f1:<% f = @article.nil? %><%= link_to_if f, @article.label + @comment.label, \"/x\" %>\n",
    "f2:<% f = @article.nil? %><%= link_to_if f, truncate(\"<b>xx</b>\", length: 5) + \"!\", \"/x\" %>\n",
    "f3:<% f = @article.nil? %><%= link_to_if f, \"<s>\".html_safe + \"<t>\", \"/x\" %>\n",
    "f4:<% f = @article.nil? %><%= link_to_if f, @article.label, \"/x\" %>\n",
    "f5:<% f = @article.nil? %><%= link_to_if f, @comment.label, \"/x\" %>\n",
    "v1:<%= Presenter.new.link %>\n",
    "v2:<%= Presenter.new.link_marked %>\n",
    "v3:<%= Presenter.new.shout %>\n",
    "v4:<%= Presenter.new.own %>\n",
    "v5:<%= Presenter.new.wrap(Linker.new) %>\n",
    "v6:<%= Presenter.new.konst %>\n",
    "v7:<%= Presenter.new.mixed %>\n",
    "v8:<%= Presenter.new.direct %>\n",
    "v9:<%= Presenter.new.wrap(Linker2.new) %>\n",
    "v10:<%= Presenter.new.fake_const %>\n",
    "v11:<%= Presenter.new.other_ctx %>\n",
    "v12:<%= Presenter.new.custom.early %>\n",
    "v13:<%= Presenter.cls %>\n",
    "v15:<%= Presenter2.new.via_override %>\n",
    "v16:<%= Presenter.new.selfy %>\n",
    "t1:<%= Presenter.new.x1 %>\nt2:<%= Presenter.new.x2 %>\nt4:<%= Presenter.new.x4 %>\nt5:<%= Presenter.new.x5 %>\nt6:<%= Presenter.new.x6 %>\nt7:<%= Presenter.new.x7 %>\nt8:<%= Presenter.new.x8 %>\nt9:<%= Presenter.new.x9 %>\n",
    "u1:<%= content_tag(:p, Presenter.new.link) %>\n",
    "u2:<%= link_to Presenter.new.link, \"/x\" %>\n",
    "u3:<%= Presenter.new.link + \"<u>\" %>\n",
    "u4:<%= \"<u>\" + Presenter.new.link %>\n",
    "u5:<%= @article.nil? ? Presenter.new.link : \"<u>\" %>\n",
    "u6:<%= raw(Presenter.new.link) %>\n",
    "u7:<%= truncate(Presenter.new.link, length: 5) %>\n",
    "y1:<%= Presenter.new.link.upcase %>\ny2:<%= Presenter.new.link.gsub(\"m\", \"z\") %>\ny3:<%= Presenter.new.link.sub(\"m\", \"z\") %>\ny4:<%= Presenter.new.link[0, 9] %>\n",
    "y5:<%= Presenter.new.link * 2 %>\ny6:<%= \"#{Presenter.new.link}\" %>\ny7:<%= \"a #{Presenter.new.link}\" %>\ny8:<%= Presenter.new.link.strip %>\n",
    "y9:<%= Presenter.new.link.dup %>\ny10:<%= Presenter.new.link.to_s %>\ny15:<%= Presenter.new.link.downcase %>\n",
    "v17:<%= Presenter.new.rooted %>\n",
    "z1:<%= Presenter.new.ovl %>\n",
    "z2:<%= ShadowAd.new.link %>\nz3:<%= Wrap::ShadowBase.new.link %>\n",
    "q12:<%= SubP2.new.one3 %>\n",
    "q13:<%= SubP3.new.one4 %>\n",
    "q14:<%= SubP4.new.one5 %>\n",
    "q15:<%= BaseP5.new.one6 %>\n",
    "q16:<%= SubP6.new.one7 %>\n",
    "q17:<%= SubP7.new.one8 %>\n",
    "q18:<%= SubP8.new.one9 %>\n",
    "q19:<%= SubP9.one10 %>\n",
    "d4:<%= BaseP4.new.one5 %>\nd5:<%= BaseP5.new.one6 %>\nd6:<%= BaseP6.new.one7 %>\nd7:<%= BaseP7.new.one8 %>\nd8:<%= BaseP8.new.one9 %>\n",
    "r1:<%= Presenter.new.o1 %>\nr2:<%= Presenter.new.o2 %>\nr3:<%= Presenter.new.o3 %>\nr4:<%= Presenter.new.o4 %>\nr5:<%= Presenter.new.o5 %>\nr6:<%= Presenter.new.o6 %>\n",
    "r7:<%= Presenter.new.o7 %>\nr8:<%= Presenter.new.o8 %>\nr9:<%= Presenter.new.o9 %>\nr10:<%= Presenter.new.o10 %>\nr11:<%= Presenter.new.o11 %>\nr12:<%= Presenter.new.o12 %>\n",
    "s1:<%= Presenter.new.n1 %>\ns2:<%= Presenter.new.n2 %>\ns3:<%= Presenter.new.n3 %>\ns5:<%= Presenter.new.n5 %>\ns6:<%= Presenter.new.n6 %>\ns7:<%= Presenter.new.n7 %>\ns8:<%= Presenter.new.n8 %>\ns9:<%= Presenter.new.n9 %>\n",
    "r13:<%= Presenter.new.o13 %>\nr14:<%= Presenter.new.o14 %>\n",
    "q1:<%= Presenter.new.p_content %>\n",
    "q2:<%= Presenter.new.p_image %>\n",
    "q3:<%= Presenter.new.p_mail %>\n",
    "q4:<%= Presenter.new.p_button %>\n",
    "q7:<%= Presenter.new.p_if %>\n",
    "q9:<%= Presenter.new.p_js %>\n",
    "q10:<%= Presenter.new.p_css %>\n",
    "q11:<%= SubPres2.new.one2 %>\n",
);

pub const RENDERS: &[&str] = &[
    "A:<b>a</b>", "C:&lt;c&gt;", "F:<s>", "P:&lt;p&gt;", "U:<u>", "X:&lt;c&gt;", "Z:<u>",
    "B:<b>", "S:&lt;x&gt;", "M:&lt;m&gt;", "Y:<y>", "T:&lt;t1&gt;", "W:<t2>", "I:&lt;i2&gt;",
    "R:&lt;f&gt;", "E:&lt;r&gt;", "G:&lt;d&gt;", "Q:&lt;q&gt;",
    "N:&lt;e&gt;", "O:&lt;o&gt;", "V:<v>", "H:&lt;cr&gt;",
    "J:<span>&lt;c&gt;</span>", "D:<span><b>a</b></span>",
    "c1:<p><b>a</b>1 &lt;c&gt;</p>", "c2:<p>&lt;b...</p>", "c3:<p>&lt;c&gt;</p>",
    "c4:<p>&lt;c&gt;&amp;lt;b...</p>", "c5:<p>1 &lt;b&gt;a&lt;/b&gt;</p>",
    "c6:<p><b>a</b>&lt;b...</p>", "c7:<b>a</b>1 &lt;c&gt;",
    "c8:<a href=\"/x\"><b>a</b>1 &lt;c&gt;</a>", "c9:<p><b>a</b>1 &lt;c&gt;</p>",
    "c10:<p>&lt;c&gt;!</p>",
    "i1:<a href=\"/z\">&lt;s&gt;</a>", "i2:<a href=\"/z\">&lt;r&gt;</a>",
    "f1:<b>a</b>&lt;c&gt;", "f2:&lt;b...!", "f3:<s>&lt;t&gt;", "f4:<b>a</b>", "f5:&lt;c&gt;",
    "v1:<a href=\"/m\">&lt;m&gt;</a>", "v2:<a href=\"/m\">&lt;m&gt;</a>", "v3:&lt;s&gt;", "v4:&lt;o&gt;",
    "v5:&lt;w&gt;", "v6:&lt;k&gt;", "v7:&lt;x&gt;", "q1:<p>&lt;x&gt;</p>", "q2:<img src=\"/assets/&lt;i&gt;", "q3:<a href=\"mailto:%3Cm%3E\">&lt;m&gt;</a>",
    "q4:&lt;form class=&quot;button_to&quot; method=&quot;post&quot; action=&quot;/b&quot;", "v16:<a href=\"/d\">&lt;d2&gt;</a>",
    "q7:<a href=\"/a\">&lt;a&gt;</a>", "q9:<script src=\"/assets/&lt;js&gt;.js\"></script>",
    "q10:<link rel=\"stylesheet\" href=\"/assets/&lt;css&gt;.css\" />", "q11:&lt;n&gt;",
    "t1:<a a___b_=\"1\" href=\"/u\">t</a>", "t2:<a data-a___b_=\"1\" href=\"/u\">t</a>", "t4:<p a___b_=\"1\">t</p>",
    "t8:<script src=\"/assets/a.js\" a___b_=\"1\"></script>", "t9:<p data-a___b_=\"1\">t</p>",
    "u1:<p><a href=\"/m\">&lt;m&gt;</a></p>", "u2:<a href=\"/x\"><a href=\"/m\">&lt;m&gt;</a></a>",
    "u3:<a href=\"/m\">&lt;m&gt;</a>&lt;u&gt;", "u4:&lt;u&gt;&lt;a href=&quot;/m&quot;&gt;&amp;lt;m&amp;gt;&lt;/a&gt;",
    "u5:&lt;u&gt;", "u6:<a href=\"/m\">&lt;m&gt;</a>", "u7:&lt;a...",
    "v17:<a href=\"/r\">&lt;r&gt;</a>", "q12:&lt;n3&gt;", "q13:&lt;n4&gt;", "q14:&lt;n5&gt;", "q15:&lt;n6&gt;", "q17:&lt;n8&gt;", "q18:&lt;n9&gt;",
    "d4:&lt;a href=&quot;/n&quot;&gt;", "d5:&lt;n6&gt;", "d6:<a href=\"/n\">&lt;n7&gt;</a>", "d7:&lt;a href=&quot;/n&quot;&gt;",
    "d8:&lt;a href=&quot;/n&quot;&gt;", "q19:&lt;n10&gt;", "z1:<a href=\"/o\">&lt;ov&gt;</a>", "z2:&lt;ad&gt;",
    "y1:&lt;A HREF=&quot;/M&quot;&gt;&amp;LT;M&amp;GT;&lt;/A&gt;", "y2:&lt;a href=&quot;/z&quot;&gt;&amp;lt;z&amp;gt;&lt;/a&gt;",
    "y3:&lt;a href=&quot;/z&quot;&gt;&amp;lt;m&amp;gt;&lt;/a&gt;", "y6:&lt;a href=&quot;/m&quot;&gt;&amp;lt;m&amp;gt;&lt;/a&gt;",
    "y7:a &lt;a href=&quot;/m&quot;&gt;&amp;lt;m&amp;gt;&lt;/a&gt;", "y8:&lt;a href=&quot;/m&quot;&gt;&amp;lt;m&amp;gt;&lt;/a&gt;",
    "y15:&lt;a href=&quot;/m&quot;&gt;&amp;lt;m&amp;gt;&lt;/a&gt;",
    "r1:<a href=\"/u?x=a&quot;&gt;&lt;b&gt;\">t</a>", "r9:<p class=\"a&quot;&gt;&lt;b&gt;\" id=\"a&quot;&gt;&lt;b&gt;\">t</p>",
    "s3:<a target=\"a&quot;&gt;&lt;b&gt;\" rel=\"a&quot;&gt;&lt;b&gt;\" href=\"/u\">t</a>",
    "s9:<a style=\"a&quot;&gt;&lt;b&gt;\" onclick=\"a&quot;&gt;&lt;b&gt;\" href=\"/u\">t</a>", "v9:&lt;w&gt;","v10:&lt;f&gt;", "v11:&lt;o2&gt;", "v12:&lt;e&gt;", "v13:&lt;c2&gt;", "v15:&lt;h&gt;", "v8:<a href=\"/d\">&lt;d&gt;</a>",
];

/// What trusting a mark too widely wrote: another class's `label`,
/// another module's `badge`, `label` on an `Article | Comment` receiver
/// (only `Article` has the marked one), and each value whose closer
/// definition shadows a marked one, unescaped, also as `content_tag`'s
/// content.
pub const ABSENT: &[&str] = &["C:<c>", "P:<p>", "X:<c>", "S:<x>", "M:<m>", "T:<t1>", "I:<i2>", "R:<g>", "R:<f>", "E:<r>", "G:<d>", "K:<k>", "Q:<q>", "N:<e>", "N:<w>", "O:<o>", "O:<t2>", "H:<cr>", "H:<b>", "L:<cr>", "L:<l>", "J:<span><c></span>", "w1:<ow>", "w1:<b>", "w2:<ow>", "w2:<b>", "s1:<d>", "s1:<il>", "s2:<d>", "s2:<il>", "c1:<p><b>a</b>1 <c></p>", "c2:<p><b", "c3:<p><c></p>", "c4:<p><c>", "c5:<p>1 <b>a</b></p>", "c6:<p><b>a</b><b...</p>", "c7:<b>a</b>1 <c>", "c8:<a href=\"/x\"><b>a</b>1 <c></a>", "c9:<p><b>a</b>1 <c></p>", "c10:<p><c>!</p>", "i1:<a href=\"/z\">&amp;", "i2:<a href=\"/z\">&amp;", "f1:<b>a</b><c>", "f2:&amp;lt;b", "f3:<s><t>", "f4:&lt;b&gt;a", "f5:<c>", "v3:<s>", "v4:<o>", "v5:<w>", "v6:<k>", "v7:<x>", "v9:<w>", "v10:<f>", "v11:<o2>", "v12:<e>", "v13:<c2>", "v15:<h>", "q11:<n>", "q4:<form", "q12:<n3>", "q13:<n4>", "q14:<n5>", "q15:<n6>", "q16:<n7>", "q16:<a", "q17:<n8>", "q18:<n9>", "q19:<n10>", "z1:&lt;a", "z1:<ov", "z2:<ad>", "z3:<a", "z3:<sb>", "y1:<A", "y2:<a", "y3:<a", "y4:<a", "y5:<a", "y6:<a", "y7:a <a", "y8:<a", "y9:<a", "y10:<a", "y15:<a", "a\"><b>", "&quot;><b>", "&quot;&gt;<b>"];

/// real-blog with `GET /probe` rendering `VIEW`:
/// - `Article#label` and `ApplicationRecord#tag_html` return html-safe
///   markup; `Comment#label` returns a plain String;
/// - `Formatting.badge` is html-safe, `Plain.badge` isn't;
/// - `content_tag(:span, …)` takes `Comment#label` and `Article#label`
///   as its content, escaping the first only;
/// - `x` and `z` are typed `Article | Comment`: `label` is marked only
///   on `Article`, so it is escaped; `tag_html` is marked on both
///   classes' parent, so it is trusted (which shows the receiver's
///   classes are known, not untyped);
/// - `Base#label` is html-safe; `Special < Base` overrides it with a
///   plain String, and so does `Plainer`, which `Mixed < Base` includes;
/// - `Labelled`, a concern `Article` includes, defines html-safe `shiny`;
/// - `Twin1`'s instance `badge` is html-safe and its `self.badge` isn't;
///   `Twin2`'s `self.badge` is html-safe and its instance `badge` isn't;
/// - `Fronted#label` is html-safe, but `Fronted` prepends `PlainFront`,
///   whose plain `label` comes first in the lookup;
/// - `Readered < Base` overrides `label` with an `attr_reader`, and
///   `Delegating < Base` with a `delegate` to an `InnerLabel`;
/// - `ApplicationRecord#note_html` is html-safe, and `Comment` overrides
///   it with an `attr_accessor`;
/// - `Base#first` is html-safe, and `Shelf < Base` includes `Enumerable`,
///   whose `first` comes first; `Loud < Twin2` extends `Quiet`, whose
///   plain `badge` answers `Loud.badge` ahead of `Twin2.badge`;
/// - `Fmt.badge` is an `extend self` module's html-safe method;
/// - `Relabel`'s `included do` block defines a plain `label` on its
///   includer: on `Recon < Base`, over `Base#label`, and on `Relaid`,
///   after `Relaid`'s own html-safe `label`. Rails 8.1.4 renders
///   `L:&lt;cr&gt;`; the emitted `Relaid` answers with its own `label`,
///   so the line only checks that neither value is written unescaped;
/// - `Opted < Base` and `Opted2 < Base` define `label` with a `delegate`
///   inside a `with_options` block, through the block's param and through
///   its implicit receiver. Rails 8.1.4 renders `&lt;ow&gt;` for both;
///   the emitted classes answer with `Base#label`, so the lines only
///   check that neither value is written unescaped;
/// - `Sent < Base` and `Sent2 < Base` make that call through `send` and
///   `public_send`, with `prefix: :inner`, over `Base#inner_label`, which
///   is html-safe. Rails 8.1.4 renders `&lt;d&gt;`; the lines check that
///   neither `<d>` nor `<il>` is written unescaped;
/// - lines `c1`–`c10` combine a marked (`Article#label`) or unmarked
///   (`Comment#label`) value with a nested `pluralize` or `truncate`, as
///   `content_tag`'s content, `link_to`'s label, `tag.p`'s content and
///   bare output: a `+` onto the marked value stays html-safe and escapes
///   the other side; `+` onto the unmarked value, or onto `label` on an
///   `Article | Comment` receiver, is escaped whole; `truncate` escapes an
///   unmarked value, and a marked one it cuts; `pluralize` drops the
///   mark;
/// - `Presenter#link` ends in `h.link_to(…)` on a view context, which
///   Rails answers html-safe, so it is written as it is (#2757); `shout`
///   ends in `h.truncate`, which isn't a safe-buffer helper, and
///   `own` calls an app class's own `link_to`, so both are escaped;
/// - `Presenter#o1`–`o14` and `n1`–`n3`, `n5`–`n9` call each listed helper through the view context with `a"><b>` in its URL,
///   name, text and every option (`class`, `id`, `data`, `method`, `confirm`, `target`, `rel`, `style`, …), as Rails
///   8.1.4 escapes them all: the page may hold that string raw nowhere, and the wrapper markup is written as it is;
/// - a reader `view…` the app overrides in a way the inherited method can't see past, by `include` (`SubP4`), `prepend`
///   (`BaseP5`), `define_method` (`SubP6`: only pinned as never unescaped, since Spinel doesn't apply a subclass's
///   `define_method` override and calls the base reader, so its text differs from Ruby's; a Spinel subset gap), `alias_method` (`SubP7`), `delegate` (`SubP8`), an optional parameter
///   (`SubP2`) or `attr_reader` (`SubP3`), leaves the inherited `one…` escaped. `d4`–`d8` call the base classes with no
///   subclass: `BaseP6`, whose only override is `define_method`, is marked (`d6`), the others are escaped because the
///   module, alias or delegate is read as a definition of the name;
/// - `SubP9 < BaseP9` extends `Ext9`, whose instance `view9` answers a class-level `view9` ahead of `BaseP9.view9`
///   (`q19`): a module's instance method counts as a definition of that name at class level, so `BaseP9.one10` isn't
///   marked either (not pinned: Rails marks it);
/// - lines `y1`–`y15` apply a String method or an interpolation to `Presenter#link`'s mark: `upcase`, `gsub`, `sub`,
///   `strip`, `downcase` and `"…#{…}"` give a plain String in Rails 8.1.4, so the markup shows as text, and the lines
///   match it exactly. `[]`, `*`, `dup` and `to_s` keep the mark in Rails; here they are escaped (safe, not Rails'
///   output; not pinned beyond that);
/// - `z1` calls `h.link_to` on `ActionController::Base.helpers` while the app defines `OverrideHelper#link_to` and
///   reopens `ActionView::Helpers::UrlHelper#link_to`, each answering a plain String. Rails 8.1.4 leaves
///   `Base.helpers` alone unless a helper is installed on `ActionController::Base` itself, and so does the emitted
///   program, which runs `ViewHelpers`: the link renders as written. (An override installed on `Base` would make
///   Rails answer the plain String; neither lane models that, with or without a mark);
/// - `z2` calls `ActiveDecorator::ViewContext.current.link_to` where the app defines that class itself (answering a
///   `Linker2`): the path names the app's method, not the framework's, so the call isn't marked and is escaped, as Rails
///   renders it. `z3` makes the same call on `ActionController::Base.helpers` from inside a module that defines its own
///   `Wrap::ActionController::Base`: Rails resolves that lexically to the app's class; the emitted program answers with
///   the real helper, so the line is only pinned as never unescaped. An app that defines `ActionController::Base.helpers`
///   itself turns the inferred mark off everywhere (it would break `v1`, so no line here; checked once by hand: escaped);
/// - `Presenter#x1`–`x9` (without `x3`) pass `a"><b>` as an attribute NAME (`link_to`, `content_tag`, `image_tag`,
///   `mail_to`, `stylesheet_link_tag`, `javascript_include_tag`, bare and under `data:`): Rails 8.1.4 and both lanes
///   write it as `a___b_`. A caller-supplied `content_tag` tag name raises `ArgumentError` there and here (not
///   rendered: it would stop the page);
/// - lines `u1`–`u7` take `Presenter#link`'s mark as `content_tag`'s content and `link_to`'s label, on the left of a
///   `+` (it stays safe; a String on the left makes the whole an escaped String), as the unmarked branch of a
///   ternary, under `raw` and under `truncate`, each as Rails 8.1.4 renders it. Known gap, shared with `.html_safe`
///   marks and not pinned: where Rails keeps the buffer (a ternary that returns it, `x || y`, a local, an explicit
///   `.to_s`) the value is escaped, so its markup shows as text: safe, but not Rails' output;
/// - `Safe.html_escape` (#1808's reduction) escapes its argument and
///   returns it html-safe; lines `i1` and `i2` take it as `link_to`'s and
///   `link_to_if`'s label, which Rails 8.1.4 shows as it is, escaped once;
/// - lines `f1` to `f5` take `link_to_if`'s false branch, which shows
///   the label as a bare `<%= %>` does: a marked value, a `truncate` or an
///   `x.html_safe`, alone or on the left of a `+`, stays as it is and the
///   `+`'s plain operand is escaped; a plain value is escaped;
/// - `ApplicationRecord#body` is html-safe, and `articles.body` is a
///   column. Rails 8.1.4 renders `K:<j>`: Active Record doesn't generate
///   a reader that a class between the model and `ActiveRecord::Base`
///   already defines. The emitted model's column reader is the one
///   called, so the line only checks that its value isn't written
///   unescaped.
pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/application_record.rb",
            "  primary_abstract_class\n",
            "  primary_abstract_class\n\n  def tag_html\n    \"<u>\".html_safe\n  end\n\n  def body\n    \"<j>\".html_safe\n  end\n\n  def note_html\n    \"<n>\".html_safe\n  end\n",
        )
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  include Labelled\n\n  validates :title, presence: true\n\n  def label\n    \"<b>a</b>\".html_safe\n  end\n",
        )
        .edit(
            "app/models/comment.rb",
            "  validates :commenter, presence: true\n",
            "  attr_accessor :note_html\n\n  validates :commenter, presence: true\n\n  def label\n    \"<c>\"\n  end\n",
        )
        .write(
            "lib/presenter.rb",
            "class Presenter\n  def h\n    ActionController::Base.helpers\n  end\n\n  def link\n    h.link_to(\"<m>\", \"/m\")\n  end\n\n  def link_marked\n    h.link_to(\"<m>\", \"/m\").html_safe\n  end\n\n  def shout\n    h.truncate(\"<s>\")\n  end\n\n  def own\n    Linker.new.link_to(\"<o>\")\n  end\n\n  def wrap(rec)\n    rec.link_to(\"<w>\")\n  end\n\n  def konst\n    Linker.link_to(\"<k>\")\n  end\n\n  def mixed\n    @t ? h.link_to(\"<m>\", \"/m\") : \"<x>\"\n  end\n\n  def direct\n    helpers.link_to(\"<d>\", \"/d\")\n  end\n\n  def p_content\n    h.content_tag(:p, \"<x>\")\n  end\n\n  def p_image\n    h.image_tag(\"<i>\")\n  end\n\n  def p_mail\n    h.mail_to(\"<m>\")\n  end\n\n  def p_button\n    h.button_to(\"<b>\", \"/b\")\n  end\n\n  def p_if\n    h.link_to_if(true, \"<a>\", \"/a\")\n  end\n\n  def p_unless\n    h.link_to_unless(false, \"<u>\", \"/u\")\n  end\n\n  def p_js\n    h.javascript_include_tag(\"<js>\")\n  end\n\n  def p_css\n    h.stylesheet_link_tag(\"<css>\")\n  end\n\n  def selfy\n    self.helpers.link_to(\"<d2>\", \"/d\")\n  end\n\n  def o1\n    h.link_to(\"t\", '/u?x=a\"><b>')\n  end\n\n  def o2\n    h.link_to(\"t\", \"/u\", class: 'a\"><b>', title: 'a\"><b>', id: 'a\"><b>')\n  end\n\n  def o3\n    h.link_to(\"t\", \"/u\", data: { x: 'a\"><b>' })\n  end\n\n  def o4\n    h.link_to_if(true, \"t\", \"/u\", class: 'a\"><b>')\n  end\n\n  def o5\n    h.mail_to(\"a@b.c\", \"t\", subject: 'a\"><b>', cc: 'a\"><b>')\n  end\n\n  def o6\n    h.mail_to('a\"><b>')\n  end\n\n  def o7\n    h.image_tag(\"i.png\", alt: 'a\"><b>', class: 'a\"><b>', title: 'a\"><b>')\n  end\n\n  def o8\n    h.image_tag('a\"><b>')\n  end\n\n  def o9\n    h.content_tag(:p, \"t\", class: 'a\"><b>', id: 'a\"><b>')\n  end\n\n  def o10\n    h.content_tag(:p, \"t\", data: { x: 'a\"><b>' })\n  end\n\n  def o11\n    h.javascript_include_tag('a\"><b>')\n  end\n\n  def o12\n    h.javascript_include_tag(\"a\", data: { x: 'a\"><b>' })\n  end\n\n  def o13\n    h.stylesheet_link_tag('a\"><b>')\n  end\n\n  def o14\n    h.stylesheet_link_tag(\"a\", media: 'a\"><b>')\n  end\n\n  def n1\n    h.link_to(\"t\", \"/u\", method: 'a\"><b>')\n  end\n\n  def n2\n    h.link_to(\"t\", \"/u\", data: { confirm: 'a\"><b>', turbo_confirm: 'a\"><b>' })\n  end\n\n  def n3\n    h.link_to(\"t\", \"/u\", target: 'a\"><b>', rel: 'a\"><b>')\n  end\n\n  def n5\n    h.link_to(\"t\", \"/u\", class: [\"x\", 'a\"><b>'])\n  end\n\n  def n6\n    h.content_tag(:p, \"t\", class: ['a\"><b>'], data: { a: { b: 'a\"><b>' } })\n  end\n\n  def n7\n    h.mail_to(\"a@b.c\", \"t\", body: 'a\"><b>')\n  end\n\n  def n8\n    h.image_tag(\"i.png\", size: 'a\"><b>')\n  end\n\n  def n9\n    h.link_to(\"t\", \"/u\", style: 'a\"><b>', onclick: 'a\"><b>')\n  end\n\n  def rooted\n    ::ActionController::Base.helpers.link_to(\"<r>\", \"/r\")\n  end\n\n  def x1\n    h.link_to(\"t\", \"/u\", 'a\"><b>' => 1)\n  end\n\n  def x2\n    h.link_to(\"t\", \"/u\", data: { 'a\"><b>' => 1 })\n  end\n\n  def x4\n    h.content_tag(:p, \"t\", 'a\"><b>' => 1)\n  end\n\n  def x5\n    h.image_tag(\"i.png\", 'a\"><b>' => 1)\n  end\n\n  def x6\n    h.mail_to(\"a@b.c\", \"t\", 'a\"><b>' => 1)\n  end\n\n  def x7\n    h.stylesheet_link_tag(\"a\", 'a\"><b>' => 1)\n  end\n\n  def x8\n    h.javascript_include_tag(\"a\", 'a\"><b>' => 1)\n  end\n\n  def x9\n    h.content_tag(:p, \"t\", data: { 'a\"><b>' => 1 })\n  end\n\n  def fake_const\n    Fake.helpers.link_to(\"<f>\")\n  end\n\n  def other_ctx\n    Other::ViewContext.current.link_to(\"<o2>\")\n  end\n\n  def custom\n    @custom = true\n    self\n  end\n\n  def h2\n    return Linker2.new if @custom\n    ActionController::Base.helpers\n  end\n\n  def early\n    h2.link_to(\"<e>\")\n  end\n\n  def self.h\n    Linker2.new\n  end\n\n  def self.cls\n    h.link_to(\"<c2>\")\n  end\n\n  def ovl\n    h.link_to(\"<ov>\", \"/o\")\n  end\n\n  def helpers\n    ActionController::Base.helpers\n  end\nend\n",
        )
        .write("lib/swap4.rb", "module Swap4\n  def view4\n    Linker2.new\n  end\nend\n")
        .write("lib/base_p4.rb", "class BaseP4\n  def view4\n    ActionController::Base.helpers\n  end\n\n  def one5\n    view4.link_to(\"<n5>\", \"/n\")\n  end\nend\n")
        .write("lib/sub_p4.rb", "class SubP4 < BaseP4\n  include Swap4\nend\n")
        .write("lib/swap5.rb", "module Swap5\n  def view5\n    Linker2.new\n  end\nend\n")
        .write("lib/base_p5.rb", "class BaseP5\n  prepend Swap5\n\n  def view5\n    ActionController::Base.helpers\n  end\n\n  def one6\n    view5.link_to(\"<n6>\", \"/n\")\n  end\nend\n")
        .write("lib/base_p6.rb", "class BaseP6\n  def view6\n    ActionController::Base.helpers\n  end\n\n  def one7\n    view6.link_to(\"<n7>\", \"/n\")\n  end\nend\n")
        .write("lib/sub_p6.rb", "class SubP6 < BaseP6\n  define_method(:view6) { Linker2.new }\nend\n")
        .write("lib/base_p7.rb", "class BaseP7\n  def view7\n    ActionController::Base.helpers\n  end\n\n  def one8\n    view7.link_to(\"<n8>\", \"/n\")\n  end\nend\n")
        .write("lib/sub_p7.rb", "class SubP7 < BaseP7\n  def other\n    Linker2.new\n  end\n\n  alias_method :view7, :other\nend\n")
        .write("lib/base_p8.rb", "class BaseP8\n  def view8\n    ActionController::Base.helpers\n  end\n\n  def one9\n    view8.link_to(\"<n9>\", \"/n\")\n  end\nend\n")
        .write("lib/sub_p8.rb", "class SubP8 < BaseP8\n  delegate :view8, to: :inner\n\n  def inner\n    Viewer8.new\n  end\nend\n")
        .write("lib/base_p9.rb", "class BaseP9\n  def self.view9\n    ActionController::Base.helpers\n  end\n\n  def self.one10\n    view9.link_to(\"<n10>\", \"/n\")\n  end\nend\n")
        .write("lib/ext9.rb", "module Ext9\n  def view9\n    Linker2.new\n  end\nend\n")
        .write("lib/sub_p9.rb", "class SubP9 < BaseP9\n  extend Ext9\nend\n")
        .write("lib/viewer8.rb", "class Viewer8\n  def view8\n    Linker2.new\n  end\nend\n")
        .write("lib/base_p2.rb", "class BaseP2\n  def view2\n    ActionController::Base.helpers\n  end\n\n  def one3\n    view2.link_to(\"<n3>\")\n  end\nend\n")
        .write("lib/sub_p2.rb", "class SubP2 < BaseP2\n  def view2(_unused = nil)\n    Linker2.new\n  end\nend\n")
        .write("lib/base_p3.rb", "class BaseP3\n  def view3\n    ActionController::Base.helpers\n  end\n\n  def one4\n    view3.link_to(\"<n4>\")\n  end\nend\n")
        .write("lib/sub_p3.rb", "class SubP3 < BaseP3\n  attr_reader :view3\n\n  def initialize\n    @view3 = Linker2.new\n  end\nend\n")
        .write("lib/base_pres.rb", "class BasePres\n  def view\n    ActionController::Base.helpers\n  end\n\n  def one2\n    view.link_to(\"<n>\")\n  end\nend\n")
        .write("app/helpers/override_helper.rb", "module OverrideHelper\n  def link_to(*_args)\n    \"<ov1>\"\n  end\nend\n")
        .write("lib/patch_url_helper.rb", "module ActionView\n  module Helpers\n    module UrlHelper\n      def link_to(*_args)\n        \"<ov2>\"\n      end\n    end\n  end\nend\n")
        .write("lib/sub_pres2.rb", "class SubPres2 < BasePres\n  def view\n    Linker2.new\n  end\nend\n")
        .write("lib/active_decorator.rb", "module ActiveDecorator\n  class ViewContext\n    def self.current\n      Linker2.new\n    end\n  end\nend\n")
        .write("lib/shadow_ad.rb", "class ShadowAd\n  def link\n    ActiveDecorator::ViewContext.current.link_to(\"<ad>\", \"/a\")\n  end\nend\n")
        .write("lib/wrap.rb", "module Wrap\n  module ActionController\n    class Base\n      def self.helpers\n        Linker2.new\n      end\n    end\n  end\n\n  class ShadowBase\n    def link\n      ActionController::Base.helpers.link_to(\"<sb>\", \"/s\")\n    end\n  end\nend\n")
        .write("lib/fake.rb", "class Fake\n  def self.helpers\n    Linker2.new\n  end\nend\n")
        .write("lib/other.rb", "module Other\n  class ViewContext\n    def self.current\n      Linker2.new\n    end\n  end\nend\n")
        .write("lib/presenter2.rb", "class Presenter2\n  def view_context\n    Linker2.new\n  end\n\n  def via_override\n    view_context.link_to(\"<h>\")\n  end\nend\n")
        .write("lib/linker2.rb", "class Linker2\n  def link_to(s, url = nil)\n    s\n  end\nend\n")
        .write("lib/linker.rb", "class Linker\n  def self.link_to(s)\n    s\n  end\n\n  def link_to(s)\n    s\n  end\nend\n")
        .write("lib/safe.rb", "module Safe\n  def self.html_escape(s)\n    s.gsub(\"<\", \"&lt;\").gsub(\">\", \"&gt;\").html_safe\n  end\nend\n")
        .write("lib/formatting.rb", "module Formatting\n  def self.badge\n    \"<s>\".html_safe\n  end\nend\n")
        .write("lib/plain.rb", "module Plain\n  def self.badge\n    \"<p>\"\n  end\nend\n")
        .write("lib/base.rb", "class Base\n  def label\n    \"<b>\".html_safe\n  end\n\n  def first\n    \"<w>\".html_safe\n  end\n\n  def inner_label\n    \"<il>\".html_safe\n  end\nend\n")
        .write("lib/special.rb", "class Special < Base\n  def label\n    \"<x>\"\n  end\nend\n")
        .write("lib/plainer.rb", "module Plainer\n  def label\n    \"<m>\"\n  end\nend\n")
        .write("lib/mixed.rb", "class Mixed < Base\n  include Plainer\nend\n")
        .write("lib/twin1.rb", "module Twin1\n  def self.badge\n    \"<t1>\"\n  end\n\n  def badge\n    \"<i1>\".html_safe\n  end\nend\n")
        .write("lib/twin2.rb", "class Twin2\n  def self.badge\n    \"<t2>\".html_safe\n  end\n\n  def badge\n    \"<i2>\"\n  end\nend\n")
        .write("lib/plain_front.rb", "module PlainFront\n  def label\n    \"<f>\"\n  end\nend\n")
        .write("lib/fronted.rb", "class Fronted\n  prepend PlainFront\n\n  def label\n    \"<g>\".html_safe\n  end\nend\n")
        .write("lib/readered.rb", "class Readered < Base\n  attr_reader :label\n\n  def initialize\n    @label = \"<r>\"\n  end\nend\n")
        .write("lib/inner_label.rb", "class InnerLabel\n  def label\n    \"<d>\"\n  end\nend\n")
        .write("lib/delegating.rb", "class Delegating < Base\n  delegate :label, to: :inner\n\n  def inner\n    InnerLabel.new\n  end\nend\n")
        .write("lib/shelf.rb", "class Shelf < Base\n  include Enumerable\n\n  def each\n    yield \"<e>\"\n  end\nend\n")
        .write("lib/quiet.rb", "module Quiet\n  def badge\n    \"<o>\"\n  end\nend\n")
        .write("lib/loud.rb", "class Loud < Twin2\n  extend Quiet\nend\n")
        .write("lib/fmt.rb", "module Fmt\n  extend self\n\n  def badge\n    \"<v>\".html_safe\n  end\nend\n")
        .write("app/models/concerns/relabel.rb", "module Relabel\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"<cr>\"\n    end\n  end\nend\n")
        .write("lib/recon.rb", "class Recon < Base\n  include Relabel\nend\n")
        .write("lib/relaid.rb", "class Relaid\n  def label\n    \"<l>\".html_safe\n  end\n\n  include Relabel\nend\n")
        .write("lib/inner_ow.rb", "class InnerOw\n  def label\n    \"<ow>\"\n  end\nend\n")
        .write("lib/opted.rb", "class Opted < Base\n  with_options to: :inner do |o|\n    o.delegate :label\n  end\n\n  def inner\n    InnerOw.new\n  end\nend\n")
        .write("lib/sent.rb", "class Sent < Base\n  send(:with_options, prefix: :inner) { |o| o.delegate :label, to: :x }\n\n  def x\n    InnerLabel.new\n  end\nend\n")
        .write("lib/sent2.rb", "class Sent2 < Base\n  public_send(:with_options, prefix: :inner) { |o| o.delegate :label, to: :x }\n\n  def x\n    InnerLabel.new\n  end\nend\n")
        .write("lib/opted2.rb", "class Opted2 < Base\n  with_options to: :inner do\n    delegate :label\n  end\n\n  def inner\n    InnerOw.new\n  end\nend\n")
        .write("app/models/concerns/labelled.rb", "module Labelled\n  extend ActiveSupport::Concern\n\n  def shiny\n    \"<y>\".html_safe\n  end\nend\n")
        .write(
            "app/controllers/probes_controller.rb",
            "class ProbesController < ApplicationController\n  def show\n    @article = Article.new\n    @comment = Comment.new\n    @base = Base.new\n    @special = Special.new\n    @mixed = Mixed.new\n    @twin2 = Twin2.new\n    @fronted = Fronted.new\n    @readered = Readered.new\n    @delegating = Delegating.new\n    @shelf = Shelf.new\n    @recon = Recon.new\n    @relaid = Relaid.new\n    @opted = Opted.new\n    @opted2 = Opted2.new\n    @sent = Sent.new\n    @sent2 = Sent2.new\n  end\nend\n",
        )
        .write(
            "app/controllers/html_probes_controller.rb",
            "class HtmlProbesController < ApplicationController\n  def link\n    render html: Presenter.new.link\n  end\n\n  def own\n    render html: Presenter.new.own\n  end\n\n  def shout\n    render html: Presenter.new.shout\n  end\nend\n",
        )
        .write("app/views/probes/show.html.erb", VIEW)
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/probe\", to: \"probes#show\", as: :probe\n  get \"/html_probe/link\", to: \"html_probes#link\"\n  get \"/html_probe/own\", to: \"html_probes#own\"\n  get \"/html_probe/shout\", to: \"html_probes#shout\"\n")
}

/// A minitest integration test asserting each of `RENDERS`, and none of
/// `ABSENT`, in the probe's body.
pub fn integration_test() -> String {
    let mut asserts = String::new();
    for r in RENDERS {
        asserts.push_str(&format!("    assert_includes response.body, {}\n", ruby_str(r)));
    }
    for a in ABSENT {
        asserts.push_str(&format!("    refute_includes response.body, {}\n", ruby_str(a)));
    }
    // `render html:` in a controller doesn't read an inferred mark (its rewrite only peels an explicit `.html_safe`), so
    // a presenter's link is escaped there where Rails writes it as it is: safe, not Rails' output, and not pinned beyond
    // that. The unmarked methods are escaped, as in Rails.
    let html = concat!(
        "    get \"/html_probe/link\"\n    refute_includes response.body, \"<a href=\\\"/m\\\">\"\n",
        "    get \"/html_probe/own\"\n    assert_includes response.body, \"&lt;o&gt;\"\n    refute_includes response.body, \"<o>\"\n",
        "    get \"/html_probe/shout\"\n    assert_includes response.body, \"&lt;s&gt;\"\n    refute_includes response.body, \"<s>\"\n",
    );
    format!(
        "require \"test_helper\"\n\nclass ProbesControllerTest < ActionDispatch::IntegrationTest\n  test \"html safe methods by owner\" do\n    get probe_url\n    assert_response :success\n{asserts}{html}  end\nend\n"
    )
}

/// The same checks as a script, for the Spinel binary.
pub fn render_script() -> String {
    let mut script = String::from(concat!(
        "Db.configure(\":memory:\")\n",
        "Schema.statements.each { |sql| Db.exec(sql) }\n",
        "ActiveRecord.adapter = SqliteAdapter\n",
        "controller = ProbesController.new\n",
        "controller.request_method = \"GET\"\n",
        "controller.process_action(:show)\n",
        "body = controller.body\n",
    ));
    for r in RENDERS {
        script.push_str(&format!("raise \"missing \" + {0} + \" in \" + body unless body.include?({0})\n", ruby_str(r)));
    }
    for a in ABSENT {
        script.push_str(&format!("raise \"unexpected \" + {0} + \" in \" + body if body.include?({0})\n", ruby_str(a)));
    }
    script.push_str("puts \"html safe owners rendered\"\n");
    script
}

fn ruby_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}
