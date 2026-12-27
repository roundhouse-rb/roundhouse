h = Holder.new(Tail.new)
t { h.opt(1) }; t { h.opt(1, b: 3, c: 4) }; t { h.opt(1, **{}) }; t { h.opt }
t { h.req(1, k: 2) }; t { h.req(1) }; t { h.req(1, z: 2) }; t { h.req(1, {k: 2}) }
t { h.blk(4) { |x| x + 1 } }; t { h.blk }; t { h.hash_last(1, a: 2) }; t { h.hash_last(1, {a: 2}) }; t { h.hash_last(1, "s" => 2) }
t { h.lead(9, b: 1) }; t { h.anon(1, b: 4) }; t { h.anon_blk(2) { |x| x * 5 } }; t { h.kw_only(b: 8, q: 1) }; t { h.mixed(1, b: 6) }; t { h.mixed(1, q: 6) }
t { h.named(1, b: 3) }; t { h.star(1, {z: 1}) }; t { h.star(1, z: 1) }; t { h.amp { |x| x * 2 } }
t { h.dyn(:req, 1, k: 3) }; t { h.dyn(:req, 1) }; t { h.dyn_name(1, k: 3) }; t { h.dyn_self(1, b: 3) }; t { h.resp(:opt) }; t { h.resp(:puts, true) }
g = Ghost.new(Tail.new)
t { g.opt(1, b: 2, c: 3) }; t { g.req(1) }; t { g.nope(1) }; t { g.through(1, b: 5) }; t { g.blk(2) { |x| x + 40 } }; t { g.respond_to?(:opt) }
s = SplatGhost.new(Tail.new)
t { s.opt(1, b: 2, c: 3) }; t { s.blk(2) { |x| x + 40 } }; t { s.req(1, k: 1) }; t { s.req(1) }
t { Shape.build.shown }; t { Shape.build(1) }; t { Square.build(3, tall: 4).draw("red", thick: 9) }; t { Square.make(3).draw("red") }; t { Shape.build.draw(1) }; t { Bare.build.draw(1, a: 2) }
t { LoudVoice.new.speak("a", times: 3) }; t { LoudVoice.new.shout(b: 9) }
t { CustomErr.new("x", a: 1).message }; t { KwErr.new.message }; t { KwErr.new(a: 1).message }
t { Gen.new(1, y: 2).show }; t { Gen.new(1, y: 2) { :b }.show }; t { Gen.new { 1 } }
t { Pt.at(1, 2).to_a }
t { UsesHand.new.go(1, b: 5) }; t { UsesHand.new.go }; t { UsesHand.new.str("abc", "b") { |m| m * 2 } }; t { UsesHand.new.str("abc", "b", "z") }
t { ReopenA.new.run(1, k: 2) }; t { ReopenA.new.run(1) }; t { ReopenA.create(5, z: 6) }; t { ReopenA.create }; t { ReopenA.create(q: 1) }
k = Kinds.new
t { k.arr(3) { |i| i * 2 } }; t { k.arr([1, 2]) }; t { k.hsh(5)[:a] }; t { k.hsh(capacity: 10) { |_, x| x.to_s * 2 }[:ab] }; t { k.hsh(1, 2, 3) }
t { k.set([1, 1, 2]) }; t { k.rng(1, 4, true) }; t { k.enu(3) { |y| y << 1 }.size }; t { k.laz([1, 2]) { |y, v| y << v * 3 }.to_a }; t { k.cha([1], [2]).to_a }
t { k.str("a", encoding: "UTF-8") }; t { k.tim(2020, 1, 2, in: "+09:00").to_s }; t { k.tim(2020, nope: 1) }
