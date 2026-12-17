//! Connecting and disconnecting Claude Code: what is written into `settings.json`, what is
//! left exactly as it was, and what is refused.

use std::fs;
use std::path::{Path, PathBuf};

use fm_capture::claude_hook::{
    apply_claude_connect, connect_claude_settings, count_failuremode_claude_hooks,
    disconnect_claude_settings, inspect_claude_hooks, plan_claude_connect, undo_claude_connect,
};
use fm_capture::claude_settings::{
    hook_command, newest_connect_backup, parse_failuremode_hook, replace_file, ApplyFailure,
};
use serde_json::{json, Value};

const COMPANION: &str = "http://127.0.0.1:4731";

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("fm-settings-{label}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        // The real folder, so paths compare equal after a link is followed.
        Self { dir: fs::canonicalize(&dir).unwrap() }
    }

    fn settings(&self) -> PathBuf {
        self.dir.join("settings.json")
    }

    /// A program that can be run, standing in for `failuremode`. It appends its arguments,
    /// one per line, to `ran.txt` beside it.
    fn program_in(&self, folder: &str) -> String {
        let dir = self.dir.join(folder);
        fs::create_dir_all(&dir).unwrap();
        let program = dir.join("failuremode");
        fs::write(
            &program,
            "#!/bin/sh\nhere=$(dirname \"$0\")\nfor word in \"$@\"; do printf '%s\\n' \"$word\" >> \"$here/ran.txt\"; done\n",
        )
        .unwrap();
        make_runnable(&program);
        program.to_string_lossy().into_owned()
    }

    fn program(&self) -> String {
        self.program_in("bin")
    }

    fn backups(&self) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = fs::read_dir(&self.dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().ends_with(".bak"))
            .collect();
        found.sort();
        found
    }

    fn leftovers(&self) -> Vec<String> {
        fs::read_dir(&self.dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("failuremode-tmp"))
            .collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
fn make_runnable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn make_runnable(_path: &Path) {}

fn commands(text: &str, event: &str) -> Vec<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let root: Value = serde_json::from_str(text).unwrap();
    root["hooks"][event]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| entry["hooks"].as_array().cloned().unwrap_or_default())
        .filter_map(|hook| hook["command"].as_str().map(str::to_string))
        .collect()
}

fn ours_in(text: &str, program: &str) -> Value {
    json!({
        "PostToolUse": commands(text, "PostToolUse").contains(&hook_command(program, "post-tool-use", COMPANION)),
        "PostToolUseFailure": commands(text, "PostToolUseFailure").contains(&hook_command(program, "post-tool-use-failure", COMPANION)),
        "Stop": commands(text, "Stop").contains(&hook_command(program, "stop", COMPANION)),
    })
}

const ALL_THREE: &str = r#"{"PostToolUse":true,"PostToolUseFailure":true,"Stop":true}"#;

// ---------------------------------------------------------------------------------------
// Which commands are ours
// ---------------------------------------------------------------------------------------

#[test]
fn a_hook_is_ours_only_by_its_exact_program_name_and_arguments() {
    let ours = "/usr/local/bin/failuremode";
    for command in [
        "/usr/local/bin/failuremode hook --event stop --server http://127.0.0.1:4318",
        "failuremode hook --event post-tool-use --server http://127.0.0.1:4318",
        "'/Users/you/My Tools/failuremode' hook --event stop --server http://127.0.0.1:4318",
        "\"/Users/you/My Tools/failuremode\" hook --event stop",
        "/opt/other/failuremode hook --event=stop",
    ] {
        assert!(parse_failuremode_hook(command, ours).is_some(), "{command}");
    }
    assert!(parse_failuremode_hook("/opt/fm hook --event stop", "/opt/fm").is_some());
    let unquoted = "/Users/you/My Tools/failuremode hook --event stop --server http://127.0.0.1:4318";
    let parsed = parse_failuremode_hook(unquoted, "/Users/you/My Tools/failuremode").unwrap();
    assert!(parsed.unquoted, "written without quotes: ours, and it cannot run");

    for command in [
        "say done",
        "/usr/local/bin/audit hook --event stop",
        "/usr/local/bin/failuremode doctor",
        "echo failuremode",
        "/opt/acme/not-failuremode-wrapper hook --event stop --quiet",
        "/opt/acme/failuremode-wrapper hook --event stop",
        "/opt/acme/wrap /usr/local/bin/failuremode hook --event stop",
        "/usr/local/bin/failuremode hook --event stop; rm -rf /Users/you/x",
        "/usr/local/bin/failuremode hook --event stop | tee /Users/you/log",
        "/usr/local/bin/failuremode hook --event $(cat /Users/you/x)",
        "FOO=1 /usr/local/bin/failuremode hook --event stop && say done",
        "/usr/local/bin/failuremode hook",
    ] {
        assert!(parse_failuremode_hook(command, ours).is_none(), "{command}");
    }
}

// ---------------------------------------------------------------------------------------
// The hook command and the shell
// ---------------------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn the_hook_line_runs_the_program_and_nothing_else_from_a_folder_with_shell_characters() {
    let scratch = Scratch::new("shell");
    // A home folder named to make a careless command line run four other commands.
    let home = "ho me; touch PWNED_SEMI #$(touch PWNED_SUB)`touch PWNED_TICK`'\"&& touch PWNED_AND";
    let program = scratch.program_in(&format!("{home}/bin"));
    let settings = scratch.dir.join(home).join(".claude/settings.json");

    let result = connect_claude_settings(&settings, &program, COMPANION).unwrap();
    assert!(result.changed);
    let text = fs::read_to_string(&settings).unwrap();

    for (event, flag) in [("PostToolUse", "post-tool-use"), ("PostToolUseFailure", "post-tool-use-failure"), ("Stop", "stop")] {
        let lines = commands(&text, event);
        assert_eq!(lines.len(), 1, "{event}");
        let ran = Path::new(&program).with_file_name("ran.txt");
        let _ = fs::remove_file(&ran);
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(&lines[0])
            .current_dir(&scratch.dir)
            .status()
            .unwrap();
        assert!(status.success(), "{event}: the hook line has to run: {}", lines[0]);
        assert_eq!(
            fs::read_to_string(&ran).unwrap(),
            format!("hook\n--event\n{flag}\n--server\n{COMPANION}\n"),
            "the program got exactly its own arguments"
        );
    }
    let planted: Vec<String> = fs::read_dir(&scratch.dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("PWNED"))
        .collect();
    assert!(planted.is_empty(), "nothing else ran: {planted:?}");

    // What was written is recognised as ours, as working, and is taken out again whole.
    let report = inspect_claude_hooks(&settings, &program, Some(COMPANION)).unwrap();
    assert!(report.records_runs(), "{report:?}");
    assert_eq!(disconnect_claude_settings(&settings, &program).unwrap().removed, 3);
    assert_eq!(count_failuremode_claude_hooks(&settings, &program).unwrap(), 0);
}

#[test]
fn a_program_path_or_address_that_cannot_be_written_safely_is_refused_untouched() {
    let scratch = Scratch::new("refused-words");
    let settings = scratch.settings();
    let original = "{\"theme\": \"dark\"}\n";
    fs::write(&settings, original).unwrap();
    let program = scratch.program();

    for path in ["/Users/you/bin\n/failuremode", "/Users/you/bin\r/failuremode", "/Users/you/\u{1b}[0m/failuremode", ""] {
        let err = plan_claude_connect(&settings, path, COMPANION).unwrap_err().to_string();
        assert!(err.contains("path to the failuremode program"), "{path:?}: {err}");
    }
    for address in [
        "http://$(touch${IFS}PWNED_BY_URL)@127.0.0.1:4731",
        "http://bob:secret@127.0.0.1:4731",
        "http://127.0.0.1:4731; touch PWNED",
        "http://127.0.0.1:4731/`id`",
        "http://127.0.0.1:4731/$(id)",
        "http://127.0.0.1:47\n31",
        "http://127.0.0.1:4731 --agent-id other",
        "http://127.0.0.1:4731/?token=abc",
        "http://127.0.0.1:4731/#x",
        "'http://127.0.0.1:4731'",
        "127.0.0.1:4731",
        "",
    ] {
        let err = plan_claude_connect(&settings, &program, address).unwrap_err().to_string();
        assert!(err.contains("not a plain http or https address"), "{address:?}: {err}");
        assert!(!err.contains("secret"), "a refused address is not repeated: {err}");
        assert!(connect_claude_settings(&settings, &program, address).is_err());
    }
    assert_eq!(fs::read_to_string(&settings).unwrap(), original);
    assert!(scratch.backups().is_empty());

    // Space around a good address is dropped, never written.
    let plan = plan_claude_connect(&settings, &program, " http://127.0.0.1:4731/ \n").unwrap();
    assert_eq!(ours_in(&plan.after, &program).to_string(), ALL_THREE);
}

// ---------------------------------------------------------------------------------------
// Only the hooks change
// ---------------------------------------------------------------------------------------

/// Settings files that are valid and unusual, none with a FailureMode hook in it.
fn odd_files() -> Vec<(&'static str, String)> {
    let other_hook = r#"{ "hooks": [ { "type": "command", "command": "say done" } ] }"#;
    vec![
        ("two spaces", "{\n  \"theme\": \"dark\",\n  \"model\": \"opus\"\n}\n".to_string()),
        ("four spaces", "{\n    \"theme\": \"dark\",\n    \"env\": {\n        \"A\": \"1\"\n    }\n}\n".to_string()),
        ("tabs", "{\n\t\"theme\": \"dark\",\n\t\"n\": 1\n}".to_string()),
        ("windows line ends", "{\r\n  \"theme\": \"dark\",\r\n  \"n\": 1\r\n}\r\n".to_string()),
        ("one line", "{\"theme\":\"dark\",\"n\":1}".to_string()),
        ("one line with spaces", "{ \"theme\": \"dark\", \"n\": 1 }\n".to_string()),
        ("keys out of order", "{\n  \"zeta\": 1,\n  \"alpha\": 2,\n  \"Mid\": 3\n}\n".to_string()),
        (
            "numbers no program should rewrite",
            "{\n  \"big\": 123456789012345678901234567890,\n  \"exact\": 1.10,\n  \"exp\": 1E5,\n  \"neg\": -0.0,\n  \"small\": 0.1000000000000000055511151231257827\n}\n".to_string(),
        ),
        ("escapes kept as written", "{\n  \"a\": \"caf\\u00e9 \\/ \\u2028\",\n  \"b\": \"caf\u{e9} \u{1f600}\"\n}\n".to_string()),
        ("byte order mark", "\u{feff}{\n  \"theme\": \"dark\"\n}\n".to_string()),
        ("blank lines and trailing space", "{\n\n  \"theme\": \"dark\"  ,\n\n  \"n\" : 1   \n\n}\n\n\n".to_string()),
        ("odd spacing", "{\"a\"  :1 ,\n      \"b\":[1,2,\n  3]\n ,\"c\":{}\n}".to_string()),
        ("empty object", "{}".to_string()),
        ("empty object with a newline", "{\n}\n".to_string()),
        ("empty hooks", "{\n  \"theme\": \"dark\",\n  \"hooks\": {}\n}\n".to_string()),
        ("empty hooks on one line", "{ \"hooks\": {}, \"theme\": \"dark\" }".to_string()),
        (
            "an empty list for one event",
            "{\n  \"hooks\": {\n    \"Stop\": []\n  },\n  \"theme\": \"dark\"\n}\n".to_string(),
        ),
        (
            "somebody else's hooks",
            format!("{{\n  \"hooks\": {{\n    \"Stop\": [\n      {other_hook}\n    ],\n    \"PreToolUse\": [\n      {other_hook}\n    ]\n  }},\n  \"theme\": \"dark\"\n}}\n"),
        ),
        (
            "somebody else's hooks on one line",
            format!("{{\"hooks\":{{\"Stop\":[{other_hook}],\"PostToolUse\":[{other_hook},{other_hook}]}},\"z\":1}}"),
        ),
        (
            "a lookalike hook",
            "{\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"/opt/acme/not-failuremode-wrapper hook --event stop --quiet\"\n          }\n        ]\n      }\n    ]\n  }\n}\n".to_string(),
        ),
        ("hooks switched off", "{\n  \"disableAllHooks\": true,\n  \"theme\": \"dark\"\n}\n".to_string()),
        ("nested look-alike keys", "{\n  \"env\": {\n    \"hooks\": \"not the hooks\"\n  },\n  \"permissions\": {\n    \"allow\": [\n      \"Bash(ls:*)\"\n    ]\n  }\n}\n".to_string()),
        ("text with braces and quotes", "{\n  \"note\": \"a } and a \\\" and a ] and , \\\\\",\n  \"k\": null\n}\n".to_string()),
    ]
}

/// True when `after` is `before` with text put in at `places` or fewer spots, and nothing
/// taken away: every byte of `before` is still there, in order, in `places + 1` whole runs.
fn only_insertions(before: &[u8], after: &[u8], places: usize) -> bool {
    fn fits(before: &[u8], after: &[u8], places: usize) -> bool {
        let same = before.iter().zip(after).take_while(|(a, b)| a == b).count();
        if same == before.len() {
            return places > 0 || after.len() == before.len();
        }
        if places == 0 {
            return false;
        }
        // The rest of `before` has to start again somewhere later in `after`. An insertion
        // may itself begin with bytes that match, so every shorter prefix is tried too.
        (0..=same).rev().any(|kept| {
            let rest = &before[kept..];
            (kept + 1..=after.len().saturating_sub(rest.len().min(1)))
                .filter(|start| after[*start..].first() == rest.first())
                .any(|start| fits(rest, &after[start..], places - 1))
        })
    }
    fits(before, after, places)
}

#[test]
fn applying_changes_no_byte_outside_the_hooks_in_any_odd_but_valid_file() {
    let scratch = Scratch::new("odd");
    let program = scratch.program();
    let settings = scratch.settings();

    for (name, original) in odd_files() {
        for backup in scratch.backups() {
            fs::remove_file(backup).unwrap();
        }
        fs::write(&settings, &original).unwrap();
        let plan = plan_claude_connect(&settings, &program, COMPANION).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert!(plan.changes_hooks(), "{name}");
        assert!(plan.repaired.is_empty(), "{name}");
        assert!(plan.edits.iter().all(|edit| edit.remove == 0), "{name}: nothing is taken away");
        assert!(
            only_insertions(original.as_bytes(), plan.after.as_bytes(), plan.edits.len()),
            "{name}: every original byte is still there, in order\n{}",
            plan.after
        );

        // What was added is the three hooks, and every other setting reads the same.
        assert_eq!(ours_in(&plan.after, &program).to_string(), ALL_THREE, "{name}");
        let strip = |text: &str| {
            let mut value: Value = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).unwrap();
            value.as_object_mut().unwrap().remove("hooks");
            value
        };
        assert_eq!(strip(&original), strip(&plan.after), "{name}");
        assert_eq!(plan.after.contains("\r\n"), original.contains("\r\n"), "{name}: line ends kept");
        if original.contains("\r\n") {
            assert_eq!(plan.after.matches('\n').count(), plan.after.matches("\r\n").count(), "{name}");
        }

        // The preview shows every line that is added.
        let shown = plan.difference(3);
        for edit in &plan.edits {
            for line in edit.insert.lines().filter(|line| !line.trim().is_empty() && line.trim() != ",") {
                assert!(shown.contains(line.trim_end_matches('\r')), "{name}: `{line}` is not shown in\n{shown}");
            }
        }

        // Applying writes exactly the plan, and a second connect finds nothing to do.
        apply_claude_connect(&plan).unwrap();
        assert_eq!(fs::read(&settings).unwrap(), plan.after.as_bytes(), "{name}");
        assert!(scratch.leftovers().is_empty(), "{name}");
        let again = plan_claude_connect(&settings, &program, COMPANION).unwrap();
        assert!(!again.changes_hooks(), "{name}");

        // Disconnecting with the backup gone still leaves every other byte alone.
        for backup in scratch.backups() {
            fs::remove_file(backup).unwrap();
        }
        let undone = disconnect_claude_settings(&settings, &program).unwrap();
        assert_eq!(undone.removed, 3, "{name}");
        let left = fs::read_to_string(&settings).unwrap();
        let body = |text: &str| text.strip_prefix('\u{feff}').unwrap_or(text).trim().to_string();
        let had_nothing_else = matches!(body(&original).replace(char::is_whitespace, "").as_str(), "{}" | "{\"hooks\":{}}")
            || name.starts_with("empty hooks")
            || name == "an empty list for one event";
        if had_nothing_else {
            assert_eq!(strip(&left), strip(&original), "{name}");
        } else {
            assert_eq!(left, original, "{name}: taking the hooks out leaves the first bytes");
        }
    }
}

#[test]
fn disconnect_puts_back_the_exact_bytes_from_the_backup_connect_made() {
    let scratch = Scratch::new("round-trip");
    let program = scratch.program();
    let settings = scratch.settings();
    for (name, original) in odd_files() {
        for backup in scratch.backups() {
            fs::remove_file(backup).unwrap();
        }
        fs::write(&settings, &original).unwrap();
        let connected = connect_claude_settings(&settings, &program, COMPANION).unwrap();
        assert_eq!(fs::read(connected.backup_path.unwrap()).unwrap(), original.as_bytes(), "{name}");
        let undone = disconnect_claude_settings(&settings, &program).unwrap();
        assert!(undone.restored_from.is_some(), "{name}");
        assert_eq!(fs::read(&settings).unwrap(), original.as_bytes(), "{name}");
    }
}

#[test]
fn a_file_that_cannot_be_edited_safely_is_refused_with_the_reason_and_left_alone() {
    let scratch = Scratch::new("refused");
    let program = scratch.program();
    let settings = scratch.settings();
    let cases: [(&[u8], &str); 12] = [
        (b"{ not json", "is not valid JSON"),
        (b"{\"a\": 1,}", "is not valid JSON"),
        (b"// note\n{}", "is not valid JSON"),
        (b"[]", "does not hold a JSON object"),
        (b"\"text\"", "does not hold a JSON object"),
        (b"{\"hooks\": []}", "`hooks` setting that is not an object"),
        (b"{\"hooks\": {\"Stop\": {}}}", "`hooks.Stop` setting that is not a list"),
        (b"{\"hooks\": {\"Stop\": [\"say done\"]}}", "entry under `hooks.Stop` that is not an object"),
        (b"{\"theme\": \"dark\", \"theme\": \"light\"}", "has the key \"theme\" twice"),
        (b"{\"hooks\": {}, \"a\": {\"k\": 1, \"k\": 2}}", "has the key \"k\" twice"),
        (b"{\"hooks\": {\"Stop\": []}, \"hooks\": {}}", "has the key \"hooks\" twice"),
        (b"{\"theme\": \"\xff\xfe\"}", "is not UTF-8 text"),
    ];
    for (bytes, reason) in cases {
        fs::write(&settings, bytes).unwrap();
        let err = plan_claude_connect(&settings, &program, COMPANION).unwrap_err().to_string();
        assert!(err.contains(reason), "{:?}: {err}", String::from_utf8_lossy(bytes));
        assert!(connect_claude_settings(&settings, &program, COMPANION).is_err());
        assert_eq!(fs::read(&settings).unwrap(), bytes);
        assert!(scratch.backups().is_empty());
        assert!(scratch.leftovers().is_empty());
    }

    // The same key twice is refused on the way out as well.
    let twice = format!(
        "{{\"a\": 1, \"a\": 2, \"hooks\": {{\"Stop\": [{{\"hooks\": [{{\"type\": \"command\", \"command\": \"{}\"}}]}}]}}}}",
        hook_command(&program, "stop", COMPANION)
    );
    fs::write(&settings, &twice).unwrap();
    let err = format!("{:#}", disconnect_claude_settings(&settings, &program).unwrap_err());
    assert!(err.contains("twice"), "{err}");
    assert_eq!(fs::read_to_string(&settings).unwrap(), twice);
    assert!(scratch.backups().is_empty());
}

#[test]
fn a_very_long_file_shows_every_changed_line_and_little_else() {
    let scratch = Scratch::new("long");
    let program = scratch.program();
    let settings = scratch.settings();
    let mut original = String::from("{\n  \"permissions\": {\n    \"allow\": [\n");
    for n in 0..2100 {
        original.push_str(&format!("      \"Bash(tool-{n}:*)\",\n"));
    }
    original.push_str("      \"Bash(ls:*)\"\n    ]\n  },\n  \"theme\": \"dark\"\n}\n");
    fs::write(&settings, &original).unwrap();

    let plan = plan_claude_connect(&settings, &program, COMPANION).unwrap();
    let shown = plan.difference(3);
    assert!(shown.lines().count() < 60, "only the changed place is shown:\n{shown}");
    assert!(shown.contains("-   \"theme\": \"dark\"\n+   \"theme\": \"dark\",\n+   \"hooks\": {\n"), "{shown}");
    for (_, flag) in [("", "post-tool-use"), ("", "post-tool-use-failure"), ("", "stop")] {
        let line = format!("+             \"command\": {}", serde_json::to_string(&hook_command(&program, flag, COMPANION)).unwrap());
        assert!(shown.contains(&line), "{line}\n{shown}");
    }
    let added = shown.lines().filter(|line| line.starts_with("+ ")).count();
    assert_eq!(added, plan.edits[0].insert.lines().count(), "every added line is shown");

    // A file all on one very long line shows the text that is added, not the line.
    let one_line = format!("{{\"allow\":[{}],\"theme\":\"dark\"}}", vec!["\"Bash(ls:*)\""; 4000].join(","));
    fs::write(&settings, &one_line).unwrap();
    let plan = plan_claude_connect(&settings, &program, COMPANION).unwrap();
    let shown = plan.difference(3);
    assert!(shown.len() < 3000, "{}", shown.len());
    assert!(shown.contains("only the text that changes is shown"), "{shown}");
    assert!(shown.contains(&format!("+ {}", plan.edits[0].insert)), "{shown}");
}

// ---------------------------------------------------------------------------------------
// Hooks that are there and would not work
// ---------------------------------------------------------------------------------------

fn settings_with(commands: &[(&str, String)], extra: &str) -> String {
    let events: Vec<String> = commands
        .iter()
        .map(|(event, command)| {
            format!(
                "    \"{event}\": [\n      {{\n        \"matcher\": \"*\",\n        \"hooks\": [\n          {{\n            \"type\": \"command\",\n            \"command\": {}\n          }}\n        ]\n      }}\n    ]",
                serde_json::to_string(command).unwrap()
            )
        })
        .collect();
    format!("{{\n{extra}  \"hooks\": {{\n{}\n  }},\n  \"theme\": \"dark\"\n}}\n", events.join(",\n"))
}

#[test]
fn hooks_count_as_working_only_when_all_three_can_run_and_send_to_this_companion() {
    let scratch = Scratch::new("working");
    let program = scratch.program();
    let settings = scratch.settings();
    let all = |program: &str, server: &str| {
        vec![
            ("PostToolUse", hook_command(program, "post-tool-use", server)),
            ("PostToolUseFailure", hook_command(program, "post-tool-use-failure", server)),
            ("Stop", hook_command(program, "stop", server)),
        ]
    };

    fs::write(&settings, settings_with(&all(&program, COMPANION), "")).unwrap();
    let report = inspect_claude_hooks(&settings, &program, Some(COMPANION)).unwrap();
    assert!(report.records_runs());
    assert_eq!(report.why_not(), None);
    assert_eq!(report.failuremode_hooks(), 3);

    // The program has gone.
    let gone = scratch.dir.join("old/failuremode").to_string_lossy().into_owned();
    fs::write(&settings, settings_with(&all(&gone, COMPANION), "")).unwrap();
    let report = inspect_claude_hooks(&settings, &program, Some(COMPANION)).unwrap();
    assert!(!report.records_runs());
    assert_eq!(report.failuremode_hooks(), 3, "they are still ours");
    assert_eq!(report.why_not().unwrap(), format!("will not run: the program {gone} is not there"));

    // The program is there and cannot be run.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let plain = scratch.dir.join("plain/failuremode");
        fs::create_dir_all(plain.parent().unwrap()).unwrap();
        fs::write(&plain, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&plain, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&settings, settings_with(&all(&plain.to_string_lossy(), COMPANION), "")).unwrap();
        let report = inspect_claude_hooks(&settings, &program, Some(COMPANION)).unwrap();
        assert!(report.why_not().unwrap().contains("not marked as a program that can be run"));
    }

    // It sends runs somewhere else.
    fs::write(&settings, settings_with(&all(&program, "http://127.0.0.1:4739"), "")).unwrap();
    let report = inspect_claude_hooks(&settings, &program, Some(COMPANION)).unwrap();
    assert!(!report.records_runs());
    let why = report.why_not().unwrap();
    assert_eq!(why, format!("send their runs somewhere else: to http://127.0.0.1:4739, and this FailureMode is at {COMPANION}"));
    assert!(inspect_claude_hooks(&settings, &program, None).unwrap().records_runs(), "no address to compare with");

    // One event is missing.
    fs::write(&settings, settings_with(&all(&program, COMPANION)[..2], "")).unwrap();
    let report = inspect_claude_hooks(&settings, &program, Some(COMPANION)).unwrap();
    assert!(!report.records_runs());
    assert_eq!(report.why_not().unwrap(), "are not complete: there is no FailureMode hook for Stop");

    // Claude Code is told to run no hooks.
    fs::write(&settings, settings_with(&all(&program, COMPANION), "  \"disableAllHooks\": true,\n")).unwrap();
    let report = inspect_claude_hooks(&settings, &program, Some(COMPANION)).unwrap();
    assert!(!report.records_runs());
    assert!(report.why_not().unwrap().contains("disableAllHooks"));

    // A path with a space, written without quotes.
    let spaced = scratch.program_in("My Tools");
    let unquoted = vec![
        ("PostToolUse", format!("{spaced} hook --event post-tool-use --server {COMPANION}")),
        ("PostToolUseFailure", format!("{spaced} hook --event post-tool-use-failure --server {COMPANION}")),
        ("Stop", format!("{spaced} hook --event stop --server {COMPANION}")),
    ];
    fs::write(&settings, settings_with(&unquoted, "")).unwrap();
    let report = inspect_claude_hooks(&settings, &spaced, Some(COMPANION)).unwrap();
    assert_eq!(report.failuremode_hooks(), 3);
    assert!(report.why_not().unwrap().contains("written without quotes"), "{:?}", report.why_not());

    // No file, and a file with only somebody else's hook.
    fs::remove_file(&settings).unwrap();
    let report = inspect_claude_hooks(&settings, &program, Some(COMPANION)).unwrap();
    assert!(!report.records_runs() && report.why_not().is_none());
    fs::write(&settings, settings_with(&[("Stop", "/opt/acme/not-failuremode-wrapper hook --event stop --quiet".to_string())], "")).unwrap();
    let report = inspect_claude_hooks(&settings, &program, Some(COMPANION)).unwrap();
    assert_eq!((report.failuremode_hooks(), report.other_hooks), (0, 1));
}

#[test]
fn a_hook_that_would_not_work_is_rewritten_in_place_and_nothing_else_moves() {
    let scratch = Scratch::new("repair");
    let program = scratch.program();
    let settings = scratch.settings();
    let gone = "/Users/you/old place/failuremode";
    let original = settings_with(
        &[
            ("Stop", format!("{gone} hook --event stop --server {COMPANION}")),
            ("PostToolUse", hook_command(&program, "post-tool-use", "http://127.0.0.1:4739")),
            ("PreToolUse", "/opt/acme/not-failuremode-wrapper hook --event stop --quiet".to_string()),
        ],
        "  \"big\": 123456789012345678901234567890,\n",
    );
    fs::write(&settings, &original).unwrap();

    let plan = plan_claude_connect(&settings, gone, COMPANION).unwrap();
    // `gone` is the program asked for here, so only the quoting and the address are wrong.
    assert_eq!(plan.added_events, ["PostToolUseFailure"]);
    let events: Vec<&str> = plan.repaired.iter().map(|hook| hook.event).collect();
    assert_eq!(events, ["PostToolUse", "Stop"]);

    let plan = plan_claude_connect(&settings, &program, COMPANION).unwrap();
    assert_eq!(plan.added_events, ["PostToolUseFailure", "Stop"], "the old program's hook is not ours to rewrite unless it is a real file");
    assert_eq!(plan.repaired.len(), 1);
    assert_eq!(plan.repaired[0].event, "PostToolUse");
    assert!(plan.repaired[0].why.contains("http://127.0.0.1:4739"));

    let shown = plan.difference(2);
    let old_line = format!("-             \"command\": {}", serde_json::to_string(&hook_command(&program, "post-tool-use", "http://127.0.0.1:4739")).unwrap());
    let new_line = format!("+             \"command\": {}", serde_json::to_string(&hook_command(&program, "post-tool-use", COMPANION)).unwrap());
    assert!(shown.contains(&old_line) && shown.contains(&new_line), "{shown}");

    apply_claude_connect(&plan).unwrap();
    let after = fs::read_to_string(&settings).unwrap();
    assert!(after.contains("\"big\": 123456789012345678901234567890,"));
    assert!(after.contains("not-failuremode-wrapper hook --event stop --quiet"));
    assert!(after.contains(&format!("{gone} hook --event stop")), "the hook that is not ours stays");
    assert_eq!(ours_in(&after, &program).to_string(), ALL_THREE);
    // Line for line, the only lines that differ are the repaired command and what was added.
    let before_lines: Vec<&str> = original.lines().collect();
    let kept = after.lines().filter(|line| before_lines.contains(line)).count();
    assert!(kept >= before_lines.len() - 3, "kept {kept} of {}", before_lines.len());
    assert!(inspect_claude_hooks(&settings, &program, Some(COMPANION)).unwrap().records_runs());
}

// ---------------------------------------------------------------------------------------
// The write
// ---------------------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn the_new_file_takes_the_old_ones_place_whole_and_keeps_its_permissions() {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let scratch = Scratch::new("atomic");
    let program = scratch.program();
    let settings = scratch.settings();
    let original = "{\n  \"theme\": \"dark\"\n}\n";
    fs::write(&settings, original).unwrap();
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o600)).unwrap();
    let old_inode = fs::metadata(&settings).unwrap().ino();
    // Somebody reading the file while it is replaced.
    let mut reader = fs::File::open(&settings).unwrap();

    let result = connect_claude_settings(&settings, &program, COMPANION).unwrap();

    let metadata = fs::metadata(&settings).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600, "the file keeps its permissions");
    assert_ne!(metadata.ino(), old_inode, "a new file took the old one's place");
    let mut seen = String::new();
    reader.read_to_string(&mut seen).unwrap();
    assert_eq!(seen, original, "the old file was never cut short or written over");
    assert!(scratch.leftovers().is_empty());
    let backup = result.backup_path.unwrap();
    assert_eq!(fs::read_to_string(&backup).unwrap(), original);
    assert_eq!(fs::metadata(&backup).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(ours_in(&fs::read_to_string(&settings).unwrap(), &program).to_string(), ALL_THREE);
}

#[test]
fn a_file_changed_while_the_new_one_is_being_written_is_left_as_the_other_writer_left_it() {
    let scratch = Scratch::new("raced");
    let program = scratch.program();
    let settings = scratch.settings();
    fs::write(&settings, "{}").unwrap();
    let plan = plan_claude_connect(&settings, &program, COMPANION).unwrap();

    // Changed before the write starts.
    fs::write(&settings, "{ }").unwrap();
    let err = apply_claude_connect(&plan).unwrap_err();
    assert_eq!(err.downcast_ref::<ApplyFailure>(), Some(&ApplyFailure::Stale));
    assert_eq!(fs::read_to_string(&settings).unwrap(), "{ }");
    assert!(scratch.backups().is_empty(), "no backup of a file that was not changed");

    // Changed between writing the temporary file and putting it in place.
    let other_writer = || {
        fs::write(&settings, "{\"theirs\": true}").unwrap();
        false
    };
    let err = replace_file(&settings, b"{\"ours\": true}", other_writer).unwrap_err();
    assert_eq!(err, ApplyFailure::Stale);
    assert_eq!(fs::read_to_string(&settings).unwrap(), "{\"theirs\": true}");
    assert!(scratch.leftovers().is_empty(), "the temporary file is cleaned up");

    // Gone altogether.
    fs::remove_file(&settings).unwrap();
    assert!(apply_claude_connect(&plan).is_err());
    assert!(!settings.exists());

    // Undo never takes back somebody else's change.
    fs::write(&settings, "{}").unwrap();
    let plan = plan_claude_connect(&settings, &program, COMPANION).unwrap();
    apply_claude_connect(&plan).unwrap();
    fs::write(&settings, "{\"theirs\": true}").unwrap();
    assert!(undo_claude_connect(&plan).is_err());
    assert_eq!(fs::read_to_string(&settings).unwrap(), "{\"theirs\": true}");
}

#[test]
fn a_plan_writes_nothing_and_undo_puts_back_the_first_bytes() {
    let scratch = Scratch::new("plan");
    let program = scratch.program();
    let settings = scratch.settings();
    let original = "{\n\t\"theme\": \"dark\"  }";
    fs::write(&settings, original).unwrap();

    let plan = plan_claude_connect(&settings, &program, COMPANION).unwrap();
    assert_eq!(plan.before.as_deref(), Some(original.as_bytes()));
    assert_eq!(plan.added_events, ["PostToolUse", "PostToolUseFailure", "Stop"]);
    assert_eq!(fs::read_to_string(&settings).unwrap(), original, "a plan writes nothing");
    assert!(scratch.backups().is_empty(), "a plan makes no backup");

    apply_claude_connect(&plan).unwrap();
    undo_claude_connect(&plan).unwrap();
    assert_eq!(fs::read_to_string(&settings).unwrap(), original);

    let fresh = scratch.dir.join("fresh/settings.json");
    let plan = plan_claude_connect(&fresh, &program, COMPANION).unwrap();
    assert_eq!(plan.before, None);
    let result = apply_claude_connect(&plan).unwrap();
    assert!(result.backup_path.is_none(), "there was nothing to back up");
    assert_eq!(ours_in(&fs::read_to_string(&fresh).unwrap(), &program).to_string(), ALL_THREE);
    undo_claude_connect(&plan).unwrap();
    assert!(!fresh.exists());

    // An empty file is filled in, and a backup of the empty file is kept.
    fs::write(&settings, "").unwrap();
    let result = connect_claude_settings(&settings, &program, COMPANION).unwrap();
    assert_eq!(fs::read(result.backup_path.unwrap()).unwrap(), b"");
    assert_eq!(ours_in(&fs::read_to_string(&settings).unwrap(), &program).to_string(), ALL_THREE);
}

#[test]
fn the_newest_backup_that_holds_something_is_found_beside_an_empty_file() {
    let scratch = Scratch::new("backup");
    let settings = scratch.settings();
    assert_eq!(newest_connect_backup(&settings), None);
    fs::write(scratch.dir.join("settings.json.failuremode.20260101T000000Z.bak"), "{\"a\": 1}").unwrap();
    fs::write(scratch.dir.join("settings.json.failuremode.20260102T000000Z.bak"), "{\"a\": 2}").unwrap();
    fs::write(scratch.dir.join("settings.json.failuremode.20260103T000000Z.bak"), " \n").unwrap();
    fs::write(scratch.dir.join("settings.json.other.20260104T000000Z.bak"), "{\"a\": 4}").unwrap();
    let (found, size) = newest_connect_backup(&settings).unwrap();
    assert!(found.ends_with("settings.json.failuremode.20260102T000000Z.bak"));
    assert_eq!(size, 8);
}

// ---------------------------------------------------------------------------------------
// Links
// ---------------------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_link_to_a_file_is_followed_and_survives_and_any_other_link_is_refused() {
    use std::os::unix::fs::symlink;

    let scratch = Scratch::new("links");
    let program = scratch.program();
    let settings = scratch.settings();
    let dotfiles = scratch.dir.join("dotfiles");
    fs::create_dir_all(&dotfiles).unwrap();
    let real = dotfiles.join("claude-settings.json");
    let original = "{\n  \"theme\": \"dark\"\n}\n";
    fs::write(&real, original).unwrap();
    symlink(&real, &settings).unwrap();

    let plan = plan_claude_connect(&settings, &program, COMPANION).unwrap();
    assert_eq!(plan.link_to.as_deref(), Some(real.as_path()));
    assert_eq!(plan.write_path, real);
    let result = apply_claude_connect(&plan).unwrap();
    assert!(fs::symlink_metadata(&settings).unwrap().file_type().is_symlink(), "the link is still a link");
    assert_eq!(fs::read_link(&settings).unwrap(), real);
    assert_eq!(fs::read_to_string(&real).unwrap(), plan.after, "the change went to the real file");
    let backup = result.backup_path.unwrap();
    assert_eq!(backup.parent(), settings.parent(), "the backup is beside the path the person knows");
    assert_eq!(fs::read_to_string(&backup).unwrap(), original);
    assert!(fs::read_dir(&dotfiles).unwrap().count() == 1, "nothing is left in the real file's folder");

    let undone = disconnect_claude_settings(&settings, &program).unwrap();
    assert_eq!(undone.removed, 3);
    assert!(fs::symlink_metadata(&settings).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(&real).unwrap(), original);

    // A link to nowhere, to a folder, and round in a circle. Nothing is made or changed.
    let cases: [(&str, PathBuf, &str); 3] = [
        ("dangling", scratch.dir.join("existing-folder/not-there.json"), "is a link to a file that is not there"),
        ("folder", dotfiles.clone(), "is a link to a folder"),
        ("loop", scratch.dir.join("loop/settings.json"), "is a link that leads back to itself"),
    ];
    fs::create_dir_all(scratch.dir.join("existing-folder")).unwrap();
    for (name, to, reason) in cases {
        let link_dir = scratch.dir.join(name);
        fs::create_dir_all(&link_dir).unwrap();
        let link = link_dir.join("settings.json");
        symlink(&to, &link).unwrap();
        let err = plan_claude_connect(&link, &program, COMPANION).unwrap_err().to_string();
        assert!(err.contains(reason), "{name}: {err}");
        assert!(connect_claude_settings(&link, &program, COMPANION).is_err(), "{name}");
        assert!(disconnect_claude_settings(&link, &program).is_err(), "{name}");
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "{name}");
        assert_eq!(fs::read_dir(&link_dir).unwrap().count(), 1, "{name}: nothing was made beside the link");
    }
    assert!(!scratch.dir.join("existing-folder/not-there.json").exists(), "nothing is created through a link");

    // A folder where the file should be.
    let folder = scratch.dir.join("is-a-folder/settings.json");
    fs::create_dir_all(&folder).unwrap();
    let err = plan_claude_connect(&folder, &program, COMPANION).unwrap_err().to_string();
    assert!(err.contains("is a folder, not a file"), "{err}");

    // A file with a second name is said to have one.
    let twin = scratch.dir.join("twin.json");
    fs::hard_link(&real, &twin).unwrap();
    assert!(plan_claude_connect(&real, &program, COMPANION).unwrap().has_other_names);
}

// ---------------------------------------------------------------------------------------
// Disconnect
// ---------------------------------------------------------------------------------------

#[test]
fn disconnect_takes_out_our_hooks_and_never_a_lookalike() {
    let scratch = Scratch::new("disconnect");
    let program = scratch.program();
    let settings = scratch.settings();
    let lookalike = "/opt/acme/not-failuremode-wrapper hook --event stop --quiet";
    let original = settings_with(
        &[
            ("Stop", lookalike.to_string()),
            ("PreToolUse", "say done".to_string()),
        ],
        "  \"big\": 123456789012345678901234567890,\n",
    );
    fs::write(&settings, &original).unwrap();
    assert_eq!(count_failuremode_claude_hooks(&settings, &program).unwrap(), 0);
    let nothing = disconnect_claude_settings(&settings, &program).unwrap();
    assert!(!nothing.changed);
    assert_eq!(fs::read_to_string(&settings).unwrap(), original);

    connect_claude_settings(&settings, &program, COMPANION).unwrap();
    assert_eq!(count_failuremode_claude_hooks(&settings, &program).unwrap(), 3);
    for backup in scratch.backups() {
        fs::remove_file(backup).unwrap();
    }
    let undone = disconnect_claude_settings(&settings, &program).unwrap();
    assert_eq!(undone.removed, 3);
    assert_eq!(fs::read_to_string(&settings).unwrap(), original, "the lookalike and every other byte stay");
    assert!(scratch.leftovers().is_empty());

    // One of ours beside one of somebody else's in the same entry: only ours goes.
    let shared = format!(
        "{{\n  \"hooks\": {{\n    \"Stop\": [\n      {{\n        \"hooks\": [\n          {{ \"type\": \"command\", \"command\": \"say done\" }},\n          {{ \"type\": \"command\", \"command\": {} }}\n        ]\n      }}\n    ]\n  }}\n}}\n",
        serde_json::to_string(&hook_command(&program, "stop", COMPANION)).unwrap()
    );
    fs::write(&settings, &shared).unwrap();
    assert_eq!(disconnect_claude_settings(&settings, &program).unwrap().removed, 1);
    assert_eq!(
        fs::read_to_string(&settings).unwrap(),
        "{\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          { \"type\": \"command\", \"command\": \"say done\" }\n        ]\n      }\n    ]\n  }\n}\n"
    );
}

// ---------------------------------------------------------------------------------------
// Files that hold almost nothing, or nothing that can be read
// ---------------------------------------------------------------------------------------

/// Previews and applies a connect on a file with exactly these bytes. Whatever the bytes
/// are, this returns: a panic anywhere fails the test that called it.
fn preview_and_apply(label: &str, bytes: &[u8]) -> Result<(), String> {
    let scratch = Scratch::new("degenerate");
    let program = scratch.program();
    let path = scratch.settings();
    fs::write(&path, bytes).unwrap();

    let plan = match plan_claude_connect(&path, &program, COMPANION) {
        Ok(plan) => plan,
        Err(refusal) => {
            // A refusal leaves the file as it was and makes no backup.
            assert_eq!(fs::read(&path).unwrap(), bytes, "{label}: a refused file is untouched");
            assert!(scratch.backups().is_empty(), "{label}");
            return Err(format!("{refusal:#}"));
        }
    };
    let shown = plan.difference(3);
    assert!(plan.changes_hooks(), "{label}: a file with no hooks gets them");
    assert!(shown.contains("+ "), "{label}: the preview shows added lines:\n{shown}");
    assert!(!shown.contains('\u{feff}'), "{label}: a byte order mark is not shown as a line");

    apply_claude_connect(&plan).unwrap_or_else(|err| panic!("{label}: {err:#}"));
    let written = fs::read_to_string(&path).unwrap();
    assert_eq!(written, plan.after, "{label}");
    let text = written.strip_prefix('\u{feff}').unwrap_or(&written);
    let root: Value = serde_json::from_str(text).unwrap_or_else(|err| panic!("{label}: {err}\n{text}"));
    assert!(root["hooks"].is_object(), "{label}");
    let report = inspect_claude_hooks(&path, &program, Some(COMPANION)).unwrap();
    assert!(report.records_runs(), "{label}");
    assert_eq!(report.failuremode_hooks(), 3, "{label}: one hook an event");
    // Every byte that was in the file is still in it, in order.
    assert!(only_insertions(bytes, written.as_bytes(), 8), "{label}: nothing that was there is gone");
    Ok(())
}

#[test]
fn no_file_however_empty_or_broken_stops_a_preview_or_an_apply() {
    let bom = "\u{feff}";
    let megabyte_of_spaces = " ".repeat(1024 * 1024);
    let editable: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("one space", b" ".to_vec()),
        ("one newline", b"\n".to_vec()),
        ("byte order mark only", bom.as_bytes().to_vec()),
        ("byte order mark and a newline", format!("{bom}\n").into_bytes()),
        ("byte order mark and blank lines", format!("{bom}\r\n \t\r\n").into_bytes()),
        ("blank lines only", b"\n\n  \t".to_vec()),
        ("a megabyte of spaces", megabyte_of_spaces.clone().into_bytes()),
        ("an empty object", b"{}".to_vec()),
        ("an empty object after a byte order mark", format!("{bom}{{}}").into_bytes()),
        ("an empty object after a byte order mark, with a newline", format!("{bom}{{}}\n").into_bytes()),
        ("an empty object on two lines", b"{\n}".to_vec()),
        ("an empty object inside a megabyte of spaces", format!("{megabyte_of_spaces}{{}}{megabyte_of_spaces}").into_bytes()),
        ("a setting written in another script", "{\"name\": \"\u{00e9}\u{4e2d}\u{1f600}\"}".as_bytes().to_vec()),
    ];
    for (label, bytes) in &editable {
        preview_and_apply(label, bytes).unwrap_or_else(|refusal| panic!("{label} was refused: {refusal}"));
    }

    let refused: Vec<(&str, Vec<u8>)> = vec![
        ("one brace", b"{".to_vec()),
        ("one closing brace", b"}".to_vec()),
        ("one letter", b"x".to_vec()),
        ("one quote", b"\"".to_vec()),
        ("one backslash", b"\\".to_vec()),
        ("one NUL byte", vec![0]),
        ("NUL bytes", vec![0; 64]),
        ("NUL bytes inside an object", b"{\0\0\0}".to_vec()),
        ("one byte that is not UTF-8", vec![0xff]),
        ("bytes that are not UTF-8", vec![0xff, 0xfe, 0x00, 0x7b, 0x00, 0x7d]),
        ("half of a byte order mark", vec![0xef, 0xbb]),
        ("a byte order mark and a lone brace", format!("{bom}{{").into_bytes()),
        ("two byte order marks", format!("{bom}{bom}").into_bytes()),
        ("a list", b"[]".to_vec()),
        ("a number", b"7".to_vec()),
        ("a string that never ends", b"{\"a\": \"".to_vec()),
        ("an escape at the very end", b"{\"a\\".to_vec()),
    ];
    for (label, bytes) in &refused {
        let refusal = preview_and_apply(label, bytes).expect_err(label);
        assert!(!refusal.is_empty(), "{label}");
    }

    // Every way of cutting a real settings file short, in the middle of a character too,
    // with and without a byte order mark in front. Each is refused or edited, never a panic.
    let whole = "{\n  \"name\": \"caf\u{00e9} \u{4e2d}\u{6587} \u{1f600}\",\n  \"hooks\": {\n    \"PostToolUse\": [\n      {\"matcher\": \"Bash\", \"hooks\": [{\"type\": \"command\", \"command\": \"echo hi\"}]}\n    ]\n  },\n  \"n\": [1, 2.50, {\"deep\": [true, null]}]\n}\n";
    let mut edited = 0;
    for cut in 0..=whole.len() {
        for prefix in ["", bom] {
            let mut bytes = prefix.as_bytes().to_vec();
            bytes.extend_from_slice(&whole.as_bytes()[..cut]);
            if preview_and_apply(&format!("cut at {cut}"), &bytes).is_ok() {
                edited += 1;
            }
        }
    }
    assert!(edited >= 2, "the whole file, at least, is edited: {edited}");
}

#[test]
fn a_number_too_large_and_nesting_too_deep_are_refused_without_being_called_invalid() {
    let deep = format!("{{\"a\": {}1{}}}", "[".repeat(300), "]".repeat(300));
    for (label, text) in [("1e400", "{\"n\": 1e400}".to_string()), ("300 lists deep", deep)] {
        let scratch = Scratch::new("limits");
        let program = scratch.program();
        fs::write(scratch.settings(), &text).unwrap();
        let refusal = format!("{:#}", plan_claude_connect(&scratch.settings(), &program, COMPANION).unwrap_err());
        assert!(refusal.contains("has a number or a depth this tool does not handle"), "{label}: {refusal}");
        assert!(!refusal.contains("not valid JSON"), "{label}: {refusal}");
        assert_eq!(fs::read_to_string(scratch.settings()).unwrap(), text, "{label}");
    }
    // Text that really is not JSON is still called that.
    let scratch = Scratch::new("limits");
    let program = scratch.program();
    fs::write(scratch.settings(), "{\"a\": tru}").unwrap();
    let refusal = format!("{:#}", plan_claude_connect(&scratch.settings(), &program, COMPANION).unwrap_err());
    assert!(refusal.contains("is not valid JSON"), "{refusal}");
}

// ---------------------------------------------------------------------------------------
// Hooks of ours that were changed so they no longer run for every tool, or at all
// ---------------------------------------------------------------------------------------

/// A settings file with our three hooks, where the entry and the hook for `PostToolUse` are
/// written by the caller.
fn settings_with_post_tool_use(program: &str, entry: &str) -> String {
    let command = |flag: &str| serde_json::to_string(&hook_command(program, flag, COMPANION)).unwrap();
    let entry = entry.replace("COMMAND", &command("post-tool-use"));
    format!(
        "{{\n  \"hooks\": {{\n    \"PostToolUse\": [\n      {entry}\n    ],\n    \"PostToolUseFailure\": [\n      {{\"matcher\": \"*\", \"hooks\": [{{\"type\": \"command\", \"command\": {}}}]}}\n    ],\n    \"Stop\": [\n      {{\"matcher\": \"anything\", \"hooks\": [{{\"type\": \"command\", \"command\": {}}}]}}\n    ]\n  }}\n}}\n",
        command("post-tool-use-failure"),
        command("stop"),
    )
}

#[test]
fn a_hook_set_to_run_for_some_tools_only_or_not_as_a_program_is_reported_and_repaired() {
    // What `connect` writes, and the two other ways of saying "every tool", all work. So
    // does a matcher on Stop, which Claude Code takes no notice of.
    for entry in [
        r#"{"matcher": "*", "hooks": [{"type": "command", "command": COMMAND}]}"#,
        r#"{"matcher": "", "hooks": [{"type": "command", "command": COMMAND}]}"#,
        r#"{"hooks": [{"type": "command", "command": COMMAND}]}"#,
    ] {
        let scratch = Scratch::new("matcher-ok");
        let program = scratch.program();
        fs::write(scratch.settings(), settings_with_post_tool_use(&program, entry)).unwrap();
        let report = inspect_claude_hooks(&scratch.settings(), &program, Some(COMPANION)).unwrap();
        assert!(report.records_runs(), "{entry}: {:?}", report.why_not());
        assert!(!plan_claude_connect(&scratch.settings(), &program, COMPANION).unwrap().changes_hooks(), "{entry}");
    }

    let cases = [
        (r#"{"matcher": "Bash", "hooks": [{"type": "command", "command": COMMAND}]}"#, "has the matcher \"Bash\""),
        (r#"{"matcher": "NoSuchTool", "hooks": [{"type": "command", "command": COMMAND}]}"#, "has the matcher \"NoSuchTool\""),
        (r#"{"matcher": 7, "hooks": [{"type": "command", "command": COMMAND}]}"#, "has the matcher something that is not text"),
        (r#"{"matcher": "*", "hooks": [{"type": "prompt", "command": COMMAND}]}"#, "has the type \"prompt\""),
        (r#"{"matcher": "*", "hooks": [{"command": COMMAND}]}"#, "has no `type`"),
        (r#"{"matcher": "*", "hooks": [{"command": COMMAND, "type": null}]}"#, "has the type something that is not text"),
        (r#"{"matcher": "Edit|Write", "hooks": [{"command": COMMAND, "timeout": 5}]}"#, "has no `type`"),
        // Somebody else's hook shares the entry: its matcher is theirs.
        (r#"{"matcher": "Bash", "hooks": [{"type": "command", "command": "echo theirs"}, {"type": "command", "command": COMMAND}]}"#, "has the matcher \"Bash\""),
        (r#"{"matcher": "Bash", "hooks": [{"type": "command", "command": COMMAND}, {"type": "command", "command": "echo theirs"}]}"#, "has the matcher \"Bash\""),
    ];
    for (entry, why) in cases {
        let scratch = Scratch::new("altered");
        let program = scratch.program();
        let before = settings_with_post_tool_use(&program, entry);
        fs::write(scratch.settings(), &before).unwrap();

        let report = inspect_claude_hooks(&scratch.settings(), &program, Some(COMPANION)).unwrap();
        assert!(!report.records_runs(), "{entry} does not count as working");
        let said = report.why_not().unwrap();
        assert!(said.starts_with("have been altered: the hook for PostToolUse") && said.contains(why), "{entry}: {said}");

        let plan = plan_claude_connect(&scratch.settings(), &program, COMPANION).unwrap();
        assert!(plan.changes_hooks(), "{entry}: a repair is offered");
        assert_eq!(plan.repaired.len(), 1, "{entry}");
        assert_eq!(plan.repaired[0].event, "PostToolUse");
        assert!(plan.repaired[0].why.contains(why), "{entry}: {}", plan.repaired[0].why);
        assert!(plan.added_events.is_empty(), "{entry}");
        apply_claude_connect(&plan).unwrap();

        let after = fs::read_to_string(scratch.settings()).unwrap();
        let report = inspect_claude_hooks(&scratch.settings(), &program, Some(COMPANION)).unwrap();
        assert!(report.records_runs(), "{entry} repaired: {:?}\n{after}", report.why_not());
        assert_eq!(report.failuremode_hooks(), 3, "{entry}: still one hook an event\n{after}");
        // Somebody else's hook keeps its command and its matcher.
        let root: Value = serde_json::from_str(&after).unwrap();
        if entry.contains("echo theirs") {
            let theirs = root["hooks"]["PostToolUse"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["hooks"].to_string().contains("echo theirs"))
                .expect("their entry is still there");
            assert_eq!(theirs["matcher"], "Bash", "{after}");
            assert_eq!(theirs["hooks"].as_array().unwrap().len(), 1, "our hook moved out: {after}");
        }
        // The other two events were not touched: every line of them is as it was.
        for line in before.lines().filter(|line| line.contains("post-tool-use-failure") || line.contains("--event stop")) {
            assert!(after.contains(line), "{entry}: {line}");
        }
        // A second look finds nothing left to do.
        assert!(!plan_claude_connect(&scratch.settings(), &program, COMPANION).unwrap().changes_hooks(), "{entry}");
    }
}

// ---------------------------------------------------------------------------------------
// Backups
// ---------------------------------------------------------------------------------------

#[test]
fn only_the_newest_five_backups_failuremode_made_are_kept_and_no_other_file_is_deleted() {
    use fm_capture::claude_settings::{prune_backups, BACKUPS_KEPT};
    assert_eq!(BACKUPS_KEPT, 5);
    let scratch = Scratch::new("backups");
    let program = scratch.program();
    let path = scratch.settings();
    fs::write(&path, "{\"theme\": \"dark\"}\n").unwrap();

    // Files a person or another program left beside the settings file. None is ours.
    let not_ours = [
        "settings.json.bak",
        "settings.json.failuremode.bak",
        "settings.json.failuremode.mine.bak",
        "settings.json.failuremode.20200101T000000Z.bak.txt",
        "settings.json.failuremode.2020-01-01.bak",
        "settings.json.other-tool.20200101T000000Z.bak",
        "other.json.failuremode.20200101T000000Z.bak",
        "settings.json.failuremode.20200101T000000Z-x.bak",
    ];
    for name in not_ours {
        fs::write(scratch.dir.join(name), "keep me").unwrap();
    }
    // A folder and a link with a backup's name are not files of ours either.
    fs::create_dir(scratch.dir.join("settings.json.failuremode.20200102T000000Z.bak")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(scratch.dir.join("settings.json.bak"), scratch.dir.join("settings.json.failuremode.20200103T000000Z.bak")).unwrap();
    // Old backups of ours, from both commands, two of them made in the same second.
    let old_ours = [
        "settings.json.failuremode.20210101T000000Z.bak",
        "settings.json.failuremode.20210101T000000Z-2.bak",
        "settings.json.failuremode-disconnect.20210102T000000Z.bak",
        "settings.json.failuremode.20210103T000000Z.bak",
    ];
    for name in old_ours {
        fs::write(scratch.dir.join(name), "{}").unwrap();
    }

    // Six rounds of connect and disconnect make twelve more.
    let mut said_so = false;
    for _ in 0..6 {
        let connected = connect_claude_settings(&path, &program, COMPANION).unwrap();
        said_so |= connected.backups_removed > 0 && connected.summary.contains("keeps the newest 5 backups");
        let disconnected = disconnect_claude_settings(&path, &program).unwrap();
        said_so |= disconnected.summary.contains("keeps the newest 5 backups");
    }
    assert!(said_so, "the answer says older backups were deleted");

    let names: Vec<String> = fs::read_dir(&scratch.dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    for name in not_ours {
        assert!(names.contains(&name.to_string()), "{name} was not ours to delete");
        assert_eq!(fs::read_to_string(scratch.dir.join(name)).unwrap(), "keep me");
    }
    assert!(scratch.dir.join("settings.json.failuremode.20200102T000000Z.bak").is_dir());
    for name in old_ours {
        assert!(!names.contains(&name.to_string()), "{name} is older than the newest five");
    }
    let ours: Vec<&String> = names
        .iter()
        .filter(|name| name.starts_with("settings.json.failuremode") && name.ends_with(".bak") && name.contains(".202") && !name.contains("2020"))
        .collect();
    assert_eq!(ours.len(), 5, "{ours:?}");
    // The file itself ends as it began, and nothing is left to prune.
    assert_eq!(fs::read_to_string(&path).unwrap(), "{\"theme\": \"dark\"}\n");
    assert_eq!(prune_backups(&path), 0);
}
