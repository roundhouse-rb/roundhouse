SHOW = ->(value) { value.is_a?(Date) ? value.to_s : value.strftime("%Y-%m-%d %H:%M:%S.%L %z") }
LINES = Item.answers.map { |value| SHOW.call(value) }
item = Item.seed
LINES << SHOW.call(item.month_before) << SHOW.call(item.two_hours_on) << Item.within.inspect
LINES << SHOW.call(Item.month_back)
LINES << [Item.within_before, Item.from_day, Item.found, Item.on_day, Item.at_time].inspect
Item.compared_around.each { |answers| LINES << answers.inspect }
Item.compared_apart.each { |answers| LINES << answers.inspect }
LINES << [item.due?, item.same?, Item.find_by(name: "before").due?, Item.find_by(name: "before").same?, Item.through_all].inspect
LINES << Item.on_days.inspect
