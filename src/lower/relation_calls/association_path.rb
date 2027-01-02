# One row per reflection edge, all sourced from the model descriptor.
class AssociationPath
  def self.render(path)
    clauses = []
    path.each do |edge|
      owner = edge[0].to_s.gsub('"', '""')
      owner_key = edge[1].to_s.gsub('"', '""')
      target = edge[2].to_s.gsub('"', '""')
      target_key = edge[3].to_s.gsub('"', '""')
      clauses << "\"#{target}\" ON \"#{target}\".\"#{target_key}\" = \"#{owner}\".\"#{owner_key}\""
    end
    clauses.join(" INNER JOIN ")
  end
end
