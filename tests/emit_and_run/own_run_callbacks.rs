//! A class's own `run_callbacks` is called by its name, though the runtime has a chain for the event.

#[test]
fn an_app_s_own_run_callbacks_is_what_another_receiver_answers() {
    let run = super::emit_and_run::real_blog()
        .write("app/models/plain.rb", "class Plain\n  def run_callbacks(event)\n    [event, yield]\n  end\nend\n")
        .write("app/models/plain_caller.rb", "class PlainCaller\n  def self.call = Plain.new.run_callbacks(:save) { 7 }\nend\n")
        .run_ruby("p PlainCaller.call\n");
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), "[:save, 7]");
}
