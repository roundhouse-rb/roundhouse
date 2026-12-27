t { Px::Card.call("a", size: 2) }; t { Px::Card.call("a") { :body } }; t { Px::Card.call }; t { Px::Card.call("a", nope: 1) }
c = Px::Card.new("a")
t { c.cache(:k, 1, ttl: 5) { :v } }; t { c.fragment(1, 2) { |a, b| a + b } }
t { c.tag(:p, "x", id: 1) { "y" } }; t { c.select_tag("s", "o", multiple: true) }; t { c.select_tag("s", multiple: true) { "b" } }; t { c.select_tag("s", nope: 1) }
b = Px::Buffered.new(Px::View.new, component: c)
t { b.tag(:p, "x", id: 1) }; t { b.tag(:p) { "z" } }; t { b.select_tag("s", multiple: true) }
t { Px::Rows.new.around_row(1, sep: ";") { :b } }; t { Px::Rows.new.around_row }; t { Px::CSV.new.around_row(1) }
t { Px::Never.new { |*a, **k| [a, k] }.whatever(1, z: 2) }
t { Object.new.extend(Px::Kit).instance_eval { nope(1) } }
t { Tx::Types::TypedArray.new.new(2) { |i| i + 5 } }
