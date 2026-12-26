# frozen_string_literal: true
# CRuby/JRuby fast paths for `ActionDispatch::Router`:
#
# 1. `decode_capture`: an ASCII-only string without a `%` decodes to its own
#    bytes as UTF-8 in one copy instead of rebuilding byte by byte.
# 2. `format_extension`: O(1) frozen-Hash lookup instead of splitting a
#    38-word space-delimited String on every dotted path.
# 3. `match_from`: when `table` is frozen (as `Main.route_table` is), build an
#    indexed view once per table (cached in a WeakMap) keyed by `(verb, lead)`
#    plus an O(1) static-path table guarded by `prev_shadow_idx` so declaration
#    order, `start > 0` guard resumption, `HEAD -> GET` fallback, `"ANY"` verbs,
#    root catch-all retries, and `(.:format)` stripping/unpeeling match the
#    shared linear scan identically.
module ActionDispatch
  module RouterDecodeCopy
    FORMAT_EXTENSIONS = {
      "html" => true, "text" => true, "js" => true, "css" => true, "ics" => true,
      "csv" => true, "vcf" => true, "vtt" => true, "png" => true, "jpeg" => true,
      "jpg" => true, "gif" => true, "bmp" => true, "tiff" => true, "svg" => true,
      "webp" => true, "mpeg" => true, "mp3" => true, "mp4" => true, "ogg" => true,
      "webm" => true, "otf" => true, "ttf" => true, "woff" => true, "woff2" => true,
      "pdf" => true, "zip" => true, "gzip" => true, "xml" => true, "rss" => true,
      "atom" => true, "yaml" => true, "json" => true, "turbo_stream" => true,
    }.freeze

    DEFAULT_VERBS = %w[GET POST PATCH PUT DELETE HEAD OPTIONS].freeze
    ROOT_EMPTY_PARTS = ["", ""].freeze
    INDEX_CACHE = ObjectSpace::WeakMap.new
    INDEX_MUTEX = Mutex.new

    class RouteIndex
      def self.build(table)
        return nil unless table.instance_of?(::Array) && table.frozen?
        n = table.length
        verbs_set = {}
        DEFAULT_VERBS.each { |v| verbs_set[v] = true }
        i = 0
        while i < n
          r = table[i]
          return nil unless r.is_a?(ActionDispatch::Router::Route) &&
                            r.verb.instance_of?(::String) && r.pattern.instance_of?(::String)
          v = r.verb
          verbs_set[v] = true unless v == "ANY"
          i += 1
        end
        verbs = verbs_set.keys

        # Group routes by verb into:
        # - lead_counts[v][lead][part_count] (non-globbed with non-empty lead)
        # - lead_globs[v][lead] (globbed with non-empty lead)
        # - wild_counts[v][part_count] (non-globbed with empty lead)
        # - wild_globs[v] (globbed with empty lead)
        lead_counts = {}
        lead_globs = {}
        wild_counts = {}
        wild_globs = {}
        verbs.each do |v|
          lead_counts[v] = {}
          lead_globs[v] = {}
          wild_counts[v] = {}
          wild_globs[v] = []
        end
        any_lead_counts = {}
        any_lead_globs = {}
        any_wild_counts = {}
        any_wild_globs = []

        add_route = lambda do |lc, lg, wc, wg, pair, r|
          lead = r.lead
          if lead.empty?
            if r.globbed
              wg << pair
            else
              (wc[r.part_count] ||= []) << pair
            end
          elsif r.globbed
            (lg[lead] ||= []) << pair
          else
            by_c = (lc[lead] ||= {})
            (by_c[r.part_count] ||= []) << pair
          end
        end

        i = 0
        while i < n
          r = table[i]
          pair = [r, i].freeze
          rv = r.verb
          if rv == "ANY"
            add_route.call(any_lead_counts, any_lead_globs, any_wild_counts, any_wild_globs, pair, r)
            verbs.each do |v|
              next if v == "HEAD"
              add_route.call(lead_counts[v], lead_globs[v], wild_counts[v], wild_globs[v], pair, r)
            end
          else
            add_route.call(lead_counts[rv], lead_globs[rv], wild_counts[rv], wild_globs[rv], pair, r)
          end
          i += 1
        end

        by_verb = {}
        verbs.each do |v|
          by_verb[v] = compile_verb(lead_counts[v], lead_globs[v], wild_counts[v], wild_globs[v])
        end
        any_compiled = compile_verb(any_lead_counts, any_lead_globs, any_wild_counts, any_wild_globs)

        new(by_verb.freeze, any_compiled)
      end

      def self.compile_verb(lc, lg, wc, wg)
        # Pre-merge wild_by_count[c] = wc[c] + wg(part_count <= c)
        wild_by_count = {}
        wc.each do |c, list|
          merged = list.dup
          wg.each { |p| merged << p if p[0].part_count <= c }
          merged.sort_by! { |p| p[1] }
          wild_by_count[c] = merged.freeze
        end
        wg_frozen = wg.dup.freeze

        # Pre-merge lead_by_count[lead][c] = lc[lead][c] + wc[c] + lg[lead](<=c) + wg(<=c)
        # and lead_globs_merged[lead] = lg[lead] + wg (fallback for counts not in lc[lead])
        lead_by_count = {}
        lead_globs_merged = {}
        all_leads = (lc.keys + lg.keys).uniq
        all_leads.each do |lead|
          c_map = lc[lead] || {}
          g_list = lg[lead] || []
          combined_globs = merge_sorted_pairs(g_list, wg_frozen)
          lead_globs_merged[lead] = combined_globs unless combined_globs.empty?
          counts_needed = (c_map.keys + wc.keys).uniq
          merged_counts = {}
          counts_needed.each do |c|
            arr = []
            c_map[c]&.each { |p| arr << p }
            wc[c]&.each { |p| arr << p }
            combined_globs.each { |p| arr << p if p[0].part_count <= c }
            next if arr.empty?
            arr.sort_by! { |p| p[1] }
            merged_counts[c] = arr.freeze
          end
          lead_by_count[lead] = merged_counts.freeze
        end

        exact = build_exact_map(lead_by_count, wild_by_count)
        [lead_by_count.freeze, lead_globs_merged.freeze, wild_by_count.freeze, wg_frozen, exact].freeze
      end
      private_class_method :compile_verb

      def self.merge_sorted_pairs(a, b)
        return a.dup.freeze if b.empty?
        return b if a.empty?
        out = Array.new(a.length + b.length)
        ia = 0
        ib = 0
        io = 0
        na = a.length
        nb = b.length
        while ia < na && ib < nb
          if a[ia][1] < b[ib][1]
            out[io] = a[ia]
            ia += 1
          else
            out[io] = b[ib]
            ib += 1
          end
          io += 1
        end
        while ia < na
          out[io] = a[ia]
          ia += 1
          io += 1
        end
        while ib < nb
          out[io] = b[ib]
          ib += 1
          io += 1
        end
        out.freeze
      end
      private_class_method :merge_sorted_pairs

      def self.static_exact_route?(route)
        return false if route.globbed || !route.seg_constraints.empty? || !route.int_params.empty?
        pat = route.pattern
        return false if pat.empty? || !pat.start_with?("/") || pat.include?(":")
        pat == "/" || (!pat.end_with?("/") && !pat.include?("//"))
      end
      private_class_method :static_exact_route?

      def self.build_exact_map(lead_by_count, wild_by_count)
        exact = {}
        record_bucket = lambda do |cands|
          last_dyn_idx = -1
          seen_static = {}
          ci = 0
          cn = cands.length
          while ci < cn
            pair = cands[ci]
            r = pair[0]
            idx = pair[1]
            if r.globbed || r.pattern.include?(":")
              last_dyn_idx = idx
            elsif static_exact_route?(r)
              pat = r.pattern
              unless exact.key?(pat)
                prev_same = seen_static[pat]
                shadow = prev_same && prev_same > last_dyn_idx ? prev_same : last_dyn_idx
                exact[pat] = [r, idx, shadow].freeze
              end
              seen_static[pat] = idx
            else
              last_dyn_idx = idx
            end
            ci += 1
          end
        end

        wild_by_count.each_value { |cands| record_bucket.call(cands) }
        lead_by_count.each_value do |c_map|
          c_map.each_value { |cands| record_bucket.call(cands) }
        end
        exact.freeze
      end
      private_class_method :build_exact_map

      def initialize(by_verb, any_compiled)
        @by_verb = by_verb
        @any_compiled = any_compiled
      end

      def verb_table(verb)
        @by_verb[verb] || (verb == "HEAD" ? nil : @any_compiled)
      end

      def exact_for(verb, path)
        vt = verb_table(verb)
        vt ? vt[4][path] : nil
      end

      def candidates_for(verb, lead, count)
        vt = verb_table(verb)
        return nil unless vt
        lead_map = vt[0][lead]
        if lead_map
          lead_map[count] || vt[1][lead]
        else
          vt[2][count] || vt[3]
        end
      end
    end

    def decode_capture(value)
      if value.instance_of?(String) && value.ascii_only? && !value.include?("%")
        return String.new(value, encoding: Encoding::UTF_8)
      end
      super
    end

    def format_extension(ext)
      FORMAT_EXTENSIONS.key?(ext)
    end

    def match_from(method, path, table, start)
      return super unless path.instance_of?(::String) && path.valid_encoding? && !path.end_with?(".") &&
                          table.instance_of?(::Array) && table.frozen? &&
                          start.is_a?(::Integer) && start >= 0
      path = single_slashes(path) if path.include?("//")
      pair = @_rh_last_route_pair
      if pair && pair[0].equal?(table)
        index = pair[1]
      else
        index = INDEX_MUTEX.synchronize { INDEX_CACHE[table] }
        if index.nil?
          built = RouteIndex.build(table)
          return super if built.nil?
          index = INDEX_MUTEX.synchronize { INDEX_CACHE[table] ||= built }
        end
        @_rh_last_route_pair = [table, index].freeze
      end

      method_upcase = case method
                      when "GET", "POST", "PATCH", "PUT", "DELETE", "HEAD", "OPTIONS"
                        method
                      else
                        method.to_s.upcase
                      end

      dot = path.rindex(".")
      unless dot.nil?
        ext = path[dot + 1, path.length - dot - 1]
        unless ext.include?("/")
          base_path = path[0, dot]
          unless base_path.empty? || base_path.end_with?("/")
            registered = FORMAT_EXTENSIONS.key?(ext)
            path_parts = path.split("/")
            base_parts = base_path.split("/")
            hit = scan_dotted_indexed(method_upcase, path_parts, base_parts, index, ext, registered, start)
            hit = scan_dotted_indexed("GET", path_parts, base_parts, index, ext, registered, start) if hit.nil? && method_upcase == "HEAD"
            return hit unless hit.nil? && registered
            return match_path_indexed(method_upcase, path, index, "", true, start)
          end
        end
      end
      match_path_indexed(method_upcase, path, index, "", false, start)
    end

    private

    def match_path_indexed(method_upcase, path, index, format, unpeeled, start)
      if format.empty?
        entry = index.exact_for(method_upcase, path)
        if entry && start > entry[2] && start <= entry[1]
          r = entry[0]
          return ActionDispatch::Router::MatchResult.new(r.controller, r.action, {}, r.req_format, entry[1], r.guard, r.defaults)
        end
      end
      path_parts = path.split("/")
      hit = scan_root_aware_indexed(method_upcase, path_parts, index, format, unpeeled, start)
      if hit.nil? && method_upcase == "HEAD"
        if format.empty?
          entry = index.exact_for("GET", path)
          if entry && start > entry[2] && start <= entry[1]
            r = entry[0]
            return ActionDispatch::Router::MatchResult.new(r.controller, r.action, {}, r.req_format, entry[1], r.guard, r.defaults)
          end
        end
        return scan_root_aware_indexed("GET", path_parts, index, format, unpeeled, start)
      end
      hit
    end

    def scan_dotted_indexed(method_upcase, path_parts, base_parts, index, ext, registered, start)
      literal = scan_indexed(method_upcase, path_parts, index, "", false, start, registered)
      stripped = scan_indexed(method_upcase, base_parts, index, ext, false, start)
      return literal || stripped if literal.nil? || stripped.nil?
      stripped.index < literal.index ? stripped : literal
    end

    def scan_root_aware_indexed(method_upcase, path_parts, index, format, unpeeled, start)
      hit = scan_indexed(method_upcase, path_parts, index, format, unpeeled, start)
      return hit unless hit.nil? && path_parts.empty?
      scan_indexed(method_upcase, ROOT_EMPTY_PARTS, index, format, unpeeled, start)
    end

    def scan_indexed(method_upcase, path_parts, index, format, unpeeled, start, written_out = false)
      count = path_parts.length
      lead = count > 1 ? path_parts[1].to_s : ""
      cands = index.candidates_for(method_upcase, lead, count)
      return nil if cands.nil? || cands.empty?
      n = cands.length
      if start <= 0 || cands[0][1] >= start
        i = 0
      elsif cands[n - 1][1] < start
        return nil
      else
        lo = 1
        hi = n - 1
        while lo < hi
          mid = (lo + hi) >> 1
          if cands[mid][1] < start
            lo = mid + 1
          else
            hi = mid
          end
        end
        i = lo
      end
      while i < n
        pair = cands[i]
        idx = pair[1]
        route = pair[0]
        if (route.globbed ? count >= route.part_count : count == route.part_count) &&
           !(unpeeled && format_held_param_tail(route)) && !(written_out && !literal_tail(route))
          params = match_parts(route.pattern_parts, path_parts, route.int_params, format, route.seg_constraints)
          unless params.nil?
            return ActionDispatch::Router::MatchResult.new(route.controller, route.action, params, route.req_format, idx, route.guard, route.defaults)
          end
        end
        i += 1
      end
      nil
    end
  end
  Router.singleton_class.prepend(RouterDecodeCopy) if defined?(Router)
end
