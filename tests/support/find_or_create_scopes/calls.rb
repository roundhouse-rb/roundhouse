LINES = []
def shown(r) = [r.name.to_s, r.owner_id.to_s, r.views.to_s, r.status.to_s, r.code.to_s, r.persisted?.to_s].join(",")
o = Owner.create!(name: "o", token: "tk")
LINES << "receiverless: " + begin; shown(Thing.receiverless(o, "nreceiverless")) + " " + shown(Thing.receiverless(o, "nreceiverless")) + " of " + Thing.where(name: "nreceiverless").count.to_s; rescue => e; e.class.name; end
LINES << "called_values: " + begin; shown(Thing.called_values(o, "ncalled_values")) + " " + shown(Thing.called_values(o, "ncalled_values")) + " of " + Thing.where(name: "ncalled_values").count.to_s; rescue => e; e.class.name; end
LINES << "called_key: " + begin; shown(Thing.called_key(o, "ncalled_key")) + " " + shown(Thing.called_key(o, "ncalled_key")) + " of " + Thing.where(name: "ncalled_key").count.to_s; rescue => e; e.class.name; end
LINES << "block_local: " + begin; shown(Thing.block_local(o, "nblock_local")) + " " + shown(Thing.block_local(o, "nblock_local")) + " of " + Thing.where(name: "nblock_local").count.to_s; rescue => e; e.class.name; end
LINES << "listed: " + begin; shown(Thing.listed(o, "nlisted")) + " " + shown(Thing.listed(o, "nlisted")) + " of " + Thing.where(name: "nlisted").count.to_s; rescue => e; e.class.name; end
LINES << "listed_block: " + begin; shown(Thing.listed_block(o, "nlisted_block")) + " " + shown(Thing.listed_block(o, "nlisted_block")) + " of " + Thing.where(name: "nlisted_block").count.to_s; rescue => e; e.class.name; end
LINES << "listed_new: " + begin; shown(Thing.listed_new(o, "nlisted_new")) + " " + shown(Thing.listed_new(o, "nlisted_new")) + " of " + Thing.where(name: "nlisted_new").count.to_s; rescue => e; e.class.name; end
LINES << "deep: " + begin; shown(Thing.deep(o, "ndeep")) + " " + shown(Thing.deep(o, "ndeep")) + " of " + Thing.where(name: "ndeep").count.to_s; rescue => e; e.class.name; end
LINES << "found: " + begin; shown(Thing.found(o, "nfound")) + " " + shown(Thing.found(o, "nfound")) + " of " + Thing.where(name: "nfound").count.to_s; rescue => e; e.class.name; end
LINES << "unsaved: " + begin; shown(Thing.unsaved(o, "nunsaved")) + " " + shown(Thing.unsaved(o, "nunsaved")) + " of " + Thing.where(name: "nunsaved").count.to_s; rescue => e; e.class.name; end
LINES << "scoped: " + begin; shown(Thing.scoped(o, "nscoped")) + " " + shown(Thing.scoped(o, "nscoped")) + " of " + Thing.where(name: "nscoped").count.to_s; rescue => e; e.class.name; end
LINES << "under_record: " + begin; shown(Thing.under_record(o, "nunder_record")) + " " + shown(Thing.under_record(o, "nunder_record")) + " of " + Thing.where(name: "nunder_record").count.to_s; rescue => e; e.class.name; end
LINES << "under_list: " + begin; shown(Thing.under_list(o, "nunder_list")) + " " + shown(Thing.under_list(o, "nunder_list")) + " of " + Thing.where(name: "nunder_list").count.to_s; rescue => e; e.class.name; end
LINES << "normalized: " + begin; shown(Thing.normalized(o, "nnormalized")) + " " + shown(Thing.normalized(o, "nnormalized")) + " of " + Thing.where(name: "nnormalized").count.to_s; rescue => e; e.class.name; end
LINES << "normalized_list: " + begin; shown(Thing.normalized_list(o, "nnormalized_list")) + " " + shown(Thing.normalized_list(o, "nnormalized_list")) + " of " + Thing.where(name: "nnormalized_list").count.to_s; rescue => e; e.class.name; end
LINES << "by_id: " + begin; shown(Thing.by_id(o, "nby_id")) + " " + shown(Thing.by_id(o, "nby_id")) + " of " + Thing.where(name: "nby_id").count.to_s; rescue => e; e.class.name; end
LINES << "cast: " + begin; shown(Thing.cast(o, "ncast")) + " " + shown(Thing.cast(o, "ncast")) + " of " + Thing.where(name: "ncast").count.to_s; rescue => e; e.class.name; end
LINES << "either: " + begin; shown(Thing.either(o, "neither")) + " " + shown(Thing.either(o, "neither")) + " of " + Thing.where(name: "neither").count.to_s; rescue => e; e.class.name; end
LINES << "either_kept: " + begin; shown(Thing.either_kept(o, "neither_kept")) + " " + shown(Thing.either_kept(o, "neither_kept")) + " of " + Thing.where(name: "neither_kept").count.to_s; rescue => e; e.class.name; end
LINES << "either_as_the_owner: " + begin; shown(Thing.either_as_the_owner(o, "neither_as_the_owner")) + " " + shown(Thing.either_as_the_owner(o, "neither_as_the_owner")) + " of " + Thing.where(name: "neither_as_the_owner").count.to_s; rescue => e; e.class.name; end
LINES << "either_unowned: " + begin; shown(Thing.either_unowned(o, "neither_unowned")) + " " + shown(Thing.either_unowned(o, "neither_unowned")) + " of " + Thing.where(name: "neither_unowned").count.to_s; rescue => e; e.class.name; end
LINES << "either_coded: " + begin; shown(Thing.either_coded(o, "neither_coded")) + " " + shown(Thing.either_coded(o, "neither_coded")) + " of " + Thing.where(name: "neither_coded").count.to_s; rescue => e; e.class.name; end
LINES << "either_coded token: #{Thing.find_by(name: "neither_coded").owner_token}"
note = o.either_note("b")
LINES << "either on a polymorphic list: #{note.subject_type} #{note.subject_id} #{note.views} #{o.either_note("b").id == note.id}"
LINES << "merged: " + begin; shown(Thing.merged(o, "nmerged")) + " " + shown(Thing.merged(o, "nmerged")) + " of " + Thing.where(name: "nmerged").count.to_s; rescue => e; e.class.name; end
LINES << "list: " + begin; shown(Thing.list(o, "nlist")) + " " + shown(Thing.list(o, "nlist")) + " of " + Thing.where(name: "nlist").count.to_s; rescue => e; e.class.name; end
LINES << "one_of_list: " + begin; shown(Thing.one_of_list(o, "none_of_list")) + " " + shown(Thing.one_of_list(o, "none_of_list")) + " of " + Thing.where(name: "none_of_list").count.to_s; rescue => e; e.class.name; end
LINES << "range: " + begin; shown(Thing.range(o, "nrange")) + " " + shown(Thing.range(o, "nrange")) + " of " + Thing.where(name: "nrange").count.to_s; rescue => e; e.class.name; end
LINES << "qualified: " + begin; shown(Thing.qualified(o, "nqualified")) + " " + shown(Thing.qualified(o, "nqualified")) + " of " + Thing.where(name: "nqualified").count.to_s; rescue => e; e.class.name; end
LINES << "negated: " + begin; shown(Thing.negated(o, "nnegated")) + " " + shown(Thing.negated(o, "nnegated")) + " of " + Thing.where(name: "nnegated").count.to_s; rescue => e; e.class.name; end
LINES << "twice: " + begin; shown(Thing.twice(o, "ntwice")) + " " + shown(Thing.twice(o, "ntwice")) + " of " + Thing.where(name: "ntwice").count.to_s; rescue => e; e.class.name; end
LINES << "given_again: " + begin; shown(Thing.given_again(o, "ngiven_again")) + " " + shown(Thing.given_again(o, "ngiven_again")) + " of " + Thing.where(name: "ngiven_again").count.to_s; rescue => e; e.class.name; end
LINES << "written_out: " + begin; shown(Thing.written_out(o, "nwritten_out")) + " " + shown(Thing.written_out(o, "nwritten_out")) + " of " + Thing.where(name: "nwritten_out").count.to_s; rescue => e; e.class.name; end
LINES << "ordered: " + begin; shown(Thing.ordered(o, "nordered")) + " " + shown(Thing.ordered(o, "nordered")) + " of " + Thing.where(name: "nordered").count.to_s; rescue => e; e.class.name; end
LINES << "block_scoped: " + begin; shown(Thing.block_scoped(o, "nblock_scoped")) + " " + shown(Thing.block_scoped(o, "nblock_scoped")) + " of " + Thing.where(name: "nblock_scoped").count.to_s; rescue => e; e.class.name; end
LINES << "block_unused: " + begin; shown(Thing.block_unused(o, "nblock_unused")) + " " + shown(Thing.block_unused(o, "nblock_unused")) + " of " + Thing.where(name: "nblock_unused").count.to_s; rescue => e; e.class.name; end
LINES << "block_nested: " + begin; shown(Thing.block_nested(o, "nblock_nested")) + " " + shown(Thing.block_nested(o, "nblock_nested")) + " of " + Thing.where(name: "nblock_nested").count.to_s; rescue => e; e.class.name; end
LINES << "block_or: " + begin; shown(Thing.block_or(o, "nblock_or")) + " " + shown(Thing.block_or(o, "nblock_or")) + " of " + Thing.where(name: "nblock_or").count.to_s; rescue => e; e.class.name; end
kept = Owner.create!(name: "h")
Thing.create!(owner: kept, name: "h0")
held = Owner.with_things(kept.id)
before = held.things.to_a.size
Thing.listed(held, "h1")
Thing.under_list(held, "h2")
LINES << "a loaded list: #{before} #{held.things.to_a.size} #{held.things.size} #{held.things.count}"
held.things.first.views = 77
Thing.listed_block(held, "h3")
LINES << "a change not saved: #{held.things.map { |t| t.views.to_s }.join(",")}"
LINES << "the list read on: #{Thing.ids_of(held).size} #{Thing.names_of(held).join(",")} #{held.things.last.name}"
fresh = Owner.with_things(kept.id)
Thing.under_list(fresh, "h4")
LINES << "a list not read yet: #{fresh.things.map { |t| t.name }.join(",")}"
LINES << "a batch: #{Thing.batch_sizes(kept).join(",")}"
