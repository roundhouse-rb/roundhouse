//! One app with every gem here in its bundle, and what each gem itself answers to the same forms (`tests/source_gem_forms/`).
//! A gem added here costs no build of its own: the app compiles once for all of them.

#[path = "prerequisite.rs"]
mod prerequisite;
use super::emit_and_run;

/// The forms' name, their class's and their text, and what the gem answers.
const FORMS: [(&str, &str, &str, &str); 8] = [
    ("rqrcode", "RqrcodeForms", include_str!("../source_gem_forms/rqrcode.rb"), include_str!("../source_gem_forms/rqrcode.expected")),
    ("rotp", "RotpForms", include_str!("../source_gem_forms/rotp.rb"), include_str!("../source_gem_forms/rotp.expected")),
    ("htmlentities", "HtmlentitiesForms", include_str!("../source_gem_forms/htmlentities.rb"), include_str!("../source_gem_forms/htmlentities.expected")),
    ("public_suffix", "PublicSuffixForms", include_str!("../source_gem_forms/public_suffix.rb"), include_str!("../source_gem_forms/public_suffix.expected")),
    ("http_accept_language", "HttpAcceptLanguageForms", include_str!("../source_gem_forms/http_accept_language.rb"), include_str!("../source_gem_forms/http_accept_language.expected")),
    ("request_store", "RequestStoreForms", include_str!("../source_gem_forms/request_store.rb"), include_str!("../source_gem_forms/request_store.expected")),
    ("liquid", "LiquidForms", include_str!("../source_gem_forms/liquid.rb"), include_str!("../source_gem_forms/liquid.expected")),
    ("mini_mime", "MiniMimeForms", include_str!("../source_gem_forms/mini_mime.rb"), include_str!("../source_gem_forms/mini_mime.expected")),
];
/// Each gem to install, and what its lock entry says it needs.
const GEMS: [(&str, &str, &[&str]); 10] = [
    ("rqrcode", "3.2.0", &["chunky_png", "rqrcode_core"]),
    ("rqrcode_core", "2.1.0", &[]),
    ("chunky_png", "1.4.0", &[]),
    ("rotp", "6.4.0", &[]),
    ("htmlentities", "4.4.2", &[]),
    ("public_suffix", "7.0.5", &[]),
    ("http_accept_language", "2.1.1", &[]),
    ("request_store", "1.7.0", &[]),
    ("mini_mime", "1.1.5", &[]),
    ("liquid", "5.4.0", &[]),
];

/// Each gem's forms, after a line that says whose they are.
pub fn assertions() -> String {
    FORMS.iter().map(|(name, class, ..)| format!("puts \"== {name}\"\n{class}.new.run\n")).collect()
}

pub fn app() -> Option<emit_and_run::Overlay> {
    let fixture = roundhouse::fixtures::real_blog();
    let listed = |line: &dyn Fn(&str) -> String| FORMS.iter().map(|(name, ..)| line(name)).collect::<String>();
    let gemfile = std::fs::read_to_string(fixture.join("Gemfile")).unwrap() + &listed(&|name| format!("gem \"{name}\"\n"));
    let specs: String = GEMS
        .iter()
        .map(|(name, version, needs)| format!("    {name} ({version})\n") + &needs.iter().map(|need| format!("      {need}\n")).collect::<String>())
        .collect();
    // Not beside the fixture's own entry for one of them: it locks whichever public_suffix was current.
    let mut replaced = false;
    let kept: String = std::fs::read_to_string(fixture.join("Gemfile.lock"))
        .unwrap()
        .lines()
        .filter(|line| {
            if !line.starts_with("      ") {
                replaced = GEMS.iter().any(|(name, ..)| line.starts_with(&format!("    {name} (")));
            }
            !replaced
        })
        .map(|line| format!("{line}\n"))
        .collect();
    let lock = kept
        .replacen("\n\nPLATFORMS", &format!("\n{specs}\nPLATFORMS"), 1)
        .replacen("DEPENDENCIES\n", &format!("DEPENDENCIES\n{}", listed(&|name| format!("  {name}\n"))), 1);
    let mut overlay = emit_and_run::real_blog()
        .write("Gemfile", &gemfile)
        .write("Gemfile.lock", &lock)
        .write(".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n");
    for (name, _, forms, _) in FORMS {
        overlay = overlay.write(&format!("app/models/{name}_forms.rb"), forms);
    }
    for (name, version, _) in GEMS {
        let out = std::process::Command::new("ruby")
            .args(["-e", &format!("print Gem::Specification.find_by_name('{name}', '{version}').gem_dir")])
            .output()
            .expect("spawn ruby");
        if !out.status.success() {
            prerequisite::missing(&format!("{name} {version} installed"));
            return None;
        }
        let gem = std::path::PathBuf::from(String::from_utf8_lossy(&out.stdout).into_owned());
        let mut dirs: Vec<_> = ["lib", "data"].map(|top| gem.join(top)).into_iter().filter(|dir| dir.is_dir()).collect();
        while let Some(dir) = dirs.pop() {
            for path in std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()) {
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| ["rb", "db", "txt", "yml"].iter().any(|kind| e == *kind)) {
                    let rel = path.strip_prefix(&gem).unwrap().display().to_string();
                    overlay = overlay.write(&format!("vendor/bundle/ruby/3.4.0/gems/{name}-{version}/{rel}"), &std::fs::read_to_string(&path).unwrap());
                }
            }
        }
    }
    Some(overlay)
}

/// Each gem's lines of a run beside what the gem itself answers.
pub fn assert_answers(stdout: &str) {
    for (name, _, _, expected) in FORMS {
        let (_, own) = stdout.split_once(&format!("== {name}\n")).unwrap_or_else(|| panic!("{name} did not run: {stdout}"));
        let own = own.split("== ").next().unwrap_or_default();
        let labels: Vec<&str> = expected.lines().filter_map(|line| line.split_once(": ").map(|(label, _)| label)).collect();
        let answers: String =
            own.lines().filter(|line| line.split_once(": ").is_some_and(|(label, _)| labels.contains(&label))).map(|line| format!("{line}\n")).collect();
        assert_eq!(answers, expected, "{name}");
    }
}
