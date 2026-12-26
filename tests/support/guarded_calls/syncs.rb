module Syncs
  extend ActiveSupport::Concern

  included do
    def sync_action
      if id_previously_changed?
        "CREATE"
      elsif updated_at_previously_changed?
        if respond_to?(:inactive?) && status_previous_change == ["active", "inactive"]
          "DELETE"
        else
          "UPDATE"
        end
      end
    end
  end

  def sync_state = respond_to?(:inactive?) ? status : "none"

  # A local the guard keeps from being set is one all the same, and a block may ask another object.
  def sync_mark
    respond_to?(:inactive?) && (mark = status)
    "#{mark.inspect} #{"text".instance_eval { respond_to?(:upcase) ? upcase : "none" }}"
  end

  def sync_last
    42
    if respond_to?(:inactive?)
      status
    else
    end
  end

  def sync_notes = respond_to?(:note_ids) && note_ids.length

  def sync_note
    return "asleep" if self.respond_to?(:inactive?) && inactive?
    unless respond_to?(:rank_of)
      return "unranked"
    end
    rank_of("sync")
  end
end
