//! Coverage for the shipped rules file, `crs probe`, `crs rewrite`, and
//! `crs validate-hooks`.
//!
//! Everything runs against fixtures: the repo's `config/course-correct-rules.example.json`
//! (the shipped rules), the vendored `filters_snapshot.toml`, and temporary
//! `HOME` directories. No test reads the user's real `~/.config` or `~/.claude`.

#[path = "common_bin.rs"]
mod common_bin;

use common_bin::crs_bin;
use coursers_core::rules::{Rule, RulesConfig, check_pipeline};
use regex::Regex;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const SHIPPED_RULES: &str = include_str!("../../../config/course-correct-rules.example.json");
const FILTERS_SNAPSHOT: &str = include_str!("fixtures/rule_conformance/filters_snapshot.toml");

fn shipped_rules_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/course-correct-rules.example.json")
}

fn shipped_rules() -> Vec<Rule> {
    serde_json::from_str::<RulesConfig>(SHIPPED_RULES)
        .expect("shipped rules file must parse")
        .rules
}

fn rule<'a>(rules: &'a [Rule], id: &str) -> &'a Rule {
    rules
        .iter()
        .find(|r| r.id == id)
        .unwrap_or_else(|| panic!("shipped rules missing id {id}"))
}

/// Run `crs <args>` with an isolated HOME/XDG tree and the given stdin.
fn run_isolated(home: &Path, args: &[&str], stdin: &str, envs: &[(&str, &Path)]) -> Output {
    let mut cmd = Command::new(crs_bin());
    cmd.args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn crs");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn probe(home: &Path, command: &str) -> String {
    let out = run_isolated(
        home,
        &["probe"],
        command,
        &[("COURSERS_RULES", &shipped_rules_path())],
    );
    assert!(out.status.success(), "probe failed: {}", stderr(&out));
    stdout(&out)
}

// ---------------------------------------------------------------------------
// Shipped rules: loading and validation
// ---------------------------------------------------------------------------

#[test]
fn shipped_rules_have_unique_nonempty_ids() {
    let rules = shipped_rules();
    assert!(!rules.is_empty());
    let mut seen = HashSet::new();
    for r in &rules {
        assert!(!r.id.trim().is_empty(), "rule with empty id");
        assert!(seen.insert(r.id.clone()), "duplicate rule id {}", r.id);
    }
}

#[test]
fn shipped_rules_all_patterns_and_exceptions_compile() {
    for r in shipped_rules() {
        let pat = if r.pattern_flags.contains('i') {
            format!("(?i){}", r.pattern)
        } else {
            r.pattern.clone()
        };
        Regex::new(&pat).unwrap_or_else(|e| panic!("{}: pattern does not compile: {e}", r.id));
        for exc in &r.exceptions {
            Regex::new(exc)
                .unwrap_or_else(|e| panic!("{}: exception {exc:?} does not compile: {e}", r.id));
        }
    }
}

#[test]
fn shipped_rules_are_enabled_and_carry_guidance() {
    for r in shipped_rules() {
        assert!(r.enabled, "{} is disabled in the shipped file", r.id);
        assert!(
            r.message.as_deref().is_some_and(|m| !m.trim().is_empty()),
            "{} has no message",
            r.id
        );
    }
}

#[test]
fn shipped_rules_pass_crs_validate() {
    let home = tempfile::tempdir().unwrap();
    let out = run_isolated(
        home.path(),
        &["validate"],
        "",
        &[("COURSERS_RULES", &shipped_rules_path())],
    );
    assert!(out.status.success(), "validate: {}", stderr(&out));
    assert!(!stdout(&out).trim().is_empty());
}

#[test]
fn probe_degrades_to_no_match_on_malformed_rules_file() {
    let home = tempfile::tempdir().unwrap();
    let bad = home.path().join("bad.json");
    std::fs::write(&bad, "{ not json").unwrap();
    let out = run_isolated(home.path(), &["probe"], "ls", &[("COURSERS_RULES", &bad)]);
    // probe degrades to an empty ruleset (documented warning) instead of panicking.
    assert!(
        stderr(&out).contains("failed to load rules"),
        "{}",
        stderr(&out)
    );
    assert!(stdout(&out).contains("no rule matched"), "{}", stdout(&out));
}

// ---------------------------------------------------------------------------
// Shipped rules: examples fire, exceptions work
// ---------------------------------------------------------------------------

/// (rule id, command that must be blocked, command the exception must allow)
const EXAMPLES: &[(&str, &str, &str)] = &[
    ("no-grep-use-tool", "grep foo src/main.rs", "ls | grep foo"),
    (
        "no-sed-n-use-read",
        "sed -n '10,20p' src/main.rs",
        "git log | sed -n '1p'",
    ),
    ("no-cat-use-read", "cat README.md", "cat <<EOF\nhi\nEOF"),
    (
        "no-head-tail-use-read",
        "head -20 file.txt",
        "tail -f app.log",
    ),
    (
        "no-find-use-glob",
        "find . -name \"*.rs\"",
        "find . -name x -delete",
    ),
    ("no-npm-use-bun", "npm install", "npm publish"),
    ("no-nvm-use-mise", "nvm use 18", "mise use node@20"),
    (
        "no-pip-use-uv",
        "pip install requests",
        "pip install --target ./v requests",
    ),
    ("no-sleep-find-work", "sleep 5", "echo done"),
    ("no-ls-use-glob", "ls -la", "docker run img ls -la"),
    (
        "no-sed-use-edit",
        "sed -i 's/a/b/' f.txt",
        "cat f | sed -i 's/a/b/'",
    ),
    (
        "no-bash-use-nu",
        "cargo build && cargo test",
        "nu -c 'cargo build'",
    ),
    ("no-cd-use-absolute-paths", "cd ../other", "pwd"),
    ("no-raw-cargo", "cargo nextest run", "taskit test run"),
];

#[test]
fn every_shipped_rule_has_an_example_entry() {
    let ids: HashSet<_> = shipped_rules().into_iter().map(|r| r.id).collect();
    let covered: HashSet<_> = EXAMPLES.iter().map(|(id, _, _)| id.to_string()).collect();
    assert_eq!(
        ids, covered,
        "EXAMPLES table out of sync with shipped rules"
    );
}

#[test]
fn shipped_rule_examples_are_blocked() {
    let rules = shipped_rules();
    for (id, block, _) in EXAMPLES {
        let single = std::slice::from_ref(rule(&rules, id));
        let verdict = check_pipeline(block, single);
        assert!(verdict.is_some(), "{id}: expected block for {block:?}");
    }
}

#[test]
fn shipped_rule_exceptions_allow_commands() {
    let rules = shipped_rules();
    for (id, _, allowed) in EXAMPLES {
        let single = std::slice::from_ref(rule(&rules, id));
        let verdict = check_pipeline(allowed, single);
        assert!(
            verdict.is_none(),
            "{id}: expected pass for {allowed:?}, got {verdict:?}"
        );
    }
}

#[test]
fn no_shipped_exception_matches_the_empty_command() {
    // An exception matching "" would disable its rule outright.
    for r in shipped_rules() {
        for exc in &r.exceptions {
            assert!(
                !Regex::new(exc).unwrap().is_match(""),
                "{}: exception {exc:?} matches the empty command",
                r.id
            );
        }
    }
}

// ---------------------------------------------------------------------------
// crs probe
// ---------------------------------------------------------------------------

#[test]
fn probe_reports_block_for_representative_commands() {
    let home = tempfile::tempdir().unwrap();
    for (id, block, _) in EXAMPLES {
        let out = probe(home.path(), block);
        assert!(
            out.contains(&format!("BLOCK  [{id}]")),
            "probe of {block:?} should BLOCK [{id}], got:\n{out}"
        );
    }
}

#[test]
fn probe_reports_allow_when_exception_matches() {
    let home = tempfile::tempdir().unwrap();
    let out = probe(home.path(), "ls | grep foo");
    assert!(out.contains("ALLOW  [no-grep-use-tool]"), "{out}");
    assert!(out.contains("exception"), "{out}");
}

#[test]
fn probe_accepts_hook_style_json_payload() {
    let home = tempfile::tempdir().unwrap();
    let payload = r#"{"tool_name":"Bash","tool_input":{"command":"npm install"}}"#;
    let out = run_isolated(
        home.path(),
        &["probe"],
        payload,
        &[("COURSERS_RULES", &shipped_rules_path())],
    );
    assert!(out.status.success());
    let s = stdout(&out);
    assert!(s.contains("Command: npm install"), "{s}");
    assert!(s.contains("BLOCK  [no-npm-use-bun]"), "{s}");
}

#[test]
fn probe_with_empty_stdin_exits_nonzero() {
    let home = tempfile::tempdir().unwrap();
    let out = run_isolated(
        home.path(),
        &["probe"],
        "",
        &[("COURSERS_RULES", &shipped_rules_path())],
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no command on stdin"));
}

#[test]
fn probe_reports_no_match_with_empty_ruleset() {
    let home = tempfile::tempdir().unwrap();
    let empty = home.path().join("empty.json");
    std::fs::write(&empty, r#"{"rules":[]}"#).unwrap();
    let out = run_isolated(
        home.path(),
        &["probe"],
        "git commit -am \"wip\"",
        &[("COURSERS_RULES", &empty)],
    );
    assert!(out.status.success());
    assert!(stdout(&out).contains("no rule matched"), "{}", stdout(&out));
}

#[test]
fn probe_skips_disabled_rules() {
    let home = tempfile::tempdir().unwrap();
    let mut cfg: serde_json::Value = serde_json::from_str(SHIPPED_RULES).unwrap();
    for r in cfg["rules"].as_array_mut().unwrap() {
        r["enabled"] = serde_json::Value::Bool(false);
    }
    let path = home.path().join("disabled.json");
    std::fs::write(&path, cfg.to_string()).unwrap();
    let out = run_isolated(
        home.path(),
        &["probe"],
        "npm install",
        &[("COURSERS_RULES", &path)],
    );
    assert!(out.status.success());
    assert!(!stdout(&out).contains("BLOCK"), "{}", stdout(&out));
}

// ---------------------------------------------------------------------------
// crs rewrite (vendored filters snapshot, isolated HOME)
// ---------------------------------------------------------------------------

fn rewrite(home: &Path, cmd: &str) -> Output {
    let filters = home.join("filters.toml");
    std::fs::write(&filters, FILTERS_SNAPSHOT).unwrap();
    let payload = format!(r#"{{"tool_name":"Bash","tool_input":{{"command":{cmd:?}}}}}"#);
    run_isolated(home, &["rewrite"], &payload, &[("CRS_FILTERS", &filters)])
}

fn rewritten_command(out: &Output) -> String {
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("rewrite stdout not JSON ({e}): {}", stdout(out)));
    v["hookSpecificOutput"]["updatedInput"]["command"]
        .as_str()
        .unwrap_or_else(|| panic!("no updatedInput.command in {v}"))
        .to_string()
}

#[test]
fn rewrite_cargo_test_becomes_nextest() {
    let home = tempfile::tempdir().unwrap();
    let out = rewrite(home.path(), "cargo test -p coursers-core");
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        rewritten_command(&out),
        "cargo nextest run -p coursers-core"
    );
}

#[test]
fn rewrite_pipeline_grep_becomes_rg() {
    let home = tempfile::tempdir().unwrap();
    let out = rewrite(home.path(), "ls src | grep main");
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(rewritten_command(&out), "ls src | rg main");
}

#[test]
fn rewrite_strips_stderr_devnull() {
    let home = tempfile::tempdir().unwrap();
    let out = rewrite(home.path(), "some_cmd 2>/dev/null");
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(rewritten_command(&out), "some_cmd");
}

#[test]
fn rewrite_unmatched_command_exits_one_with_empty_stdout() {
    let home = tempfile::tempdir().unwrap();
    let out = rewrite(home.path(), "echo hello");
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).is_empty(), "{}", stdout(&out));
}

#[test]
fn rewrite_ignores_non_bash_tools() {
    let home = tempfile::tempdir().unwrap();
    let filters = home.path().join("filters.toml");
    std::fs::write(&filters, FILTERS_SNAPSHOT).unwrap();
    let payload = r#"{"tool_name":"Read","tool_input":{"command":"cargo test"}}"#;
    let out = run_isolated(
        home.path(),
        &["rewrite"],
        payload,
        &[("CRS_FILTERS", &filters)],
    );
    assert_eq!(out.status.code(), Some(1));
}

// ---------------------------------------------------------------------------
// crs validate-hooks
// ---------------------------------------------------------------------------

fn write_file(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// A global hooks.toml wiring the PreToolUse/PostToolUse chain.
const CHAIN_TOML: &str = r#"
[[hooks]]
event = "pre-tool-use"
matcher = "Bash"
pattern = "^git push"
action = "notify"
template = "pushing"
label = "chain/pre-push"

[[hooks]]
event = "post-tool-use"
matcher = "Bash"
action = "notify"
template = "done"
label = "chain/post"
"#;

#[test]
fn validate_hooks_claude_accepts_pre_and_post_chain() {
    let home = tempfile::tempdir().unwrap();
    write_file(&home.path().join(".config/crs/hooks.toml"), CHAIN_TOML);
    let out = run_isolated(home.path(), &["validate-hooks"], "", &[]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let s = stdout(&out);
    assert!(s.contains("Total rules: 2"), "{s}");
    assert!(s.contains("All rules valid."), "{s}");
}

#[test]
fn validate_hooks_claude_with_no_config_reports_zero_rules() {
    let home = tempfile::tempdir().unwrap();
    let out = run_isolated(home.path(), &["validate-hooks"], "", &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("Total rules: 0"), "{}", stdout(&out));
}

#[test]
fn validate_hooks_claude_flags_invalid_regex_and_exits_nonzero() {
    let home = tempfile::tempdir().unwrap();
    write_file(
        &home.path().join(".config/crs/hooks.toml"),
        r#"
[[hooks]]
event = "pre-tool-use"
pattern = "("
action = "deny"
message = "x"
label = "chain/bad"
"#,
    );
    let out = run_isolated(home.path(), &["validate-hooks"], "", &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("invalid regex pattern"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn validate_hooks_claude_warns_on_unnamespaced_label() {
    let home = tempfile::tempdir().unwrap();
    write_file(
        &home.path().join(".config/crs/hooks.toml"),
        r#"
[[hooks]]
event = "post-tool-use"
action = "notify"
template = "hi"
label = "flat"
"#,
    );
    let out = run_isolated(home.path(), &["validate-hooks"], "", &[]);
    assert!(
        out.status.success(),
        "warnings must not fail: {}",
        stdout(&out)
    );
    assert!(stdout(&out).contains("WARN"), "{}", stdout(&out));
    assert!(stdout(&out).contains("namespace/name"), "{}", stdout(&out));
}

#[test]
fn validate_hooks_unknown_target_exits_one() {
    let home = tempfile::tempdir().unwrap();
    let out = run_isolated(
        home.path(),
        &["validate-hooks", "--target", "bogus"],
        "",
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("unknown target"), "{}", stderr(&out));
}

fn codex_manifest(pre: &str, post: &str) -> String {
    serde_json::json!({
        "hooks": {
            "SessionStart": [{"matcher": "startup|resume", "hooks": [{"command": "crs hook --target codex session-start"}]}],
            "PreToolUse": [{"matcher": "Bash", "hooks": [{"command": pre}]}],
            "PostToolUse": [
                {"matcher": "Bash", "hooks": [{"command": post}]},
                {"matcher": "Edit|Write", "hooks": [{"command": post}]}
            ],
            "PermissionRequest": [{"hooks": [{"command": "crs hook --target codex permission-request"}]}],
            "PreCompact": [{"hooks": [{"command": "crs hook --target codex pre-compact"}]}],
            "PostCompact": [{"hooks": [{"command": "crs hook --target codex post-compact"}]}],
            "UserPromptSubmit": [{"hooks": [{"command": "crs hook --target codex user-prompt-submit"}]}],
            "SubagentStart": [{"hooks": [{"command": "crs hook --target codex subagent-start"}]}],
            "SubagentStop": [{"hooks": [{"command": "crs hook --target codex subagent-stop"}]}],
            "Stop": [{"hooks": [{"command": "crs hook --target codex stop"}]}]
        }
    })
    .to_string()
}

fn fake_bins(dir: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    for b in ["coursers", "crs", "crux"] {
        let p = dir.join(b);
        std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    format!("{}:/usr/bin:/bin", dir.display())
}

fn run_codex_validation(home: &Path, path: &str) -> Output {
    Command::new(crs_bin())
        .args(["validate-hooks", "--target", "codex"])
        .env("HOME", home)
        .env("PATH", path)
        .current_dir(home)
        .output()
        .unwrap()
}

#[test]
fn validate_hooks_codex_accepts_expected_pre_post_chain() {
    let home = tempfile::tempdir().unwrap();
    let path = fake_bins(&home.path().join("bin"));
    write_file(
        &home.path().join(".codex/hooks.json"),
        &codex_manifest(
            "crs hook --target codex pre-tool-use",
            "crs hook --target codex post-tool-use",
        ),
    );
    let out = run_codex_validation(home.path(), &path);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("All expected Codex hook commands found"));
}

#[test]
fn validate_hooks_codex_reports_wrong_pre_and_post_commands() {
    let home = tempfile::tempdir().unwrap();
    let path = fake_bins(&home.path().join("bin"));
    write_file(
        &home.path().join(".codex/hooks.json"),
        &codex_manifest("crs hook pre", "crs hook post"),
    );
    let out = run_codex_validation(home.path(), &path);
    assert_eq!(out.status.code(), Some(1));
    let s = stdout(&out);
    assert!(
        s.contains("PreToolUse [Bash] -> crs hook --target codex pre-tool-use"),
        "{s}"
    );
    assert!(
        s.contains("PostToolUse [Bash] -> crs hook --target codex post-tool-use"),
        "{s}"
    );
    assert!(
        s.contains("PostToolUse [Edit|Write] -> crs hook --target codex post-tool-use"),
        "{s}"
    );
}

#[test]
fn validate_hooks_codex_missing_file_exits_one() {
    let home = tempfile::tempdir().unwrap();
    let path = fake_bins(&home.path().join("bin"));
    let out = run_codex_validation(home.path(), &path);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("cannot read"), "{}", stderr(&out));
}

#[test]
fn validate_hooks_codex_invalid_json_exits_one() {
    let home = tempfile::tempdir().unwrap();
    let path = fake_bins(&home.path().join("bin"));
    write_file(&home.path().join(".codex/hooks.json"), "{nope");
    let out = run_codex_validation(home.path(), &path);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("invalid JSON"), "{}", stderr(&out));
}

// ---------------------------------------------------------------------------
// crs hook pre-tool-use / post-tool-use (the commands the chain invokes)
// ---------------------------------------------------------------------------

fn run_hook_event(home: &Path, event: &str, payload: &str) -> Output {
    let rules = shipped_rules_path();
    run_isolated(
        home,
        &["hook", event],
        payload,
        &[("COURSERS_RULES", &rules)],
    )
}

#[test]
fn hook_pre_tool_use_denies_bare_bash_under_shipped_rules() {
    let home = tempfile::tempdir().unwrap();
    let pre = r#"{"tool_name":"Bash","tool_input":{"command":"echo hi"}}"#;
    let out = run_hook_event(home.path(), "pre-tool-use", pre);
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}{}",
        stdout(&out),
        stderr(&out)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("deny JSON on stdout");
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn hook_pre_tool_use_allows_nu_wrapped_bash() {
    let home = tempfile::tempdir().unwrap();
    let pre = r#"{"tool_name":"Bash","tool_input":{"command":"nu -c \"echo hi\""}}"#;
    let out = run_hook_event(home.path(), "pre-tool-use", pre);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(!stdout(&out).contains("\"deny\""), "{}", stdout(&out));
}

#[test]
fn hook_post_tool_use_succeeds_on_bash_result() {
    let home = tempfile::tempdir().unwrap();
    let post = r#"{"tool_name":"Bash","tool_input":{"command":"nu -c \"echo hi\""},"tool_response":{"output":"hi","exit_code":0}}"#;
    let out = run_hook_event(home.path(), "post-tool-use", post);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
}

#[test]
fn probe_readme_example_is_blocked_only_by_catch_all_nu_rule() {
    // The shipped file has no git-specific rule; `no-bash-use-nu` (pattern ".")
    // is what blocks `git commit -am "wip"` here.
    let home = tempfile::tempdir().unwrap();
    let out = probe(home.path(), "git commit -am \"wip\"");
    assert!(out.contains("BLOCK  [no-bash-use-nu]"), "{out}");
    assert_eq!(out.matches("BLOCK").count(), 1, "{out}");
}

#[test]
fn hook_unknown_event_exits_one() {
    let home = tempfile::tempdir().unwrap();
    let out = run_isolated(home.path(), &["hook", "not-an-event"], "{}", &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("unknown event"), "{}", stderr(&out));
}
