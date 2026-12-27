ActiveRecord::Schema.define(version: 1) do
  create_table "shops", force: :cascade do |t|
    t.string "name"
    t.integer "tier"
  end
  create_table "visits", force: :cascade do |t|
    t.bigint "shop_id"
    t.boolean "short"
    t.datetime "created_at"
  end
  create_view "shop_visits", sql_definition: <<-SQL
      SELECT visits.id AS visit_id,
      visits.shop_id,
      visits.short,
      visits.created_at,
      shops.name,
      shops.tier
     FROM (visits
       JOIN shops ON ((visits.shop_id = shops.id)))
    WHERE (shops.name <> 'closed'::text);
  SQL
  create_view "shop_totals", materialized: true, sql_definition: <<-SQL
      WITH counts(shop_id, visits_count) AS (
           SELECT visits.shop_id,
              count(*) AS visits_count
             FROM visits
            GROUP BY visits.shop_id
          )
   SELECT shops.id,
      shops.name,
      COALESCE(counts.visits_count, (0)::bigint) AS visits_count
     FROM (shops
       LEFT JOIN counts ON ((counts.shop_id = shops.id)));
  SQL
  add_index "shop_totals", ["id"], name: "index_shop_totals_on_id", unique: true
end
