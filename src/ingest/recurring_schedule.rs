//! Solid Queue's recurring tasks (`config/recurring.yml`), run in
//! process: the server enqueues each task's job when its schedule comes
//! round, as Solid Queue's scheduler does.
//!
//! Solid Queue reads the file's section for `Rails.env` when it has
//! one, else the whole file, and takes every entry with a `schedule:`
//! as a task (`SolidQueue::Configuration#recurring_tasks`). Ingest
//! synthesizes `Rails::Application#start_recurring_tasks` doing the
//! same at run time: a branch per section, each task an
//! `ActiveJob.recur(every, offset, -> { Job.perform_later(args) })`.
//! The servers call it once they drain jobs (runtime/spinel/scaffold).
//!
//! The schedule is Fugit's natural language, which Solid Queue turns
//! into a cron line. Only the phrases whose cron fires evenly through
//! the day in any whole-hour time zone are taken: `every second`,
//! `every N seconds` and `every N minutes` with N dividing 60,
//! `every minute`, `every hour` and `every hour at minute M`. They
//! fire on the multiples of their period from the epoch, as the cron
//! line does (`every 5 minutes` is minutes 0, 5, … 55). Any other
//! schedule, a `command:` task when the app doesn't carry Solid
//! Queue's `SolidQueue::RecurringJob`, and `args:` with a Hash are not
//! run; `lower::recurring_tasks` ledgers each of them.

use std::path::Path;

use serde_yaml_ng::Value;

use super::IngestResult;
use crate::vfs::Vfs;

/// One entry with a `schedule:`, and the Ruby that schedules it or why it isn't.
pub(crate) struct Task {
    pub key: String,
    pub call: Result<String, String>,
    /// Options read but not modeled (`priority:`).
    pub notes: Vec<String>,
}

/// The tasks of each top-level section, then of the file as a whole
/// (what an environment with no section of its own reads).
pub(crate) struct Plan {
    pub sections: Vec<(String, Vec<Task>)>,
    pub whole: Vec<Task>,
}

impl Plan {
    pub fn tasks(&self) -> impl Iterator<Item = &Task> {
        self.sections.iter().flat_map(|(_, t)| t.iter()).chain(self.whole.iter())
    }
}

/// The file's plan; `Err` when it can't be read as Solid Queue would.
pub(crate) fn plan(text: &str, recurring_job: bool) -> Result<Plan, String> {
    if text.contains("<%") {
        return Err("config/recurring.yml has ERB, so its tasks are not known until Rails renders it".into());
    }
    let mut doc: Value = serde_yaml_ng::from_str(text).map_err(|e| format!("config/recurring.yml does not parse as YAML: {e}"))?;
    doc.apply_merge().map_err(|e| format!("config/recurring.yml's merge keys do not resolve: {e}"))?;
    let Some(top) = doc.as_mapping() else { return Ok(Plan { sections: Vec::new(), whole: Vec::new() }) };
    let tasks_of = |m: &serde_yaml_ng::Mapping| -> Vec<Task> {
        m.iter()
            .filter_map(|(k, v)| {
                let key = k.as_str()?;
                let opts = v.as_mapping()?;
                opts.get("schedule")?;
                Some(task(key, opts, recurring_job))
            })
            .collect()
    };
    let sections = top
        .iter()
        .filter_map(|(k, v)| Some((k.as_str()?.to_string(), tasks_of(v.as_mapping()?))))
        .collect();
    Ok(Plan { sections, whole: tasks_of(top) })
}

/// Every `command:` a task of the file names, in a section or the
/// whole file, in file order, once each (`recurring_commands` compiles
/// each into `SolidQueue::RecurringJob#perform`). `doc` has its merge
/// keys applied.
pub(crate) fn commands(doc: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Some(top) = doc.as_mapping() else { return out };
    let mut add = |entry: &Value| {
        if let Some(command) = entry.get("command").and_then(Value::as_str)
            && !out.iter().any(|c| c == command)
        {
            out.push(command.to_string());
        }
    };
    for entry in top.values() {
        add(entry);
        if let Some(section) = entry.as_mapping() {
            section.values().for_each(&mut add);
        }
    }
    out
}

fn task(key: &str, opts: &serde_yaml_ng::Mapping, recurring_job: bool) -> Task {
    let mut notes = Vec::new();
    if opts.get("priority").is_some_and(|p| !p.is_null()) {
        notes.push("its `priority:` is not modeled: the in-process queue runs jobs in the order they are due".to_string());
    }
    Task { key: key.to_string(), call: call(opts, recurring_job), notes }
}

fn call(opts: &serde_yaml_ng::Mapping, recurring_job: bool) -> Result<String, String> {
    let schedule = opts.get("schedule").and_then(Value::as_str).ok_or("its `schedule:` is not a String")?;
    let (every, offset) = every(schedule)?;
    let set = match opts.get("queue") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(q)) => format!(".set(queue: {})", ruby_str(q)),
        Some(_) => return Err("its `queue:` is not a String".into()),
    };
    let (job, args) = match (opts.get("class").and_then(Value::as_str), opts.get("command").and_then(Value::as_str)) {
        (Some(class), _) => (class.trim_start_matches("::").to_string(), args(opts.get("args"))?),
        (None, Some(command)) if recurring_job => ("SolidQueue::RecurringJob".to_string(), ruby_str(command)),
        (None, Some(_)) => {
            return Err("a `command:` task runs through Solid Queue's SolidQueue::RecurringJob, whose source this app doesn't carry".into())
        }
        (None, None) => return Err("it names neither a `class:` nor a `command:`, so Solid Queue refuses it".into()),
    };
    Ok(format!("ActiveJob.recur({every:?}, {offset:?}, -> {{ {job}{set}.perform_later({args}); nil }})"))
}

/// `args:` as Solid Queue passes them: a list, or one value as a list of one.
fn args(value: Option<&Value>) -> Result<String, String> {
    let items: Vec<&Value> = match value {
        None | Some(Value::Null) => return Ok(String::new()),
        Some(Value::Sequence(s)) => s.iter().collect(),
        Some(v) => vec![v],
    };
    items.into_iter().map(scalar).collect::<Result<Vec<_>, _>>().map(|a| a.join(", "))
}

fn scalar(v: &Value) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(ruby_str(s)),
        Value::Number(n) if n.as_f64().is_some_and(|f| !f.is_finite()) => {
            Err("its `args:` hold an infinite or NaN Float, which has no literal".into())
        }
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Null => Ok("nil".into()),
        _ => Err("its `args:` hold a Hash or a list, which are not scheduled yet".into()),
    }
}

fn ruby_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' | '#' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A schedule's period and offset in seconds, for the phrases whose
/// cron line fires evenly (see the module comment).
pub(crate) fn every(schedule: &str) -> Result<(f64, f64), String> {
    let refuse = || {
        format!(
            "its schedule {schedule:?} is not one run in process: that takes `every N seconds` or `every N minutes` \
             (N dividing 60), `every hour` or `every hour at minute M`"
        )
    };
    let lower = schedule.to_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    let (n, unit, rest) = match words.as_slice() {
        ["every", unit, rest @ ..] if !unit.starts_with(|c: char| c.is_ascii_digit()) => (1u32, *unit, rest),
        ["every", n, unit, rest @ ..] => (n.parse::<u32>().map_err(|_| refuse())?, *unit, rest),
        _ => return Err(refuse()),
    };
    let secs = match unit.trim_end_matches('s') {
        "second" => 1,
        "minute" => 60,
        "hour" => 3600,
        _ => return Err(refuse()),
    };
    let offset = match rest {
        [] => 0,
        ["at", "minute", m] if secs == 3600 => m.parse::<u32>().ok().filter(|m| *m < 60).ok_or_else(refuse)? * 60,
        _ => return Err(refuse()),
    };
    let even = match secs {
        3600 => n == 1,
        _ => n > 0 && 60 % n == 0,
    };
    if !even {
        return Err(refuse());
    }
    Ok(((n * secs) as f64, offset as f64))
}

/// `Rails::Application#start_recurring_tasks` for the app's file, or
/// None when no task runs (the runtime's default does nothing).
pub(super) fn synthesize<V: Vfs + ?Sized>(vfs: &V, dir: &Path, recurring_job: bool, sidekiq: bool) -> IngestResult<Option<String>> {
    if sidekiq {
        return Ok(None);
    }
    let Ok(source) = vfs.read(&dir.join("config").join("recurring.yml")) else { return Ok(None) };
    let Ok(plan) = plan(&String::from_utf8_lossy(&source), recurring_job) else { return Ok(None) };
    if !plan.tasks().any(|t| t.call.is_ok()) {
        return Ok(None);
    }
    let body = |tasks: &[Task]| -> String {
        let lines: Vec<String> = tasks.iter().filter_map(|t| t.call.as_ref().ok()).map(|c| format!("    {c}\n")).collect();
        if lines.is_empty() { "    nil\n".to_string() } else { lines.concat() }
    };
    let mut src = String::from("def start_recurring_tasks\n  env = Rails.env.to_s\n");
    for (i, (env, tasks)) in plan.sections.iter().enumerate() {
        src.push_str(&format!("  {} env == {}\n", if i == 0 { "if" } else { "elsif" }, ruby_str(env)));
        src.push_str(&body(tasks));
    }
    if plan.sections.is_empty() {
        src.push_str("  if true\n");
    } else {
        src.push_str("  else\n");
    }
    src.push_str(&body(&plan.whole));
    src.push_str("  end\n  nil\nend\n");
    Ok(Some(src))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_that_fire_evenly() {
        assert_eq!(every("every minute"), Ok((60.0, 0.0)));
        assert_eq!(every("every 5 minutes"), Ok((300.0, 0.0)));
        assert_eq!(every("every 30 seconds"), Ok((30.0, 0.0)));
        assert_eq!(every("every second"), Ok((1.0, 0.0)));
        assert_eq!(every("every hour"), Ok((3600.0, 0.0)));
        assert_eq!(every("every hour at minute 12"), Ok((3600.0, 720.0)));
        for uneven in ["every 7 minutes", "every 90 seconds", "every 2 hours", "every day", "*/5 * * * *", "every minute at minute 3"] {
            assert!(every(uneven).is_err(), "{uneven}");
        }
    }

    #[test]
    fn sections_merge_and_fall_back_to_the_whole_file() {
        let yml = "default: &default\n  sweep:\n    class: SweepJob\n    schedule: every minute\n\
                   production:\n  <<: *default\n  clean:\n    command: \"X.y\"\n    schedule: every hour at minute 12\n";
        let plan = plan(yml, false).unwrap();
        let task = |plan: &Plan, key: &str| -> Result<String, String> {
            let prod = &plan.sections.iter().find(|(e, _)| e == "production").unwrap().1;
            assert_eq!(prod.len(), 2);
            prod.iter().find(|t| t.key == key).unwrap().call.clone()
        };
        assert_eq!(task(&plan, "sweep").as_deref(), Ok("ActiveJob.recur(60.0, 0.0, -> { SweepJob.perform_later(); nil })"));
        assert!(task(&plan, "clean").unwrap_err().contains("SolidQueue::RecurringJob"));
        assert!(plan.whole.is_empty(), "sections have no schedule of their own");
        let with_job = super::plan(yml, true).unwrap();
        assert_eq!(task(&with_job, "clean").as_deref(), Ok("ActiveJob.recur(3600.0, 720.0, -> { SolidQueue::RecurringJob.perform_later(\"X.y\"); nil })"));
    }

    #[test]
    fn queue_and_args_are_passed() {
        let yml = "ping:\n  class: PingJob\n  queue: low\n  args: [\"a#{b}\", 2, true]\n  schedule: every 10 seconds\n";
        let plan = plan(yml, false).unwrap();
        assert_eq!(
            plan.whole[0].call.as_deref(),
            Ok("ActiveJob.recur(10.0, 0.0, -> { PingJob.set(queue: \"low\").perform_later(\"a\\#{b}\", 2, true); nil })")
        );
        let hash = super::plan("ping:\n  class: PingJob\n  args: [{a: 1}]\n  schedule: every minute\n", false).unwrap();
        assert!(hash.whole[0].call.is_err());
        let inf = super::plan("ping:\n  class: PingJob\n  args: [.inf]\n  schedule: every minute\n", false).unwrap();
        assert!(inf.whole[0].call.as_ref().unwrap_err().contains("NaN"));
    }

    #[test]
    fn commands_come_from_sections_merges_and_the_whole_file() {
        let yml = "default: &default\n  a:\n    command: \"A.run\"\n    schedule: every minute\n\
                   production:\n  <<: *default\n  b:\n    command: \"B.run\"\n    schedule: every hour\n\
                   flat:\n  command: \"C.run\"\n  schedule: every minute\n";
        let mut doc: Value = serde_yaml_ng::from_str(yml).unwrap();
        doc.apply_merge().unwrap();
        assert_eq!(commands(&doc), ["A.run", "B.run", "C.run"]);
    }
}
