use super::core_ext_calendar_app::{app, script};

#[test]
fn calendar_text_and_number_core_ext_answer_as_rails_does() {
    let run = app().run_ruby(&script(true));
    run.assert_passes();
    assert!(run.stdout.contains("core ext calendar passed"), "{}", run.stdout);
}

/// Options the lowering cannot read keep their error, as does a Range's format.
#[test]
fn calls_the_calendar_lowering_leaves_keep_their_errors() {
    let (_emitted, errors) = super::emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true

  def left_as_written(options, day)
    moved = Date.new(2020, 1, 1).advance(options)
    range = (1..3).to_fs(:db)
    friday = Time.utc(2020, 1, 1).next_occurring(day)
    price = 5.to_fs(:currency) { |x| x }
    days = Time.days_in_month(options.size, options.size)
    [moved, range, friday, price, days]
  end
",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    for construct in ["`advance`", "`to_fs`", "`next_occurring`", "`days_in_month`"] {
        assert!(errors.iter().any(|e| e.contains(construct)), "{construct}: {errors:#?}");
    }
}
