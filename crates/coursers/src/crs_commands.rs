//! Implementations of the shared CLI subcommands.

// Commands migrated from the crs binary.
// qual:allow(srp) reason: "CLI subcommand implementations â inherently large"
// TODO(split-crs-commands): replace this god-module with command-specific modules that return (#55)
// typed results and keep protocol I/O and presentation at the CLI boundary.

use coursers_core::hook::filter_logic::{
    FilterPayload, FilterResult, ShapedOutput, run_filter, shape_command_output,
};
use coursers_core::rewrite::RewriteConfig;
use serde::Deserialize;
use serde_json::Value;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};

/// Minimal PostToolUse hook payload (crs-specific; coursers hook module has its own).
#[derive(Debug, Deserialize)]
struct HookPayload {
    tool_name: Option<String>,
    tool_input: Option<ToolInput>,
    tool_response: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct ToolInput {
    command: Option<String>,
}

/// Run the crs rewrite hook logic. Returns Some(rewritten) or None.
fn run_rewrite(
    command: &str,
    config: &RewriteConfig,
) -> Option<coursers_core::rewrite::RewriteOutcome> {
    coursers_core::rewrite::apply(command, config, &coursers_core::expand::EnvExpander)
}

fn read_stdin_payload() -> Option<HookPayload> {
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf).ok()?;
    serde_json::from_str(&buf).ok()
}

/// Executables registered as 1Password CLI plugins (from `op plugin list`).
/// `op plugin run --` may only be auto-confirmed for keys in this set.
const OP_PLUGIN_EXECUTABLES: &[&str] = &[
    "akamai",
    "argocd",
    "aws",
    "cdk",
    "axiom",
    "binance-cli",
    "cachix",
    "cargo",
    "circleci",
    "civo",
    "wrangler",
    "crowdin",
    "databricks",
    "dog",
    "doctl",
    "fastly",
    "flyctl",
    "fly",
    "fossa",
    "tea",
    "gh",
    "glab",
    "vault",
    "heroku",
    "hcloud",
    "brew",
    "huggingface-cli",
    "influx",
    "kaggle",
    "lacework",
    "forge",
    "vapor",
    "linode-cli",
    "localstack",
    "atlas",
    "mysql",
    "ngrok",
    "ohdear",
    "okta",
    "openai",
    "oaieval",
    "oaievalset",
    "pd",
    "psql",
    "pg_dump",
    "pg_restore",
    "pgcli",
    "pulumi",
    "rdme",
    "sentry-cli",
    "snowsql",
    "snyk",
    "src",
    "stripe",
    "todoist",
    "td",
    "tugboat",
    "twilio",
    "upstash",
    "vercel",
    "vsql",
    "vultr-cli",
    "ysqlsh",
    "zapier",
    "zcli",
];

/// Shell keywords and builtins that should never become rx prefix candidates.
const SHELL_NOISE_TOKENS: &[&str] = &[
    "if", "else", "elif", "fi", "then", "for", "do", "done", "while", "until", "case", "esac",
    "in", "select", "function", "true", "false", "return", "exit", "export", "set", "unset",
    "local", "declare", "readonly", "shift", "break", "continue", "trap", "eval", "exec", "source",
    "test", "[", "[[",
];

/// Returns false for tokens that are clearly not executable names:
/// shell keywords, tokens containing `=`, `$`, `(`, `)`, `/`, quotes.
fn is_plausible_executable(key: &str) -> bool {
    if SHELL_NOISE_TOKENS.contains(&key) {
        return false;
    }
    if key.contains('=')
        || key.contains('$')
        || key.contains('(')
        || key.contains(')')
        || key.contains('{')
        || key.contains('}')
        || key.contains('/')
        || key.contains('\'')
        || key.contains('"')
    {
        return false;
    }
    // Must start with a letter or underscore (not a digit or punctuation)
    key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
}

fn is_op_plugin_prefix(prefix: &[String]) -> bool {
    matches!(prefix, [a, b, c, d] if a == "op" && b == "plugin" && c == "run" && d == "--")
}

/// Extract the leading command word from a shell command string.
fn command_key(cmd: &str) -> String {
    shell_words::split(cmd.trim())
        .ok()
        .and_then(|tokens| tokens.into_iter().next())
        .unwrap_or_else(|| cmd.trim().to_string())
}

/// Post-hook: handle the result of a Probing command.
/// If the prefixed retry succeeded, confirm the mapping. Otherwise discard.
pub fn handle_probe_result(
    command: &str,
    exit_code: i64,
    probe_store: &dyn coursers_core::rx_prefix::ProbeStore,
    prefix_store: &dyn coursers_core::rx_prefix::PrefixStore,
    stats_store: &dyn coursers_core::rx_prefix::StatsStore,
) -> Option<String> {
    use coursers_core::rx_prefix::ProbeState;
    let mut probes = probe_store.load();
    let cmd = command.trim();

    let probe_idx = probes.iter().position(|p| {
        p.state == ProbeState::Probing
            // qual:allow(dry) reason: "format pattern shared across CLI display fns"
            && format!("{} {}", p.prefix.join(" "), p.original_command.as_str()).trim() == cmd
    });

    let idx = probe_idx?;

    let probe = probes.remove(idx);
    let prefix_key = probe.prefix.join(" ");
    let mut stats = stats_store.load();
    stats.by_prefix.entry(prefix_key.clone()).or_default().tried += 1;

    if exit_code == 0 {
        if !is_op_plugin_prefix(&probe.prefix)
            || OP_PLUGIN_EXECUTABLES.contains(&probe.key.as_str())
        {
            let _ = prefix_store.confirm_mapping(&probe.key, &probe.prefix);
        }
        let _ = probe_store.write(&probes);

        stats.global.probes_confirmed += 1;
        stats.by_prefix.entry(prefix_key).or_default().confirmed += 1;
        let cmd_stats = stats.by_command.entry(probe.key.clone()).or_default();
        cmd_stats.confirmed_prefix = Some(probe.prefix.join(" "));
        let _ = stats_store.save(&stats);

        Some(format!(
            "Prefix `{}` confirmed for `{}`.",
            probe.prefix.join(" "),
            probe.key,
        ))
    } else {
        // Probe failed — discard it
        let _ = probe_store.write(&probes);
        stats.by_prefix.entry(prefix_key).or_default().failed += 1;
        stats.global.probes_exhausted += 1;
        let _ = stats_store.save(&stats);

        Some(format!(
            "Prefix `{}` failed for `{}`. No mapping saved.",
            probe.prefix.join(" "),
            probe.key,
        ))
    }
}

/// Post-hook: when a bare command fails, create a Pending probe and suggest retry.
pub fn handle_bare_failure(
    command: &str,
    probe_store: &dyn coursers_core::rx_prefix::ProbeStore,
    prefix_store: &dyn coursers_core::rx_prefix::PrefixStore,
    stats_store: &dyn coursers_core::rx_prefix::StatsStore,
) -> Option<String> {
    use coursers_core::rx_prefix::{OriginalCommand, ProbeEntry, ProbeState};

    let config = prefix_store.load();
    if config.candidate_prefixes.is_empty() {
        return None;
    }

    let key = command_key(command);

    // Filter: must be a plausible executable
    if !is_plausible_executable(&key) {
        return None;
    }

    // Filter: if the only candidate is op-plugin, key must be a known op plugin
    let candidate = &config.candidate_prefixes[0];
    if is_op_plugin_prefix(&candidate.prefix) && !OP_PLUGIN_EXECUTABLES.contains(&key.as_str()) {
        return None;
    }

    // Don't duplicate probes for the same command
    let existing = probe_store.load();
    if existing
        .iter()
        .any(|p| p.original_command.as_str() == command)
    {
        return None;
    }

    let prefixed = format!("{} {}", candidate.prefix.join(" "), command);

    let mut probes = existing;
    probes.push(ProbeEntry {
        key: key.clone(),
        prefix: candidate.prefix.clone(),
        success_when: candidate.success_when.clone(),
        original_command: OriginalCommand::from(command),
        state: ProbeState::Pending,
        candidate_index: 0,
    });
    let _ = probe_store.write(&probes);

    let mut stats = stats_store.load();
    stats.global.probes_initiated += 1;
    stats.by_command.entry(key).or_default().probes_initiated += 1;
    let _ = stats_store.save(&stats);

    Some(format!("Command failed. Retry with: {prefixed}"))
}

/// Reads a PostToolUse payload and emits any configured output replacement.
pub fn cmd_filter() {
    let Some(payload) = read_stdin_payload() else {
        return;
    };

    if payload.tool_name.as_deref() != Some("Bash") {
        return;
    }

    let command = match payload
        .tool_input
        .as_ref()
        .and_then(|i| i.command.as_deref())
    {
        Some(c) if !c.is_empty() => c.to_string(),
        _ => return,
    };

    let output = payload
        .tool_response
        .as_ref()
        .and_then(coursers_core::hook::protocol::extract_output)
        .unwrap_or_default();

    let exit_code = payload
        .tool_response
        .as_ref()
        .and_then(|r| r.get("exit_code"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);

    let config = coursers_core::filters::load();
    let fp = FilterPayload {
        command: command.clone(),
        output: output.clone(),
        exit_code,
    };

    // Apply compression rules first.
    let filtered_output = match run_filter(&fp, &config) {
        FilterResult::Passthrough => output.clone(),
        FilterResult::Suppress => {
            emit_message("");
            return;
        }
        FilterResult::Replace(text) => text,
    };

    // Apply obfsck redaction patterns if .ctx/obfsck-filters.yaml exists.
    let obfsck = coursers_core::filters::load_obfsck_filters();
    let final_output = coursers_core::filters::apply_redaction(&filtered_output, &obfsck);

    // Post-hook rx learning: reactive probe lifecycle.
    let rx_message = {
        let probe_store = coursers_core::rx_prefix::FileProbeStore {
            path: coursers_core::rx_prefix::FileProbeStore::default_path(),
        };
        let prefix_store = coursers_core::rx_prefix::FilePrefixStore {
            path: coursers_core::rx_prefix::FilePrefixStore::default_path(),
        };
        let stats_store = coursers_core::rx_prefix::FileStatsStore::new(
            coursers_core::rx_prefix::FileStatsStore::default_path(),
        );

        // 1. Check if this resolves a Probing attempt
        if let Some(msg) = handle_probe_result(
            &command,
            exit_code,
            &probe_store,
            &prefix_store,
            &stats_store,
        ) {
            Some(msg)
        } else if exit_code != 0 {
            // 2. Bare command failed — suggest a candidate prefix retry
            handle_bare_failure(&command, &probe_store, &prefix_store, &stats_store)
        } else {
            None
        }
    };

    // Emit output if changed, or system message if rx learning triggered.
    if let Some(msg) = rx_message {
        emit_system_message(&msg);
    } else if final_output != output {
        emit_message(&final_output);
    }
}

/// Reads a PreToolUse payload and emits a rewritten command when a rule matches.
pub fn cmd_rewrite() {
    let Some(payload) = read_stdin_payload() else {
        std::process::exit(1);
    };

    if payload.tool_name.as_deref() != Some("Bash") {
        std::process::exit(1);
    }

    let command = match payload
        .tool_input
        .as_ref()
        .and_then(|i| i.command.as_deref())
    {
        Some(c) if !c.is_empty() => c,
        _ => std::process::exit(1),
    };

    // 1. Try AST tool swap first
    let filters_cfg = coursers_core::filters::load();
    let swap = coursers_core::tool_swap::apply(command, &filters_cfg.tool_swap);
    if let coursers_core::tool_swap::ToolAction::SwapTool {
        tool_name,
        tool_input,
    } = swap
    {
        emit_tool_swap(&tool_name, tool_input);
        return;
    }

    // 2. Regex rewrite rules from crs-filters.toml
    let config = load_rewrite_config();
    if let Some(outcome) = run_rewrite(command, &config) {
        emit_rewrite(&outcome.command, &outcome.applied_rules);
        return;
    }

    // 3. rx prefix: check if this is a Pending probe retry
    {
        let probe_store = coursers_core::rx_prefix::FileProbeStore {
            path: coursers_core::rx_prefix::FileProbeStore::default_path(),
        };
        if check_probe_match(command, &probe_store) {
            // Probe matched and transitioned to Probing — pass through unchanged
            std::process::exit(1);
        }
    }

    // 4. rx prefix injection (confirmed mappings only)
    let rx_config = {
        use coursers_core::rx_prefix::PrefixStore as _;
        coursers_core::rx_prefix::FilePrefixStore {
            path: coursers_core::rx_prefix::FilePrefixStore::default_path(),
        }
        .load()
    };
    let result = coursers_core::rx_prefix::rewrite_command(command, &rx_config);
    if result.rewritten != command {
        emit_rewrite(&result.rewritten, &[]);
        return;
    }

    // No rewrite matched.
    std::process::exit(1);
}

/// Validates the configured Claude hook pipeline and reports diagnostics.
pub fn cmd_validate_hooks() {
    use coursers_core::hook_pipeline::{
        DiagLevel, HookPipelineConfig, config_source_paths, lint_config, load_config,
        validate_config,
    };

    let sources = config_source_paths();
    let config = load_config();

    println!("Sources:");
    // TODO(#43): load_from per-source + load_config reads each file twice; cache or reuse
    for (origin, path) in &sources {
        let count = HookPipelineConfig::load_from(path).hooks.len();
        println!("  {origin}: {} ({count} rules)", path.display());
    }
    println!("\nTotal rules: {}\n", config.hooks.len());

    let mut diags = validate_config(&config);
    diags.extend(lint_config(&config));
    diags.sort_by_key(|d| match d.level {
        DiagLevel::Error => 0,
        DiagLevel::Warning => 1,
    });

    if diags.is_empty() {
        println!("All rules valid.");
        return;
    }

    let errors = diags.iter().filter(|d| d.level == DiagLevel::Error).count();
    let warnings = diags
        .iter()
        .filter(|d| d.level == DiagLevel::Warning)
        .count();

    for d in &diags {
        let level = match d.level {
            DiagLevel::Error => "ERROR",
            DiagLevel::Warning => "WARN ",
        };
        println!("{level} [{:>2}] {}: {}", d.rule_index, d.label, d.message);
    }
    println!("\n{errors} error(s), {warnings} warning(s)");

    if errors > 0 {
        std::process::exit(1);
    }
}

/// Validates the installed Codex hook configuration and assets.
pub fn cmd_validate_codex_hooks() {
    let home = dirs::home_dir().unwrap_or_else(|| {
        eprintln!("crs: cannot resolve home directory");
        std::process::exit(1);
    });
    let hooks_path = home.join(".codex/hooks.json");
    let content = match std::fs::read_to_string(&hooks_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "crs validate-hooks: cannot read {}: {e}",
                hooks_path.display()
            );
            std::process::exit(1);
        }
    };
    let json: Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "crs validate-hooks: invalid JSON in {}: {e}",
                hooks_path.display()
            );
            std::process::exit(1);
        }
    };

    let missing = missing_codex_hooks(&json);

    // Check binary availability.
    let mut bin_missing = Vec::new();
    for bin in ["coursers", "crs", "crux"] {
        let result = std::process::Command::new("which").arg(bin).output();
        match result {
            Ok(out) if out.status.success() => {}
            _ => bin_missing.push(bin),
        }
    }

    println!("Codex hooks: {}", hooks_path.display());

    if !bin_missing.is_empty() {
        for b in &bin_missing {
            println!("  MISSING binary: {b}");
        }
    }

    if missing.is_empty() && bin_missing.is_empty() {
        println!("All expected Codex hook commands found. Binaries available.");
    } else {
        for spec in &missing {
            println!("  MISSING hook entry: {spec}");
        }
        std::process::exit(1);
    }
}

pub(crate) fn parse_hook_event(event_str: &str) -> Option<coursers_core::hook_pipeline::HookEvent> {
    use coursers_core::hook_pipeline::HookEvent;

    match event_str {
        "pre-tool-use" => Some(HookEvent::PreToolUse),
        "post-tool-use" => Some(HookEvent::PostToolUse),
        "session-start" => Some(HookEvent::SessionStart),
        "session-end" => Some(HookEvent::SessionEnd),
        "permission-request" => Some(HookEvent::PermissionRequest),
        "pre-compact" => Some(HookEvent::PreCompact),
        "post-compact" => Some(HookEvent::PostCompact),
        "user-prompt-submit" => Some(HookEvent::UserPromptSubmit),
        "subagent-start" => Some(HookEvent::SubagentStart),
        "stop" => Some(HookEvent::Stop),
        "subagent-stop" => Some(HookEvent::SubagentStop),
        _ => None,
    }
}

fn codex_expected_hooks() -> [(&'static str, Option<&'static str>, &'static str); 11] {
    [
        (
            "SessionStart",
            Some("startup|resume"),
            "crs hook --target codex session-start",
        ),
        (
            "PreToolUse",
            Some("Bash"),
            "crs hook --target codex pre-tool-use",
        ),
        (
            "PostToolUse",
            Some("Bash"),
            "crs hook --target codex post-tool-use",
        ),
        (
            "PostToolUse",
            Some("Edit|Write"),
            "crs hook --target codex post-tool-use",
        ),
        (
            "PermissionRequest",
            None,
            "crs hook --target codex permission-request",
        ),
        ("PreCompact", None, "crs hook --target codex pre-compact"),
        ("PostCompact", None, "crs hook --target codex post-compact"),
        (
            "UserPromptSubmit",
            None,
            "crs hook --target codex user-prompt-submit",
        ),
        (
            "SubagentStart",
            None,
            "crs hook --target codex subagent-start",
        ),
        (
            "SubagentStop",
            None,
            "crs hook --target codex subagent-stop",
        ),
        ("Stop", None, "crs hook --target codex stop"),
    ]
}

fn hook_array_contains_command(
    json: &Value,
    event: &str,
    matcher: Option<&str>,
    command: &str,
) -> bool {
    let Some(entries) = json
        .get("hooks")
        .and_then(|hooks| hooks.get(event))
        .and_then(|value| value.as_array())
    else {
        return false;
    };

    entries.iter().any(|entry| {
        let matcher_ok = match matcher {
            Some(expected) => entry.get("matcher").and_then(Value::as_str) == Some(expected),
            None => entry.get("matcher").is_none(),
        };
        matcher_ok
            && entry
                .get("hooks")
                .and_then(Value::as_array)
                .is_some_and(|hooks| {
                    hooks
                        .iter()
                        .any(|hook| hook.get("command").and_then(Value::as_str) == Some(command))
                })
    })
}

fn missing_codex_hooks(json: &Value) -> Vec<String> {
    codex_expected_hooks()
        .into_iter()
        .filter(|&(event, matcher, command)| {
            !hook_array_contains_command(json, event, matcher, command)
        })
        .map(|(event, matcher, command)| match matcher {
            Some(matcher) => format!("{event} [{matcher}] -> {command}"),
            None => format!("{event} -> {command}"),
        })
        .collect()
}

fn codex_backend_filename(
    event: coursers_core::hook_pipeline::HookEvent,
    tool_name: Option<&str>,
) -> Option<&'static str> {
    use coursers_core::hook_pipeline::HookEvent;

    match event {
        HookEvent::SessionStart => Some("session-start.crux"),
        HookEvent::PreToolUse => Some("pre-tool-use-bash.crux"),
        HookEvent::PostToolUse => match tool_name {
            Some("Edit") | Some("Write") => Some("post-tool-use-edit-write.crux"),
            _ => Some("post-tool-use-bash.crux"),
        },
        HookEvent::PermissionRequest => Some("permission-request.crux"),
        HookEvent::PreCompact => Some("pre-compact.crux"),
        HookEvent::PostCompact => Some("post-compact.crux"),
        HookEvent::UserPromptSubmit => Some("user-prompt-submit.crux"),
        HookEvent::SubagentStart => Some("subagent-start.crux"),
        HookEvent::Stop => Some("stop.crux"),
        HookEvent::SubagentStop => Some("subagent-stop.crux"),
        HookEvent::SessionEnd => None,
    }
}

// TODO(bounded-process-runner): Centralize child-process execution with timeouts and bounded output;
// concurrently drain piped streams so a stalled or noisy backend cannot hang hook processing.
// qual:allow(iosp) reason: "CLI process adapter pending bounded runner extraction"
fn run_codex_backend(
    event: coursers_core::hook_pipeline::HookEvent,
    tool_name: Option<&str>,
    raw_json: Option<&str>,
) {
    let backend = codex_backend_filename(event, tool_name).unwrap_or_else(|| {
        eprintln!(
            "crs hook: no Codex backend registered for event '{}'",
            event_str_kebab(event)
        );
        std::process::exit(1);
    });
    let home = dirs::home_dir().unwrap_or_else(|| {
        eprintln!("crs hook: cannot resolve home directory");
        std::process::exit(1);
    });
    let backend_path = home.join(".codex/hooks").join(backend);

    let mut command = Command::new("crux");
    command
        .args(["run", backend_path.to_string_lossy().as_ref(), "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().unwrap_or_else(|e| {
        eprintln!(
            "crs hook: failed to launch Codex backend {}: {e}",
            backend_path.display()
        );
        std::process::exit(1);
    });

    if let Some(input) = raw_json
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin.write_all(input.as_bytes()).ok();
    }

    let output = child.wait_with_output().unwrap_or_else(|e| {
        eprintln!(
            "crs hook: failed to collect Codex backend output from {}: {e}",
            backend_path.display()
        );
        std::process::exit(1);
    });

    if !output.stdout.is_empty() {
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        handle.write_all(&output.stdout).ok();
        handle.flush().ok();
    }
    if !output.status.success() {
        if !output.stderr.is_empty() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            eprint!("{stderr}");
        }
        std::process::exit(output.status.code().unwrap_or(1));
    }
}

/// Runs the configured hook pipeline for one target and event.
pub fn cmd_hook(hook_target: &str, event_str: &str) {
    use coursers_core::hook_pipeline::{HookContext, load_config, run_pipeline};

    let event = parse_hook_event(event_str).unwrap_or_else(|| {
        eprintln!("crs hook: unknown event '{event_str}'");
        std::process::exit(1);
    });

    // Parse stdin JSON (may be empty for lifecycle events like SessionStart).
    let mut buf = String::new();
    let _ = io::stdin().read_to_string(&mut buf);

    if hook_target == "opencode" {
        match crate::opencode::run_hook(event, &buf)
            .and_then(|response| crate::opencode::write_hook_response(&response))
        {
            Ok(()) => return,
            Err(error) => {
                eprintln!("crs hook: OpenCode adapter failed: {error:?}");
                std::process::exit(1);
            }
        }
    }

    let json: Option<Value> = serde_json::from_str(&buf).ok();

    let tool_name = json
        .as_ref()
        .and_then(|j| j.get("tool_name"))
        .and_then(|v| v.as_str())
        .map(String::from);

    // For Bash: target is the command. For Edit/Write: target is file_path.
    let target = json
        .as_ref()
        .and_then(|j| j.get("tool_input"))
        .and_then(|ti| {
            ti.get("command")
                .or_else(|| ti.get("file_path"))
                .and_then(|v| v.as_str())
        })
        .map(String::from);

    let exit_code = json
        .as_ref()
        .and_then(|j| j.get("tool_response"))
        .and_then(|r| r.get("exit_code"))
        .and_then(|v| v.as_i64());

    // Claude sends `output`, Codex sends `stdout` — mirrors protocol::extract_output.
    let output = json
        .as_ref()
        .and_then(|j| j.get("tool_response"))
        .and_then(|r| {
            r.get("output")
                .or_else(|| r.get("stdout"))
                .and_then(|v| v.as_str())
        })
        .map(String::from);

    if hook_target == "codex" {
        run_codex_backend(
            event,
            tool_name.as_deref(),
            (!buf.is_empty()).then_some(buf.as_str()),
        );
        return;
    }
    if hook_target != "claude" {
        eprintln!("crs hook: unknown target '{hook_target}'");
        std::process::exit(1);
    }

    // Course-correct rules (course-correct-rules.json) run first for
    // PreToolUse/Bash — this is the same logic as the standalone `crs pre`
    // entry point, which settings.json no longer wires directly. A matching
    // rule prints its deny response and exits(2), short-circuiting the TOML
    // pipeline below; otherwise this falls through silently.
    if event == coursers_core::hook_pipeline::HookEvent::PreToolUse
        && tool_name.as_deref() == Some("Bash")
        && let Ok(payload) = serde_json::from_str::<crate::hook::HookPayload>(&buf)
    {
        let (loader, store, capture) = crate::hook::hook_stores();
        crate::hook::pre::run_with(&loader, &store, &capture, &payload);
    }

    // Load `filters.toml` for PostToolUse/Bash, but do NOT shape yet — the pipeline's Redact arm
    // has to run first. See the comment after `run_pipeline` for why the order is now
    // redact → filter → response.
    //
    // Scope matches `opencode.rs`: PostToolUse + Bash only. The rules match on command text, and
    // `target` is only a command for Bash, so every other event and tool is untouched.
    let filter_config = if event == coursers_core::hook_pipeline::HookEvent::PostToolUse
        && tool_name.as_deref() == Some("Bash")
    {
        let config = coursers_core::filters::load();
        (!config.filters.is_empty()).then_some(config)
    } else {
        None
    };

    let config = load_config();
    let ctx = HookContext {
        event: Some(event),
        tool_name,
        target,
        exit_code,
        raw_json: if buf.is_empty() { None } else { Some(buf) },
        output,
    };

    let mut result = run_pipeline(&config, &ctx);

    // Shape AFTER redaction, never before.
    //
    // Redaction is the security boundary and must see the raw output in full. Shaping first let
    // a `match-lines` rule drop a secret-bearing line before obfsck ever saw it — safe by
    // accident, but it made a context-economy rule into an accidental security control, and any
    // future non-subtractive filter would have been a silent leak. Redact first makes coverage
    // unconditional: obfsck processes 100% of the output, then the filter decides what the model
    // gets to read from already-safe text.
    //
    // when shaping changes nothing the redacted text must survive, so `replace_output` is
    // driven explicitly from the shaping outcome rather than by a "first writer wins" helper.
    if let Some(filters) = filter_config
        && let Some(raw) = ctx.output.as_deref()
    {
        let base = result.replace_output.as_deref().unwrap_or(raw);
        result.replace_output = match shape_command_output(
            &filters,
            &ctx.target.clone().unwrap_or_default(),
            base,
            // `None` when the harness reported no exit code. Claude Code's Bash
            // `tool_response` carries none, and treating unknown as success would let a
            // suppressive rule blank the output of a command whose fate is unrecorded.
            ctx.exit_code,
        ) {
            ShapedOutput::Unchanged => result.replace_output.take(),
            ShapedOutput::Suppressed => Some(String::new()),
            ShapedOutput::Replaced(text) => Some(text),
        };
    }

    // Log to redb only when a rule actually fired (skip silent passes).
    if !result.matched_rules.is_empty()
        && let Ok(db) = coursers_core::hook::log::open_db(&coursers_core::hook::log::db_path())
    {
        let entry = coursers_core::hook::log::entry_from_pipeline(
            &ctx,
            &result,
            result.matched_rules.clone(),
        );
        coursers_core::hook::log::record(&db, &entry);
    }

    // Emit response based on event type and result.
    if let Some(deny_msg) = result.deny {
        let (json, exit_code) = coursers_core::hook::protocol::deny_response(
            coursers_core::config::HookProtocol::Claude,
            &format!("[crs-hook] {deny_msg}"),
        );
        write_stdout(&json);
        std::process::exit(exit_code);
    }

    if let Some(ref rewritten) = result.rewrite {
        let json = coursers_core::hook::protocol::rewrite_response("crs-hook: rewrite", rewritten);
        write_stdout(&json);
        return;
    }

    // Redacted output and system messages are emitted together: a redact rule and a
    // `Notify` rule can both match the same call, so returning after the redact response
    // would discard the notifications. On `Bash` the
    // `guardian/obfsck-redact-tool-output` rule always matches, which previously made
    // these rules unreachable in practice: nextest/snap-notify, ci/push-watch,
    // triage/cargo-gate-failed, triage/nextest-failed, triage/fmt-failed.
    //
    // Mirrors `opencode.rs::apply_pipeline_to_response`, which extends `messages`
    // alongside `replacement_output` rather than returning early.
    if let Some(ref redacted) = result.replace_output {
        let json = coursers_core::hook::protocol::filter_result_with_messages_response(
            redacted,
            &result.messages,
        );
        write_stdout(&json);
        return;
    }

    // Emit system messages if any.
    if !result.messages.is_empty() {
        let combined = result.messages.join("\n");
        let json =
            coursers_core::hook::protocol::system_message_response(event_str_for(event), &combined);
        write_stdout(&json);
    }

    // No action — silent pass.
}

fn truncate_display(value: &str, max_bytes: usize) -> &str {
    let mut end = value.len().min(max_bytes);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn format_log_outcome(outcome: &coursers_core::hook::log::Outcome) -> String {
    match outcome {
        coursers_core::hook::log::Outcome::Pass => "PASS".to_string(),
        coursers_core::hook::log::Outcome::Deny { message } => {
            format!("DENY: {}", truncate_display(message, 60))
        }
        coursers_core::hook::log::Outcome::Rewrite { to } => {
            format!("REWRITE: {}", truncate_display(to, 60))
        }
        coursers_core::hook::log::Outcome::SideEffect { commands_run } => {
            format!("RUN({commands_run})")
        }
        coursers_core::hook::log::Outcome::Notify { count } => format!("NOTIFY({count})"),
    }
}

/// Queries or prunes the hook execution log and formats the results.
pub fn cmd_log(
    limit: usize,
    event: Option<&str>,
    outcome: Option<&str>,
    format: &str,
    prune_hours: Option<u64>,
) {
    use coursers_core::hook::log::{LogQuery, count, db_path, open_db, prune, query};

    let db_p = db_path();
    let Ok(db) = open_db(&db_p) else {
        eprintln!("crs log: cannot open {}", db_p.display());
        std::process::exit(1);
    };

    if let Some(hours) = prune_hours {
        use std::time::{SystemTime, UNIX_EPOCH};
        let cutoff_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64
            - (hours * 3_600_000_000_000);
        let removed = prune(&db, cutoff_ns);
        println!(
            "Pruned {removed} entries older than {hours}h. Remaining: {}",
            count(&db)
        );
        return;
    }

    let q = LogQuery {
        event: event.map(String::from),
        outcome_kind: outcome.map(String::from),
        limit,
        ..Default::default()
    };
    let entries = query(&db, &q);

    if format == "json" {
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        writeln!(
            handle,
            "{}",
            serde_json::to_string_pretty(&entries).unwrap_or_default()
        )
        .ok();
        return;
    }

    // Text format
    if entries.is_empty() {
        println!("No log entries. Total: {}", count(&db));
        return;
    }

    println!(
        "Hook log ({} entries, {} total):\n",
        entries.len(),
        count(&db)
    );
    for entry in &entries {
        let ts_secs = entry.timestamp / 1_000_000_000;
        let dt = chrono::DateTime::from_timestamp(ts_secs as i64, 0)
            .map(|d| d.format("%H:%M:%S").to_string())
            .unwrap_or_else(|| "?".into());

        let outcome_str = format_log_outcome(&entry.outcome);

        let target_short = entry
            .target
            .as_deref()
            .unwrap_or("-")
            .chars()
            .take(50)
            .collect::<String>();

        let rules = if entry.matched_rules.is_empty() {
            String::new()
        } else {
            format!("[{}]", entry.matched_rules.join(", "))
        };

        println!(
            "{dt} {rules} {:<12} {} {}",
            entry.event, target_short, outcome_str
        );
    }
}

fn event_str_table(event: coursers_core::hook_pipeline::HookEvent) -> (&'static str, &'static str) {
    use coursers_core::hook_pipeline::HookEvent;
    match event {
        HookEvent::PreToolUse => ("PreToolUse", "pre-tool-use"),
        HookEvent::PostToolUse => ("PostToolUse", "post-tool-use"),
        HookEvent::SessionStart => ("SessionStart", "session-start"),
        HookEvent::SessionEnd => ("SessionEnd", "session-end"),
        HookEvent::PermissionRequest => ("PermissionRequest", "permission-request"),
        HookEvent::PreCompact => ("PreCompact", "pre-compact"),
        HookEvent::PostCompact => ("PostCompact", "post-compact"),
        HookEvent::UserPromptSubmit => ("UserPromptSubmit", "user-prompt-submit"),
        HookEvent::SubagentStart => ("SubagentStart", "subagent-start"),
        HookEvent::Stop => ("Stop", "stop"),
        HookEvent::SubagentStop => ("SubagentStop", "subagent-stop"),
    }
}

/// Returns the canonical Claude spelling of a hook event.
pub fn event_str_for(event: coursers_core::hook_pipeline::HookEvent) -> &'static str {
    event_str_table(event).0
}

fn event_str_kebab(event: coursers_core::hook_pipeline::HookEvent) -> &'static str {
    event_str_table(event).1
}

/// Emits a PreToolUse response replacing the requested tool and input.
pub fn emit_tool_swap(tool_name: &str, tool_input: serde_json::Value) {
    let json = coursers_core::hook::protocol::tool_swap_response(tool_name, tool_input);
    write_stdout(&json);
}

/// Loads rewrite rules from the merged filter configuration.
pub fn load_rewrite_config() -> coursers_core::rewrite::RewriteConfig {
    let Some(content) = coursers_core::filters::merged_content() else {
        return coursers_core::rewrite::RewriteConfig::default();
    };
    toml::from_str::<RewriteToml>(&content)
        .map(|t| t.rewrite_config)
        .unwrap_or_default()
}

/// TOML shape: `[[rewrites]]` section alongside `[[filters]]`.
#[derive(serde::Deserialize, Default)]
struct RewriteToml {
    #[serde(flatten)]
    rewrite_config: coursers_core::rewrite::RewriteConfig,
}

/// Emit a systemMessage to Claude (post-hook feedback for rx learning).
pub fn emit_system_message(text: &str) {
    let json = coursers_core::hook::protocol::system_message_response("PostToolUse", text);
    write_stdout(&json);
}

/// Pre-hook: check if `command` matches a Pending probe's expected retry.
/// If so, transition to Probing and return true.
pub fn check_probe_match(
    command: &str,
    probe_store: &dyn coursers_core::rx_prefix::ProbeStore,
) -> bool {
    use coursers_core::rx_prefix::ProbeState;
    let mut probes = probe_store.load();
    let cmd = command.trim();

    for probe in probes.iter_mut() {
        if probe.state != ProbeState::Pending {
            continue;
        }
        let expected = format!(
            "{} {}",
            probe.prefix.join(" "),
            probe.original_command.as_str()
        );
        if cmd == expected.trim() {
            probe.state = ProbeState::Probing;
            let _ = probe_store.write(&probes);
            return true;
        }
    }
    false
}

/// Emits a hook response that replaces tool output with a message.
pub fn emit_message(text: &str) {
    let json = coursers_core::hook::protocol::filter_result_response(text);
    write_stdout(&json);
}

/// Emits a PreToolUse response containing a rewritten Bash command.
pub fn emit_rewrite(command: &str, applied_rules: &[String]) {
    let reason = if applied_rules.is_empty() {
        format!("crs rewrite: {command}")
    } else {
        format!("crs rewrite ({} rule(s)): {command}", applied_rules.len())
    };
    let json = coursers_core::hook::protocol::rewrite_response(&reason, command);
    write_stdout(&json);
}

/// Writes and flushes protocol JSON to stdout.
pub fn write_stdout(json: &str) {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    writeln!(handle, "{json}").ok();
    handle.flush().ok();
}

/// Validates blocking rules, exceptions, triggers, and required alternatives.
pub fn cmd_validate(profile_cfg: &coursers_core::config::ProfileConfig) {
    use coursers_core::loader::{ProfileFsRulesLoader, RulesLoader};
    use regex::Regex;
    let load_rules = || {
        ProfileFsRulesLoader {
            path: profile_cfg.rules_path.clone(),
        }
        .load()
    };

    // Map rule id → (commands that should trigger, commands that should NOT trigger via exceptions)
    type KnownRule<'a> = (&'a str, &'a [&'a str], &'a [&'a str], &'a [&'a str]);
    let known: &[KnownRule<'_>] = &[
        (
            "no-grep-use-tool",
            &["grep foo .", "rg pattern src/"], // must trigger
            &["cmd | grep foo", "cmd | rg foo", "grep -A3"], // must be excepted
            &[],                                // alternative binaries to check on PATH
        ),
        (
            "no-npm-use-bun",
            &["npm install", "npx tsc"],
            &["npm publish", "npm pack", "npx create-react-app"],
            &["bun", "bunx"],
        ),
        (
            "no-pip-use-uv",
            &["pip install requests", "pip3 upgrade pip"],
            &["pip install --target /tmp/x"],
            &["uv"],
        ),
        (
            "no-nvm-use-mise",
            &["nvm install 20", "nvm use 18", "nvm alias default 20"],
            &[],
            &["mise"],
        ),
    ];

    let config = load_rules().unwrap_or_else(|e| {
        eprintln!("[crs] warning: failed to load rules: {e}");
        coursers_core::rules::RulesConfig {
            rules: vec![],
            failure_learning: coursers_core::rules::FailureLearning::default(),
        }
    });
    let mut any_fail = false;

    println!("CRS Validate — Rule Health Check");
    println!("{}", "=".repeat(60));

    for rule in &config.rules {
        let mut issues: Vec<String> = vec![];

        // 1. Pattern compiles
        let pat_str = if rule.pattern_flags.contains('i') {
            format!("(?i){}", rule.pattern)
        } else {
            rule.pattern.clone()
        };
        let re = match Regex::new(&pat_str) {
            Ok(r) => r,
            Err(e) => {
                println!("FAIL  [{}]  pattern does not compile: {}", rule.id, e);
                any_fail = true;
                continue;
            }
        };

        // 2. All exception patterns compile
        for exc in &rule.exceptions {
            if Regex::new(exc).is_err() {
                issues.push(format!("exception pattern does not compile: {exc}"));
            }
        }

        // 3. Known-good trigger examples actually trigger (after exceptions)
        if let Some((_, triggers, excepts, alts)) = known.iter().find(|(id, ..)| *id == rule.id) {
            for &cmd in *triggers {
                let excepted = rule
                    .exceptions
                    .iter()
                    .any(|exc| Regex::new(exc).map(|r| r.is_match(cmd)).unwrap_or(false));
                if !re.is_match(cmd) || excepted {
                    issues.push(format!("should trigger but does not: `{cmd}`"));
                }
            }
            // 4. Known exception examples are correctly excepted
            for &cmd in *excepts {
                let excepted = rule
                    .exceptions
                    .iter()
                    .any(|exc| Regex::new(exc).map(|r| r.is_match(cmd)).unwrap_or(false));
                if re.is_match(cmd) && !excepted {
                    issues.push(format!("should be excepted but triggers: `{cmd}`"));
                }
            }
            // 5. Alternative tools on PATH
            for &alt in *alts {
                if std::process::Command::new("sh")
                    .args(["-c", &format!("type -P {alt}")])
                    .output()
                    .map(|o| !o.status.success())
                    .unwrap_or(true)
                {
                    issues.push(format!("alternative `{alt}` not found on PATH"));
                }
            }
        }

        if issues.is_empty() {
            println!("OK    [{}]", rule.id);
        } else {
            any_fail = true;
            println!("FAIL  [{}]", rule.id);
            for issue in &issues {
                println!("        - {issue}");
            }
        }
    }

    println!("{}", "=".repeat(60));
    if any_fail {
        println!("Some rules have issues.");
        std::process::exit(1);
    } else {
        println!("All rules OK.");
    }
}

/// Evaluates one stdin command against the active ruleset and prints verdicts.
pub fn cmd_probe(profile_cfg: &coursers_core::config::ProfileConfig) {
    use coursers_core::loader::{ProfileFsRulesLoader, RulesLoader};
    use regex::Regex;
    let load_rules = || {
        ProfileFsRulesLoader {
            path: profile_cfg.rules_path.clone(),
        }
        .load()
    };
    use std::io::Read as _;

    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw).unwrap_or(0);
    let raw = raw.trim();

    // Accept: raw command string, JSON object with "command" key, or hook-style
    // {"tool_input":{"command":"..."}} / {"tool_name":"Bash","tool_input":...}
    let command: String = if let Ok(v) = serde_json::from_str::<Value>(raw) {
        v.get("command")
            .or_else(|| v.get("tool_input").and_then(|ti| ti.get("command")))
            .and_then(|c| c.as_str())
            .unwrap_or(raw)
            .to_string()
    } else {
        raw.to_string()
    };

    if command.is_empty() {
        eprintln!("crs probe: no command on stdin");
        std::process::exit(1);
    }

    let config = load_rules().unwrap_or_else(|e| {
        eprintln!(
            "[crs] warning: failed to load rules:\n{:?}",
            miette::Report::new(e)
        );
        coursers_core::rules::RulesConfig {
            rules: vec![],
            failure_learning: coursers_core::rules::FailureLearning::default(),
        }
    });

    println!("Command: {command}");
    println!("{}", "─".repeat(60));

    let mut any_match = false;

    for rule in &config.rules {
        if !rule.enabled {
            continue;
        }
        let pat_str = if rule.pattern_flags.contains('i') {
            format!("(?i){}", rule.pattern)
        } else {
            rule.pattern.clone()
        };
        let Ok(re) = Regex::new(&pat_str) else {
            continue;
        };
        if !re.is_match(&command) {
            continue;
        }
        any_match = true;

        // Find the first matching exception, if any
        let matched_exc: Option<&str> = rule.exceptions.iter().find_map(|exc| {
            Regex::new(exc)
                .map(|r| {
                    if r.is_match(&command) {
                        Some(exc.as_str())
                    } else {
                        None
                    }
                })
                .unwrap_or(None)
        });

        let running_titles = coursers_core::config::running_task_titles();
        let task_overridden = coursers_core::rules::task_overrides_rule(rule, &running_titles);

        if let Some(exc) = matched_exc {
            println!("ALLOW  [{}]", rule.id);
            println!("       pattern `{}` matched", rule.pattern);
            println!("       exception `{exc}` overrides → passthrough");
        } else if task_overridden {
            println!("ALLOW  [{}]", rule.id);
            println!("       pattern `{}` matched", rule.pattern);
            println!(
                "       task_override `{}` matches a running task → passthrough",
                rule.task_override.as_deref().unwrap_or_default()
            );
        } else {
            println!("BLOCK  [{}]", rule.id);
            println!("       pattern `{}` matched", rule.pattern);
            if let Some(ref pat) = rule.task_override {
                println!("       task_override `{pat}` set but no running task matches");
            }
            if let Some(ref msg) = rule.message {
                // Wrap message at 72 cols with 7-space indent
                let indent = "       ";
                let words = msg.split_whitespace();
                let mut line = format!("{indent}message: ");
                let prefix_len = line.len();
                for word in words {
                    if line.len() + word.len() + 1 > 79 && line.len() > prefix_len {
                        println!("{line}");
                        line = format!("{indent}         {word} ");
                    } else {
                        line.push_str(word);
                        line.push(' ');
                    }
                }
                if line.trim_end() != indent.trim_end() {
                    println!("{}", line.trim_end());
                }
            }
            println!();
            println!("       rendered diagnostic preview:");
            let span = re.find(&command).map(|m| m.range());
            let msg = rule
                .message
                .clone()
                .unwrap_or_else(|| format!("Blocked by rule '{}'.", rule.id));
            let rendered =
                coursers_core::diagnostics::RuleViolation::new(&command, &msg, span).render_fancy();
            for line in rendered.lines() {
                println!("       {line}");
            }
            // List exceptions that did NOT match (so user knows what would save them)
            if !rule.exceptions.is_empty() {
                println!("       would allow if any of:");
                for exc in &rule.exceptions {
                    println!("         - {exc}");
                }
            }
        }
        println!();
    }

    if !any_match {
        println!("PASS   no rule matched");
    }
}

/// Scans command history for unhandled commands and optional filter suggestions.
pub fn cmd_discover(
    profile_cfg: &coursers_core::config::ProfileConfig,
    all: bool,
    limit: usize,
    since: u32,
    format: &str,
    generate_filters: bool,
    min_count: u64,
) {
    use coursers_core::history::{DiscoverOpts, discover};
    use coursers_core::loader::{ProfileFsRulesLoader, RulesLoader};
    use coursers_core::obfsck::ObfsckMcp as _;
    use coursers_core::rtk::RtkAnalysis as _;
    use std::collections::HashMap;

    let root = std::env::var("CLAUDE_PROJECTS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| dirs::home_dir().expect("home dir").join(".claude/projects"));

    let current_dir = std::env::current_dir().ok();
    let src = coursers_core::jsonl_source::JsonlCommandSource::new(root, all, current_dir.clone());

    let rules_cfg = ProfileFsRulesLoader {
        path: profile_cfg.rules_path.clone(),
    }
    .load()
    .unwrap_or_else(|e| {
        eprintln!(
            "[crs] warning: failed to load rules:\n{:?}",
            miette::Report::new(e)
        );
        coursers_core::rules::RulesConfig {
            rules: vec![],
            failure_learning: coursers_core::rules::FailureLearning::default(),
        }
    });
    let opts = DiscoverOpts {
        limit,
        since_days: Some(since),
        all_projects: all,
        current_dir,
        min_count,
    };

    let report = discover(&src, &rules_cfg.rules, &opts);

    // Enrich with RTK data if rtk is on PATH.

    // Build stem -> (rtk_equivalent, est_savings_tokens, est_savings_pct) lookup.
    let rtk_map: HashMap<String, (String, u64, f64)> = crate::rtk::detect()
        .and_then(|c| c.discover(since))
        .map(|r| {
            r.supported
                .into_iter()
                .map(|e| {
                    (
                        e.command.clone(),
                        (e.rtk_equivalent, e.est_savings_tokens, e.est_savings_pct),
                    )
                })
                .collect()
        })
        .unwrap_or_default();

    match format {
        "json" => print_discover_json(&report),
        _ => print_discover_text(&report),
    }

    // An empty scan carries no information, so never let it overwrite a real report.
    // Reproduced 2026-09-30: with the default `--since 30` the scan found 0 sessions and
    // still rewrote a tracked 216-line .ctx/HANDOFF.tools.yaml down to 3 lines, which
    // then had to be recovered with `git checkout --`. Preserving the previous report is
    // strictly better than truncating it.
    let ctx = std::path::Path::new(".ctx");
    if ctx.is_dir() {
        if report.scanned_commands == 0 {
            eprintln!(
                "[crs] warning: discover scanned 0 Bash commands (since={since}); \
                 keeping the existing HANDOFF.tools.yaml. Widen --since if this is \
                 unexpected — an empty scan is also what a history parser that fails to \
                 match the current transcript format looks like."
            );
        } else if std::path::Path::new(".git").exists() {
            // HANDOFF.tools.yaml is a tracked file of a git checkout. Outside one, the cwd
            // is not a project root, and writing there leaves a stray file behind (a run
            // from ~/dev created ~/dev/.ctx/HANDOFF.tools.yaml).
            write_tools_yaml(&report, since, &rtk_map, ctx.join("HANDOFF.tools.yaml"));
        }

        // Generate project-local obfsck filters from unhandled command examples.
        if generate_filters {
            let client = crate::obfsck::detect();
            if let Some(client) = client {
                let examples: Vec<String> =
                    report.unhandled.iter().map(|f| f.example.clone()).collect();
                let suggestions = if examples.is_empty() {
                    vec![]
                } else {
                    client.generate_filters(&examples)
                };
                if !suggestions.is_empty() {
                    write_obfsck_filters(&suggestions, ctx.join("obfsck-filters.yaml"));
                }
            } else {
                eprintln!(
                    "obfsck-mcp is required for --generate-filters and is not on PATH; no filters generated"
                );
            }
        }
    }
}

fn write_tools_yaml(
    report: &coursers_core::history::DiscoverReport,
    since_days: u32,
    rtk_map: &std::collections::HashMap<String, (String, u64, f64)>,
    path: std::path::PathBuf,
) {
    use std::io::Write as _;

    let today = chrono::Local::now().format("%Y-%m-%d").to_string();

    let mut out = String::new();
    out.push_str(&format!("generated: {today}\n"));
    out.push_str(&format!("since_days: {since_days}\n"));
    out.push_str(&format!("sessions_scanned: {}\n", report.scanned_sessions));
    out.push_str(&format!("total_commands: {}\n", report.scanned_commands));

    if !report.intercepted.is_empty() {
        out.push_str("top_supported:\n");
        for f in &report.intercepted {
            out.push_str(&format!("  - command: {}\n", f.stem));
            out.push_str(&format!("    count: {}\n", f.count));
            if let Some(ref rule) = f.rule_id {
                out.push_str(&format!("    rule: {rule}\n"));
            }
            if let Some((rtk_eq, rtk_tokens, rtk_pct)) = rtk_map.get(&f.stem) {
                out.push_str(&format!("    rtk_equivalent: {rtk_eq}\n"));
                out.push_str(&format!("    est_savings_tokens: {rtk_tokens}\n"));
                out.push_str(&format!("    est_savings_pct: {rtk_pct}\n"));
            } else if f.est_tokens > 0 {
                out.push_str(&format!("    est_savings_tokens: {}\n", f.est_tokens));
            }
        }
    }

    if !report.unhandled.is_empty() {
        out.push_str("top_unhandled:\n");
        for f in &report.unhandled {
            let ex = if f.example.len() > 80 {
                format!("{}...", &f.example[..80])
            } else {
                f.example.clone()
            };
            out.push_str(&format!("  - base_command: {}\n", f.stem));
            out.push_str(&format!("    count: {}\n", f.count));
            out.push_str(&format!("    example: {:?}\n", ex));
        }
    }

    // Audit the YAML for secrets via obfsck-mcp before writing — surfaces hits to stderr.
    // obfsck is mandatory: if the audit cannot run, the file is not written.
    if !obfsck_audit_mcp(&out) {
        eprintln!(
            "refusing to write {}: obfsck-mcp is required for the secret audit and did not run",
            path.display()
        );
        return;
    }

    match std::fs::File::create(&path).and_then(|mut f| f.write_all(out.as_bytes())) {
        Ok(()) => eprintln!("wrote {}", path.display()),
        Err(e) => eprintln!("warn: could not write {}: {e}", path.display()),
    }
}

/// Audit content for secrets via obfsck-mcp; surface hits to stderr.
/// Returns `false` when obfsck-mcp is not on PATH, so the caller can refuse to write.
fn obfsck_audit_mcp(content: &str) -> bool {
    use coursers_core::obfsck::ObfsckMcp as _;
    let Some(client) = crate::obfsck::detect() else {
        return false;
    };
    let hits = client.audit(content);
    if !hits.is_empty() {
        eprintln!("obfsck: secret pattern hits in generated YAML:");
        for h in &hits {
            eprintln!("  {} ({})", h.label, h.count);
        }
    }
    true
}

/// Write filter suggestions from obfsck-mcp to `.ctx/obfsck-filters.yaml`.
/// Merges with any existing file — new patterns whose label already appears are skipped.
fn write_obfsck_filters(
    suggestions: &[coursers_core::obfsck::FilterSuggestion],
    path: std::path::PathBuf,
) {
    use std::io::Write as _;

    // Load existing labels to avoid duplicates.
    let existing_content = std::fs::read_to_string(&path).unwrap_or_default();
    let existing_labels: std::collections::HashSet<String> = existing_content
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            l.strip_prefix("- label: ").map(|s| s.trim().to_string())
        })
        .collect();

    let new_suggestions: Vec<&coursers_core::obfsck::FilterSuggestion> = suggestions
        .iter()
        .filter(|s| !existing_labels.contains(&s.label))
        .collect();

    if new_suggestions.is_empty() {
        // Nothing to add; leave file untouched.
        return;
    }

    let today = chrono::Local::now().format("%Y-%m-%d").to_string();

    // Build merged output: preserve existing lines, append new entries.
    let mut out = if existing_content.trim().is_empty() {
        format!(
            "# Generated by crs discover on {today}\n\
             # Review before committing — patterns are regex-based.\n\
             filters:\n"
        )
    } else {
        // Strip trailing newline; we'll re-add it cleanly.
        existing_content.trim_end().to_string() + "\n"
    };

    for s in &new_suggestions {
        out.push_str(&format!("  - label: {}\n", s.label));
        out.push_str(&format!("    pattern: {:?}\n", s.pattern));
    }

    match std::fs::File::create(&path).and_then(|mut f| f.write_all(out.as_bytes())) {
        Ok(()) => eprintln!("wrote {}", path.display()),
        Err(e) => eprintln!("warn: could not write {}: {e}", path.display()),
    }
}

fn print_discover_text(report: &coursers_core::history::DiscoverReport) {
    println!("CRS Discover — Savings Opportunities");
    println!("{}", "=".repeat(52));
    println!(
        "Scanned: {} sessions, {} Bash commands\n",
        report.scanned_sessions, report.scanned_commands
    );

    if !report.intercepted.is_empty() {
        println!("INTERCEPTED — commands with matching rules");
        println!("{}", "-".repeat(72));
        let has_tokens = report.intercepted.iter().any(|f| f.est_tokens > 0);
        if has_tokens {
            println!(
                "{:<24} {:>6}   {:<24} {:>12}",
                "Command", "Count", "Rule", "Output tokens"
            );
        } else {
            println!("{:<24} {:>6}   Rule", "Command", "Count");
        }
        for f in &report.intercepted {
            let rule = f.rule_id.as_deref().unwrap_or("-");
            if has_tokens {
                let savings = format_tokens(f.est_tokens);
                println!(
                    "{:<24} {:>6}   {:<24} {:>12}",
                    f.stem, f.count, rule, savings
                );
            } else {
                println!("{:<24} {:>6}   {}", f.stem, f.count, rule);
            }
        }
        let total_tokens: u64 = report.intercepted.iter().map(|f| f.est_tokens).sum();
        let total_cmds: u64 = report.intercepted.iter().map(|f| f.count).sum();
        println!("{}", "-".repeat(72));
        if has_tokens {
            println!(
                "Total: {} commands → {} output tokens",
                total_cmds, total_tokens
            );
        } else {
            println!(
                "Total: {} commands (no output data in sessions)",
                total_cmds
            );
        }
    }

    if !report.unhandled.is_empty() {
        println!("\nTOP UNHANDLED — no matching rule");
        println!("{}", "-".repeat(52));
        println!("{:<24} {:>6}   Example", "Command", "Count");
        for f in &report.unhandled {
            let ex = if f.example.len() > 36 {
                format!("{}...", &f.example[..36])
            } else {
                f.example.clone()
            };
            println!("{:<24} {:>6}   {}", f.stem, f.count, ex);
        }
        println!("{}", "-".repeat(52));
    }
}

fn print_discover_json(report: &coursers_core::history::DiscoverReport) {
    let out = serde_json::json!({
        "scanned_sessions": report.scanned_sessions,
        "scanned_commands": report.scanned_commands,
        "intercepted": report.intercepted.iter().map(|f| serde_json::json!({
            "stem": f.stem,
            "count": f.count,
            "example": f.example,
            "est_tokens": f.est_tokens,
            "rule_id": f.rule_id,
        })).collect::<Vec<_>>(),
        "unhandled": report.unhandled.iter().map(|f| serde_json::json!({
            "stem": f.stem,
            "count": f.count,
            "example": f.example,
        })).collect::<Vec<_>>(),
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

fn format_tokens(n: u64) -> String {
    if n >= 1000 {
        format!("~{:.1}K tokens", n as f64 / 1000.0)
    } else {
        format!("~{n} tokens")
    }
}

/// Prints cumulative block counts by rule.
pub fn cmd_stats() {
    use coursers_core::stats::{load, sorted_blocks, stats_path};

    let path = stats_path();
    let stats = load(&path);

    println!("CRS Block Stats — {}", path.display());
    println!("{}", "=".repeat(52));

    if stats.blocks.is_empty() {
        println!("No blocks recorded yet.");
        return;
    }

    let total: u64 = stats.blocks.values().sum();
    // qual:allow(dry) reason: "tabular format repeated across CLI display fns"
    println!("{:<32} {:>8}", "Rule", "Blocks");
    println!("{}", "-".repeat(42));
    for (rule_id, count) in sorted_blocks(&stats) {
        println!("{:<32} {:>8}", rule_id, count);
    }
    println!("{}", "-".repeat(42));
    println!("{:<32} {:>8}", "Total", total);
}

/// Aggregates and renders session insights with optional filters.
pub fn cmd_insights(format: &str, since: Option<u32>, repo: Option<&str>) {
    use coursers_core::insights::{aggregate, enrich, load_facets};

    let facets_dir = std::env::var("CLAUDE_FACETS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            dirs::home_dir()
                .expect("home dir")
                .join(".claude/usage-data/facets")
        });

    let projects_root = std::env::var("CLAUDE_PROJECTS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| dirs::home_dir().expect("home dir").join(".claude/projects"));

    if !facets_dir.exists() {
        eprintln!(
            "crs insights: facets directory not found: {}",
            facets_dir.display()
        );
        eprintln!("  Run /insights in Claude Code first to generate facet data.");
        std::process::exit(1);
    }

    let facets = load_facets(&facets_dir);
    let mut enriched = enrich(facets, &projects_root);

    // Filter by repo if requested
    if let Some(repo_filter) = repo {
        enriched.retain(|ef| {
            ef.git
                .as_ref()
                .map(|g| g.repo == repo_filter)
                .unwrap_or(false)
        });
    }

    // Filter by since days (based on git timestamp)
    if let Some(days) = since {
        use std::time::{SystemTime, UNIX_EPOCH};
        let cutoff_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .saturating_sub(days as u64 * coursers_core::date::SECS_PER_DAY);
        let cutoff = coursers_core::date::unix_secs_to_date_str(cutoff_secs);
        enriched.retain(|ef| {
            ef.git
                .as_ref()
                .and_then(|g| g.timestamp.as_deref())
                .map(|ts| &ts[..ts.len().min(10)] >= cutoff.as_str())
                .unwrap_or(true) // keep facets with no timestamp
        });
    }

    sort_enriched_newest_first(&mut enriched);
    let report = aggregate(&enriched);

    match format {
        "json" => println!("{}", serde_json::to_string_pretty(&report).unwrap()),
        _ => print_insights_table(&enriched),
    }
}

/// Audits or removes entries from prefix-learning state.
pub fn cmd_audit(remove: Option<String>) {
    use coursers_core::rx_prefix::{
        FilePrefixStore, FileProbeStore, PrefixStore as _, ProbeStore as _, audit_state,
    };

    let prefix_store = FilePrefixStore {
        path: FilePrefixStore::default_path(),
    };
    let probe_store = FileProbeStore {
        path: FileProbeStore::default_path(),
    };

    if let Some(ref key) = remove {
        match prefix_store.remove_mapping(key) {
            Ok(true) => println!("Removed mapping: {key}"),
            Ok(false) => println!("Key not found: {key}"),
            Err(e) => eprintln!("Error removing mapping: {e}"),
        }
        return;
    }

    let state = audit_state(&prefix_store);

    println!("Prefix Audit");
    println!("{}", "=".repeat(60));

    println!("\nConfirmed mappings ({})", state.mappings.len());
    println!("{}", "-".repeat(40));
    if state.mappings.is_empty() {
        println!("No confirmed mappings.");
    } else {
        for (key, prefix) in &state.mappings {
            println!("  {key} → {}", prefix.join(" "));
        }
    }

    let probes = probe_store.load();
    println!("\nPending probes ({})", probes.len());
    println!("{}", "-".repeat(40));
    if probes.is_empty() {
        println!("No pending probes.");
    } else {
        for probe in &probes {
            println!(
                "  key={} prefix={} state={:?} cmd={:?}",
                probe.key,
                probe.prefix.join(" "),
                probe.state,
                probe.original_command.as_str(),
            );
        }
    }
}

/// Generates candidate rules from unhandled command history.
pub fn cmd_suggest(
    profile_cfg: &coursers_core::config::ProfileConfig,
    all: bool,
    since: u32,
    limit: usize,
    format: &str,
) {
    use coursers_core::history::{DiscoverOpts, discover};
    use coursers_core::loader::{ProfileFsRulesLoader, RulesLoader};
    use coursers_core::suggest::suggest;

    let root = std::env::var("CLAUDE_PROJECTS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| dirs::home_dir().expect("home dir").join(".claude/projects"));

    let current_dir = std::env::current_dir().ok();
    let src = coursers_core::jsonl_source::JsonlCommandSource::new(root, all, current_dir.clone());

    let rules_cfg = ProfileFsRulesLoader {
        path: profile_cfg.rules_path.clone(),
    }
    .load()
    .unwrap_or_else(|e| {
        eprintln!(
            "[crs] warning: failed to load rules:\n{:?}",
            miette::Report::new(e)
        );
        coursers_core::rules::RulesConfig {
            rules: vec![],
            failure_learning: coursers_core::rules::FailureLearning::default(),
        }
    });
    let opts = DiscoverOpts {
        limit,
        since_days: Some(since),
        all_projects: all,
        current_dir,
        min_count: 1, // suggest always scans all frequencies
    };

    let report = discover(&src, &rules_cfg.rules, &opts);
    let suggestions = suggest(&report.unhandled);

    match format {
        "json" => println!("{}", serde_json::to_string_pretty(&suggestions).unwrap()),
        _ => {
            if suggestions.is_empty() {
                println!("No unhandled commands found — nothing to suggest.");
                return;
            }
            println!("CRS Suggest — Candidate Rules from Session History");
            println!("{}", "=".repeat(60));
            println!(
                "Based on top {} unhandled commands in the last {since} days.\n",
                suggestions.len()
            );
            println!("Add to ~/.config/coursers/course-correct-rules.json:\n");
            println!("[");
            for (i, s) in suggestions.iter().enumerate() {
                let comma = if i + 1 < suggestions.len() { "," } else { "" };
                println!("  {{");
                println!("    \"id\": \"{}\",", s.id);
                println!("    \"pattern\": \"{}\",", s.pattern.replace('"', "\\\""));
                println!("    \"message\": \"{}\",", s.message);
                println!("    \"enabled\": true");
                println!("    // seen {} time(s) — example: {}", s.count, s.example);
                println!("  }}{comma}");
            }
            println!("]");
        }
    }
}

/// Prints recent blocked-command history with optional rule filtering.
pub fn cmd_history(limit: usize, rule_filter: Option<&str>, format: &str) {
    use coursers_core::loader::{FsRulesLoader, RulesLoader};
    use coursers_core::stats::{load as load_stats, stats_path};
    use coursers_core::store::{FsStateStore, StateStore, state_path};

    let rules_cfg = FsRulesLoader.load().unwrap_or_default();
    let stats_p = stats_path();
    let stats = load_stats(&stats_p);

    let state_p = state_path(&rules_cfg.failure_learning);
    let state = FsStateStore { path: state_p }.load().unwrap_or_else(|e| {
        eprintln!("[crs] warning: failed to load state: {e}");
        coursers_core::state::State::default()
    });

    // Build per-rule history from stats last_seen + failure state entries
    #[derive(serde::Serialize)]
    struct HistoryEntry {
        rule_id: String,
        last_seen_unix: f64,
        last_seen_date: String,
        block_count: u64,
        command_preview: Option<String>,
    }

    let mut entries: Vec<HistoryEntry> = stats
        .last_seen
        .iter()
        .filter(|(rule_id, _)| rule_filter.map(|f| f == rule_id.as_str()).unwrap_or(true))
        .map(|(rule_id, &ts)| {
            let date = coursers_core::date::unix_secs_to_date_str(ts as u64);
            let count = stats.blocks.get(rule_id).copied().unwrap_or(0);
            // Best-effort: find a matching failure state entry for a command preview
            let preview = state
                .failures
                .values()
                .max_by(|a, b| {
                    a.last_seen
                        .partial_cmp(&b.last_seen)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|e| e.command_preview.clone());
            HistoryEntry {
                rule_id: rule_id.clone(),
                last_seen_unix: ts,
                last_seen_date: date,
                block_count: count,
                command_preview: preview,
            }
        })
        .collect();

    entries.sort_by(|a, b| {
        b.last_seen_unix
            .partial_cmp(&a.last_seen_unix)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    entries.truncate(limit);

    match format {
        "json" => println!("{}", serde_json::to_string_pretty(&entries).unwrap()),
        _ => {
            if entries.is_empty() {
                println!("No block history found.");
                return;
            }
            println!("CRS History — Recent Rule Firings");
            println!("{}", "=".repeat(70));
            println!("{:<12}  {:<30}  {:>6}", "Last Seen", "Rule", "Blocks");
            println!("{}", "-".repeat(54));
            for e in &entries {
                println!(
                    "{:<12}  {:<30}  {:>6}",
                    e.last_seen_date, e.rule_id, e.block_count
                );
                if let Some(ref preview) = e.command_preview {
                    let p = if preview.len() > 60 {
                        &preview[..60]
                    } else {
                        preview
                    };
                    println!("              └─ {p}");
                }
            }
        }
    }
}

/// Exports rules, statistics, and failure state as portable JSON.
pub fn cmd_export(out_path: Option<&str>) {
    use coursers_core::loader::{FsRulesLoader, RulesLoader};
    use coursers_core::stats::{load as load_stats, stats_path};
    use coursers_core::store::{FsStateStore, StateStore, state_path};

    let rules_cfg = FsRulesLoader.load().unwrap_or_default();
    let stats = load_stats(&stats_path());
    let state = FsStateStore {
        path: state_path(&rules_cfg.failure_learning),
    }
    .load()
    .unwrap_or_else(|e| {
        eprintln!("[crs] warning: failed to load state: {e}");
        coursers_core::state::State::default()
    });

    let snapshot = serde_json::json!({
        "exported_at": chrono::Local::now().to_rfc3339(),
        "rules": rules_cfg.rules.iter().map(|r| serde_json::json!({
            "id": r.id,
            "enabled": r.enabled,
            "pattern": r.pattern,
            "pattern_flags": r.pattern_flags,
            "exceptions": r.exceptions,
            "message": r.message,
        })).collect::<Vec<_>>(),
        "failure_learning": {
            "enabled": rules_cfg.failure_learning.enabled,
            "block_threshold": rules_cfg.failure_learning.block_threshold,
            "window_seconds": rules_cfg.failure_learning.window_seconds,
            "max_tracked_commands": rules_cfg.failure_learning.max_tracked_commands,
        },
        "stats": {
            "blocks": stats.blocks,
            "last_seen": stats.last_seen,
        },
        "failure_state_entries": state.failures.len(),
    });

    let json = serde_json::to_string_pretty(&snapshot).unwrap();

    match out_path {
        Some(path) => {
            std::fs::write(path, &json).unwrap_or_else(|e| {
                eprintln!("crs export: failed to write {path}: {e}");
                std::process::exit(1);
            });
            eprintln!("exported to {path}");
        }
        None => println!("{json}"),
    }
}

// TODO(historical-heatmap): Build heatmaps from the complete redb execution log rather
// than the single last_seen timestamp retained for each rule.
/// Renders rule activity as a time-based heatmap.
pub fn cmd_heat(rule_filter: Option<&str>) {
    use coursers_core::heat::build;
    use coursers_core::stats::{load as load_stats, stats_path};

    let stats = load_stats(&stats_path());

    if stats.last_seen.is_empty() {
        println!("No block history to plot — run some commands first.");
        return;
    }

    // Build firing list from last_seen: one data point per rule (the most recent firing).
    // This is sparse by design — stats only records the most recent timestamp per rule,
    // not a full log. The heatmap shows *when rules last fired*, not full density.
    let firings: Vec<(String, u64)> = stats
        .last_seen
        .iter()
        .filter(|(rule_id, _)| rule_filter.map(|f| f == rule_id.as_str()).unwrap_or(true))
        .map(|(rule_id, &ts)| (rule_id.clone(), ts as u64))
        .collect();

    if firings.is_empty() {
        println!("No data for rule filter.");
        return;
    }

    let hm = build(&firings);

    let title = match rule_filter {
        Some(r) => format!("CRS Heat — Rule firing times for [{r}]"),
        None => "CRS Heat — Rule firing times (hour × day)".to_string(),
    };
    println!("{title}");
    println!("{}", "=".repeat(title.len()));
    println!("Total data points: {}", hm.total_blocks);
    println!("(Note: one data point per rule — shows when each rule last fired)\n");
    print!("{}", hm.render());
}

/// Replays session commands against the active ruleset.
pub fn cmd_replay(session_path: Option<&str>, format: &str) {
    use coursers_core::loader::{FsRulesLoader, RulesLoader};
    use coursers_core::replay::{format_text, replay};

    let rules_cfg = FsRulesLoader.load().unwrap_or_default();

    // Resolve session file: explicit path or most-recent .jsonl for current project
    let jsonl_path: std::path::PathBuf = if let Some(p) = session_path {
        std::path::PathBuf::from(p)
    } else {
        let root = std::env::var("CLAUDE_PROJECTS_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| dirs::home_dir().expect("home dir").join(".claude/projects"));
        let current_dir = std::env::current_dir().ok();
        find_most_recent_session(&root, current_dir.as_deref()).unwrap_or_else(|| {
            eprintln!("crs replay: no session found for current project. Use --session <path>.");
            std::process::exit(1);
        })
    };

    // Parse commands from the JSONL file
    let content = std::fs::read_to_string(&jsonl_path).unwrap_or_else(|e| {
        eprintln!("crs replay: cannot read {}: {e}", jsonl_path.display());
        std::process::exit(1);
    });

    let commands: Vec<String> = content
        .lines()
        .filter_map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).ok()?;
            if v.get("type").and_then(|t| t.as_str()) != Some("assistant") {
                return None;
            }
            v.get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
                .into_iter()
                .flatten()
                .find_map(|block| {
                    if block.get("type").and_then(|t| t.as_str()) != Some("tool_use") {
                        return None;
                    }
                    if block.get("name").and_then(|n| n.as_str()) != Some("Bash") {
                        return None;
                    }
                    block
                        .get("input")
                        .and_then(|i| i.get("command"))
                        .and_then(|c| c.as_str())
                        .map(|s| s.to_string())
                })
        })
        .collect();

    if commands.is_empty() {
        println!("No Bash commands found in {}", jsonl_path.display());
        return;
    }

    let report = replay(&commands, &rules_cfg.rules);

    match format {
        "json" => {
            let out = serde_json::json!({
                "session": jsonl_path.display().to_string(),
                "total": report.entries.len(),
                "blocked": report.blocked,
                "passed": report.passed,
                "entries": report.entries.iter().map(|e| {
                    match &e.verdict {
                        coursers_core::replay::ReplayVerdict::Blocked { rule_id, message } => serde_json::json!({
                            "command": e.command,
                            "verdict": "blocked",
                            "rule_id": rule_id,
                            "message": message,
                        }),
                        coursers_core::replay::ReplayVerdict::Pass => serde_json::json!({
                            "command": e.command,
                            "verdict": "pass",
                        }),
                    }
                }).collect::<Vec<_>>(),
            });
            println!("{}", serde_json::to_string_pretty(&out).unwrap());
        }
        _ => {
            println!("Session: {}", jsonl_path.display());
            print!("{}", format_text(&report));
        }
    }
}

/// Find the most recently modified `.jsonl` file matching the current project directory.
pub fn cmd_nu_check(files: &[String], hooks: bool, nu_libs: bool) {
    use crate::nu_check::check_files;
    use walkdir::WalkDir;

    let mut paths: Vec<std::path::PathBuf> = files.iter().map(std::path::PathBuf::from).collect();

    if hooks {
        let hooks_dir = dirs::home_dir().expect("home dir").join(".claude/hooks/nu");
        for entry in WalkDir::new(&hooks_dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().map(|x| x == "nu").unwrap_or(false))
        {
            paths.push(entry.into_path());
        }
    }

    if nu_libs {
        let libs_dir = dirs::home_dir().expect("home dir").join("dev/nu_libs/lib");
        for entry in WalkDir::new(&libs_dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name() == "mod.nu")
        {
            paths.push(entry.into_path());
        }
    }

    if paths.is_empty() {
        if hooks || nu_libs {
            println!("ok (0 files)");
            return;
        }
        eprintln!("crs nu-check: no files specified. Use --hooks, --nu-libs, or pass file paths.");
        std::process::exit(1);
    }

    let result = check_files(&paths);

    if result.is_ok() {
        let count = paths.len();
        println!("ok ({count} file{})", if count == 1 { "" } else { "s" });
    } else {
        for e in &result.errors {
            eprintln!("{}", e.display());
        }
        std::process::exit(1);
    }
}

fn find_most_recent_session(
    root: &std::path::Path,
    current_dir: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    use walkdir::WalkDir;

    let cwd_str = current_dir.map(|p| p.to_string_lossy().to_string());

    let mut best: Option<(std::time::SystemTime, std::path::PathBuf)> = None;

    for entry in WalkDir::new(root)
        .min_depth(1)
        .max_depth(3)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.into_path();
        if path.extension().map(|x| x == "jsonl").unwrap_or(false) && path.is_file() {
            // Quick project filter: read first line, check cwd
            if let Some(ref cwd) = cwd_str {
                let ok = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|s| s.lines().next().map(|l| l.to_string()))
                    .and_then(|l| serde_json::from_str::<serde_json::Value>(&l).ok())
                    .and_then(|v| {
                        v.get("cwd")
                            .and_then(|c| c.as_str())
                            .map(|s| s == cwd.as_str())
                    })
                    .unwrap_or(false);
                if !ok {
                    continue;
                }
            }
            if let Ok(meta) = std::fs::metadata(&path)
                && let Ok(modified) = meta.modified()
                && best.as_ref().map(|(t, _)| modified > *t).unwrap_or(true)
            {
                best = Some((modified, path));
            }
        }
    }

    best.map(|(_, p)| p)
}

// ── Insights table formatting ───────────────────────────────────────────────

const COL_DATE: usize = 10;
const COL_REPO: usize = 14;
const COL_BRANCH: usize = 12;
const COL_OUTCOME: usize = 20;
const COL_HELPFULNESS: usize = 16;
const COL_FRICTION: usize = 8;

fn trunc(s: &str, width: usize) -> String {
    if s.len() <= width {
        format!("{s:<width$}")
    } else {
        s[..width].to_string()
    }
}

/// Builds the insights table header and separator.
pub fn insights_header() -> (String, String) {
    let header = format!(
        "{:<date$}  {:<repo$}  {:<branch$}  {:<outcome$}  {:<help$}  {:>friction$}  summary",
        "date",
        "repo",
        "branch",
        "outcome",
        "helpfulness",
        "friction",
        date = COL_DATE,
        repo = COL_REPO,
        branch = COL_BRANCH,
        outcome = COL_OUTCOME,
        help = COL_HELPFULNESS,
        friction = COL_FRICTION,
    );
    let sep = "-".repeat(header.len());
    (header, sep)
}

/// Formats one enriched session facet as an insights table row.
pub fn format_insight_row(
    ef: &coursers_core::insights::EnrichedFacet,
    summary_width: usize,
) -> String {
    let date = ef
        .git
        .as_ref()
        .and_then(|g| g.timestamp.as_deref())
        .map(|t| t[..t.len().min(COL_DATE)].to_string())
        .unwrap_or_else(|| "?".to_string());

    let repo = ef
        .git
        .as_ref()
        .map(|g| trunc(&g.repo, COL_REPO))
        .unwrap_or_else(|| "?".to_string());

    let branch = ef
        .git
        .as_ref()
        .and_then(|g| g.branch.as_deref())
        .map(|b| trunc(b, COL_BRANCH))
        .unwrap_or_else(|| "?".to_string());

    let outcome = ef
        .facet
        .outcome
        .as_deref()
        .map(|o| trunc(o, COL_OUTCOME))
        .unwrap_or_else(|| "?".to_string());

    let helpfulness = ef
        .facet
        .claude_helpfulness
        .as_deref()
        .map(|h| trunc(h, COL_HELPFULNESS))
        .unwrap_or_else(|| "?".to_string());

    let friction: u64 = ef.facet.friction_counts.values().sum();

    let summary_raw = ef.facet.brief_summary.as_deref().unwrap_or("");
    let summary = if summary_raw.len() > summary_width {
        summary_raw[..summary_width].to_string()
    } else {
        summary_raw.to_string()
    };

    format!(
        "{:<date$}  {:<repo$}  {:<branch$}  {:<outcome$}  {:<help$}  {:>friction$}  {}",
        date,
        repo,
        branch,
        outcome,
        helpfulness,
        friction,
        summary,
        date = COL_DATE,
        repo = COL_REPO,
        branch = COL_BRANCH,
        outcome = COL_OUTCOME,
        help = COL_HELPFULNESS,
        friction = COL_FRICTION,
    )
}

/// Sorts enriched session facets from newest to oldest.
pub fn sort_enriched_newest_first(enriched: &mut [coursers_core::insights::EnrichedFacet]) {
    enriched.sort_by(|a, b| {
        let ts_a = a.git.as_ref().and_then(|g| g.timestamp.as_deref());
        let ts_b = b.git.as_ref().and_then(|g| g.timestamp.as_deref());
        match (ts_a, ts_b) {
            (Some(a), Some(b)) => b.cmp(a),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
    });
}

fn print_insights_table(enriched: &[coursers_core::insights::EnrichedFacet]) {
    let summary_width = 60usize;
    let (header, sep) = insights_header();
    println!("{header}");
    println!("{sep}");
    for ef in enriched {
        println!("{}", format_insight_row(ef, summary_width));
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;
    use crate::{Cli, Command};
    use clap::Parser;

    #[test]
    fn log_outcome_truncation_stops_before_partial_unicode_character() {
        let value = format!("{}🦀suffix", "a".repeat(59));

        let deny = coursers_core::hook::log::Outcome::Deny {
            message: value.clone(),
        };
        let rewrite = coursers_core::hook::log::Outcome::Rewrite { to: value };

        assert_eq!(
            format_log_outcome(&deny),
            format!("DENY: {}", "a".repeat(59))
        );
        assert_eq!(
            format_log_outcome(&rewrite),
            format!("REWRITE: {}", "a".repeat(59))
        );
    }

    #[test]
    fn discover_default_no_generate_filters() {
        let cli = Cli::try_parse_from(["coursers", "discover"]).unwrap();
        match cli.command {
            Command::Discover {
                generate_filters, ..
            } => {
                assert!(!generate_filters);
            }
            _ => panic!("expected Discover"),
        }
    }

    #[test]
    fn discover_generate_filters_flag() {
        let cli = Cli::try_parse_from(["coursers", "discover", "--generate-filters"]).unwrap();
        match cli.command {
            Command::Discover {
                generate_filters, ..
            } => {
                assert!(generate_filters);
            }
            _ => panic!("expected Discover"),
        }
    }

    #[test]
    fn write_obfsck_filters_merges_existing() {
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("obfsck-filters.yaml");

        // Write an existing file with one pattern
        let existing = "# Generated by crs discover\nfilters:\n  - label: existing\n    pattern: \"existing-pat\"\n";
        std::fs::write(&path, existing).unwrap();

        let new_suggestions = vec![
            coursers_core::obfsck::FilterSuggestion {
                label: "new-label".to_string(),
                pattern: "new-pat".to_string(),
            },
            // duplicate of existing — should not double-add
            coursers_core::obfsck::FilterSuggestion {
                label: "existing".to_string(),
                pattern: "existing-pat".to_string(),
            },
        ];

        write_obfsck_filters(&new_suggestions, path.clone());

        let content = std::fs::read_to_string(&path).unwrap();
        // existing pattern retained
        assert!(
            content.contains("existing-pat"),
            "existing pattern must be retained"
        );
        // new pattern added
        assert!(content.contains("new-pat"), "new pattern must be added");
        // no duplicate label — "existing" should appear exactly once as a label value
        let label_count = content
            .lines()
            .filter(|l| l.trim() == "- label: existing")
            .count();
        assert_eq!(label_count, 1, "duplicate label must not be written twice");
    }

    // qual:allow(test_quality) reason: "SUT is rewrite_command from rx_prefix, not a local fn"
    #[test]
    fn rewrite_applies_rx_prefix_when_prefixes_toml_present() {
        use coursers_core::rx_prefix::{RxPrefixConfig, rewrite_command};
        use std::collections::HashMap;

        let config = RxPrefixConfig {
            mappings: HashMap::from([(
                "gh".to_string(),
                vec![
                    "op".to_string(),
                    "plugin".to_string(),
                    "run".to_string(),
                    "--".to_string(),
                ],
            )]),
            candidate_prefixes: vec![],
        };
        let result = rewrite_command("gh issue list", &config);
        assert_eq!(result.rewritten, "op plugin run -- gh issue list");
    }

    fn make_stats_store(dir: &tempfile::TempDir) -> coursers_core::rx_prefix::FileStatsStore {
        coursers_core::rx_prefix::FileStatsStore::new(dir.path().join("stats.toml"))
    }

    fn make_probing_entry(
        key: &str,
        prefix: &[&str],
        cmd: &str,
    ) -> coursers_core::rx_prefix::ProbeEntry {
        use coursers_core::rx_prefix::{OriginalCommand, ProbeEntry, ProbeState, SuccessPredicate};
        ProbeEntry {
            key: key.to_string(),
            prefix: prefix.iter().map(|s| s.to_string()).collect(),
            success_when: SuccessPredicate::exit_zero(),
            original_command: OriginalCommand::from(cmd),
            state: ProbeState::Probing,
            candidate_index: 0,
        }
    }

    #[test]
    fn probe_result_confirms_mapping_on_success() {
        use coursers_core::rx_prefix::{
            FilePrefixStore, FileProbeStore, PrefixStore as _, ProbeStore as _,
        };
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let probe_store = FileProbeStore {
            path: dir.path().join("candidates.toml"),
        };
        let _ = probe_store.write(&[make_probing_entry(
            "gh",
            &["op", "plugin", "run", "--"],
            "gh issue list",
        )]);

        let prefix_store = FilePrefixStore {
            path: dir.path().join("prefixes.toml"),
        };
        let stats_store = make_stats_store(&dir);
        let msg = handle_probe_result(
            "op plugin run -- gh issue list",
            0,
            &probe_store,
            &prefix_store,
            &stats_store,
        );

        assert!(msg.is_some());
        assert!(msg.unwrap().contains("confirmed"));
        assert!(probe_store.load().is_empty());
        assert!(prefix_store.load().mappings.contains_key("gh"));
    }

    #[test]
    fn probe_result_discards_on_failure() {
        use coursers_core::rx_prefix::{
            FilePrefixStore, FileProbeStore, PrefixStore as _, ProbeStore as _,
        };
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let probe_store = FileProbeStore {
            path: dir.path().join("candidates.toml"),
        };
        let _ = probe_store.write(&[make_probing_entry(
            "gh",
            &["op", "plugin", "run", "--"],
            "gh issue list",
        )]);

        let prefix_store = FilePrefixStore {
            path: dir.path().join("prefixes.toml"),
        };
        let stats_store = make_stats_store(&dir);
        let msg = handle_probe_result(
            "op plugin run -- gh issue list",
            1,
            &probe_store,
            &prefix_store,
            &stats_store,
        );

        assert!(msg.is_some());
        assert!(msg.unwrap().contains("failed"));
        assert!(probe_store.load().is_empty());
        assert!(prefix_store.load().mappings.is_empty());
    }

    #[test]
    fn audit_subcommand_parses() {
        let cli = Cli::try_parse_from(["coursers", "audit"]).unwrap();
        assert!(matches!(cli.command, Command::Audit { remove: None }));
    }

    #[test]
    fn audit_remove_flag_parses() {
        let cli = Cli::try_parse_from(["coursers", "audit", "--remove", "gh"]).unwrap();
        assert!(matches!(cli.command, Command::Audit { remove: Some(ref k) } if k == "gh"));
    }

    #[test]
    fn audit_state_empty_stores_returns_empty() {
        use coursers_core::rx_prefix::{FilePrefixStore, audit_state};
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let prefix_store = FilePrefixStore {
            path: dir.path().join("prefixes.toml"),
        };

        let state = audit_state(&prefix_store);
        assert!(state.mappings.is_empty());
    }

    #[test]
    fn audit_state_returns_sorted_mappings() {
        use coursers_core::rx_prefix::{FilePrefixStore, PrefixStore as _, audit_state};
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let prefix_store = FilePrefixStore {
            path: dir.path().join("prefixes.toml"),
        };

        let _ = prefix_store.confirm_mapping(
            "gh",
            &[
                "op".to_string(),
                "plugin".to_string(),
                "run".to_string(),
                "--".to_string(),
            ],
        );
        let _ = prefix_store.confirm_mapping(
            "cargo",
            &["dotenvx".to_string(), "run".to_string(), "--".to_string()],
        );

        let state = audit_state(&prefix_store);
        // Sorted: cargo before gh
        assert_eq!(state.mappings[0].0, "cargo");
        assert_eq!(state.mappings[1].0, "gh");
    }

    #[test]
    fn is_plausible_executable_rejects_shell_noise() {
        for token in &[
            "if", "else", "fi", "for", "do", "done", "then", "case", "esac",
        ] {
            assert!(!is_plausible_executable(token), "should reject: {token}");
        }
    }

    #[test]
    fn is_plausible_executable_rejects_special_chars() {
        assert!(!is_plausible_executable("code=$?"));
        assert!(!is_plausible_executable("d=json.load(sys.stdin)"));
        assert!(!is_plausible_executable("/usr/bin/foo"));
        assert!(!is_plausible_executable("$HOME"));
        assert!(!is_plausible_executable("'quoted'"));
    }

    #[test]
    fn is_plausible_executable_accepts_real_commands() {
        assert!(is_plausible_executable("cargo"));
        assert!(is_plausible_executable("gh"));
        assert!(is_plausible_executable("crs"));
        assert!(is_plausible_executable("echo"));
        assert!(is_plausible_executable("printf"));
        assert!(is_plausible_executable("coursers"));
    }

    #[test]
    fn probe_result_skips_non_op_plugin_with_op_prefix() {
        use coursers_core::rx_prefix::{
            FilePrefixStore, FileProbeStore, PrefixStore as _, ProbeStore as _,
        };
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let probe_store = FileProbeStore {
            path: dir.path().join("candidates.toml"),
        };
        // "crs" is NOT in OP_PLUGIN_EXECUTABLES
        let _ = probe_store.write(&[make_probing_entry(
            "crs",
            &["op", "plugin", "run", "--"],
            "crs rewrite",
        )]);

        let prefix_store = FilePrefixStore {
            path: dir.path().join("prefixes.toml"),
        };
        let stats_store = make_stats_store(&dir);
        // Even on success, should NOT confirm mapping for non-op-plugin
        handle_probe_result(
            "op plugin run -- crs rewrite",
            0,
            &probe_store,
            &prefix_store,
            &stats_store,
        );

        assert!(prefix_store.load().mappings.is_empty());
        assert!(probe_store.load().is_empty());
    }

    #[test]
    fn remove_mapping_returns_true_on_hit() {
        use coursers_core::rx_prefix::{FilePrefixStore, PrefixStore as _};
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("prefixes.toml");
        let store = FilePrefixStore { path: path.clone() };
        let _ = store.confirm_mapping(
            "gh",
            &[
                "op".to_string(),
                "plugin".to_string(),
                "run".to_string(),
                "--".to_string(),
            ],
        );

        assert!(store.remove_mapping("gh").unwrap());
        assert!(store.load().mappings.is_empty());
    }

    #[test]
    fn remove_mapping_returns_false_on_miss() {
        use coursers_core::rx_prefix::{FilePrefixStore, PrefixStore as _};
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("prefixes.toml");
        let store = FilePrefixStore { path };
        assert!(!store.remove_mapping("nonexistent").unwrap());
    }

    #[test]
    fn filter_redacts_output_matching_obfsck_patterns() {
        use coursers_core::filters::{ObfsckFilters, RedactRule, apply_redaction};

        let filters = ObfsckFilters {
            filters: vec![RedactRule {
                label: "api-key".to_string(),
                pattern: r"sk-[A-Za-z0-9]{10,}".to_string(),
            }],
        };
        let output = "normal line\nsk-abc1234567890 leaked\nclean";
        let result = apply_redaction(output, &filters);
        assert!(result.contains("[REDACTED]"));
        assert!(!result.contains("sk-abc1234567890"));
        assert!(result.contains("normal line"));
    }
    // ── Insights table tests ────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn make_enriched(
        session_id: &str,
        repo: &str,
        branch: &str,
        timestamp: &str,
        outcome: &str,
        helpfulness: &str,
        friction: Vec<(&str, u64)>,
        summary: &str,
    ) -> coursers_core::insights::EnrichedFacet {
        use coursers_core::insights::{EnrichedFacet, FacetRecord, GitContext};
        use std::collections::HashMap;
        EnrichedFacet {
            facet: FacetRecord {
                session_id: session_id.to_string(),
                underlying_goal: None,
                goal_categories: HashMap::new(),
                outcome: Some(outcome.to_string()),
                user_satisfaction_counts: HashMap::new(),
                claude_helpfulness: Some(helpfulness.to_string()),
                session_type: None,
                friction_counts: friction
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect(),
                friction_detail: None,
                primary_success: None,
                brief_summary: Some(summary.to_string()),
            },
            git: Some(GitContext {
                repo: repo.to_string(),
                cwd: format!("/Users/joe/dev/{repo}"),
                branch: Some(branch.to_string()),
                timestamp: Some(timestamp.to_string()),
            }),
        }
    }

    #[test]
    fn format_insight_row_all_fields_present() {
        let ef = make_enriched(
            "s1",
            "coursers",
            "main",
            "2026-06-07T10:00:00Z",
            "fully_achieved",
            "very_helpful",
            vec![],
            "added match-lines filter",
        );
        let row = format_insight_row(&ef, 40);
        assert!(row.contains("2026-06-07"), "date missing: {row}");
        assert!(row.contains("coursers"), "repo missing: {row}");
        assert!(row.contains("main"), "branch missing: {row}");
        assert!(row.contains("fully_achieved"), "outcome missing: {row}");
        assert!(row.contains("very_helpful"), "helpfulness missing: {row}");
        assert!(row.contains("added match-lines"), "summary missing: {row}");
    }

    #[test]
    fn format_insight_row_no_git_context() {
        use coursers_core::insights::{EnrichedFacet, FacetRecord};
        use std::collections::HashMap;
        let ef = EnrichedFacet {
            facet: FacetRecord {
                session_id: "s2".to_string(),
                underlying_goal: None,
                goal_categories: HashMap::new(),
                outcome: Some("fully_achieved".to_string()),
                user_satisfaction_counts: HashMap::new(),
                claude_helpfulness: Some("very_helpful".to_string()),
                session_type: None,
                friction_counts: HashMap::new(),
                friction_detail: None,
                primary_success: None,
                brief_summary: None,
            },
            git: None,
        };
        let row = format_insight_row(&ef, 40);
        // date/repo/branch have no git context → three "?" placeholders in first 40 chars
        let leading = &row[..40.min(row.len())];
        let q_count = leading.matches('?').count();
        assert!(
            q_count >= 3,
            "expected >=3 '?' in leading cols, got {q_count}: {row}"
        );
        // outcome and helpfulness should still appear
        assert!(row.contains("fully_achieved"), "outcome missing: {row}");
        assert!(row.contains("very_helpful"), "helpfulness missing: {row}");
    }

    #[test]
    fn format_insight_row_sums_friction() {
        let ef = make_enriched(
            "s3",
            "minibox",
            "main",
            "2026-06-06T08:00:00Z",
            "partially_achieved",
            "moderately_helpful",
            vec![("wrong_approach", 3), ("buggy_code", 2)],
            "friction test",
        );
        let row = format_insight_row(&ef, 40);
        assert!(row.contains("5"), "friction sum 5 missing: {row}");
    }

    #[test]
    fn format_insight_row_truncates_long_fields() {
        let ef = make_enriched(
            "s4",
            "a-very-long-repo-name-that-exceeds-limit",
            "feature/very-long-branch-name",
            "2026-06-05T00:00:00Z",
            "fully_achieved_with_extra_words_appended",
            "extremely_helpful_rating_value",
            vec![],
            "summary",
        );
        let row = format_insight_row(&ef, 40);
        // repo col must be <= COL_REPO chars (14), check via field split
        let fields: Vec<&str> = row.splitn(8, "  ").collect();
        assert!(
            fields[1].trim().len() <= COL_REPO,
            "repo too wide: {:?}",
            fields[1]
        );
        assert!(
            fields[2].trim().len() <= COL_BRANCH,
            "branch too wide: {:?}",
            fields[2]
        );
        assert!(
            fields[3].trim().len() <= COL_OUTCOME,
            "outcome too wide: {:?}",
            fields[3]
        );
        assert!(
            fields[4].trim().len() <= COL_HELPFULNESS,
            "helpfulness too wide: {:?}",
            fields[4]
        );
    }

    #[test]
    fn sort_enriched_newest_first_orders_correctly() {
        use coursers_core::insights::{EnrichedFacet, FacetRecord, GitContext};
        use std::collections::HashMap;
        let make = |ts: Option<&str>| -> EnrichedFacet {
            EnrichedFacet {
                facet: FacetRecord {
                    session_id: ts.unwrap_or("none").to_string(),
                    underlying_goal: None,
                    goal_categories: HashMap::new(),
                    outcome: None,
                    user_satisfaction_counts: HashMap::new(),
                    claude_helpfulness: None,
                    session_type: None,
                    friction_counts: HashMap::new(),
                    friction_detail: None,
                    primary_success: None,
                    brief_summary: None,
                },
                git: ts.map(|t| GitContext {
                    repo: "r".to_string(),
                    cwd: "/r".to_string(),
                    branch: None,
                    timestamp: Some(t.to_string()),
                }),
            }
        };
        let mut v = vec![
            make(Some("2026-06-05")),
            make(None),
            make(Some("2026-06-07")),
            make(Some("2026-06-06")),
        ];
        sort_enriched_newest_first(&mut v);
        assert_eq!(v[0].facet.session_id, "2026-06-07");
        assert_eq!(v[1].facet.session_id, "2026-06-06");
        assert_eq!(v[2].facet.session_id, "2026-06-05");
        assert_eq!(v[3].facet.session_id, "none", "no-timestamp rows last");
    }

    #[test]
    fn insights_header_separator_matches_header_width() {
        let (header, sep) = insights_header();
        assert_eq!(
            header.len(),
            sep.len(),
            "sep width {sep_len} != header width {header_len}",
            sep_len = sep.len(),
            header_len = header.len()
        );
        assert!(header.contains("date"));
        assert!(header.contains("repo"));
        assert!(header.contains("friction"));
        assert!(header.contains("summary"));
    }

    #[test]
    fn print_insights_table_row_count_matches_input() {
        let ef1 = make_enriched(
            "a",
            "r1",
            "main",
            "2026-06-07T00:00:00Z",
            "fully_achieved",
            "very_helpful",
            vec![],
            "s1",
        );
        let ef2 = make_enriched(
            "b",
            "r2",
            "main",
            "2026-06-06T00:00:00Z",
            "partially_achieved",
            "moderately_helpful",
            vec![],
            "s2",
        );
        // Smoke: function runs without panic for 2 rows
        print_insights_table(&[ef1, ef2]);
    }

    #[test]
    fn parse_hook_event_accepts_full_verified_set() {
        let events = [
            "pre-tool-use",
            "post-tool-use",
            "session-start",
            "session-end",
            "permission-request",
            "pre-compact",
            "post-compact",
            "user-prompt-submit",
            "subagent-start",
            "stop",
            "subagent-stop",
        ];

        for event in events {
            assert!(
                parse_hook_event(event).is_some(),
                "expected event to parse: {event}"
            );
        }
    }

    #[test]
    fn missing_codex_hooks_accepts_full_front_controller_manifest() {
        let json = serde_json::json!({
            "hooks": {
                "SessionStart": [{
                    "matcher": "startup|resume",
                    "hooks": [{"command": "crs hook --target codex session-start"}]
                }],
                "PreToolUse": [{
                    "matcher": "Bash",
                    "hooks": [{"command": "crs hook --target codex pre-tool-use"}]
                }],
                "PostToolUse": [
                    {
                        "matcher": "Bash",
                        "hooks": [{"command": "crs hook --target codex post-tool-use"}]
                    },
                    {
                        "matcher": "Edit|Write",
                        "hooks": [{"command": "crs hook --target codex post-tool-use"}]
                    }
                ],
                "PermissionRequest": [{
                    "hooks": [{"command": "crs hook --target codex permission-request"}]
                }],
                "PreCompact": [{
                    "hooks": [{"command": "crs hook --target codex pre-compact"}]
                }],
                "PostCompact": [{
                    "hooks": [{"command": "crs hook --target codex post-compact"}]
                }],
                "UserPromptSubmit": [{
                    "hooks": [{"command": "crs hook --target codex user-prompt-submit"}]
                }],
                "SubagentStart": [{
                    "hooks": [{"command": "crs hook --target codex subagent-start"}]
                }],
                "SubagentStop": [{
                    "hooks": [{"command": "crs hook --target codex subagent-stop"}]
                }],
                "Stop": [{
                    "hooks": [{"command": "crs hook --target codex stop"}]
                }]
            }
        });

        assert!(missing_codex_hooks(&json).is_empty());
    }

    #[test]
    fn missing_codex_hooks_reports_all_when_hooks_key_absent() {
        let json = serde_json::json!({});
        let missing = missing_codex_hooks(&json);
        assert_eq!(missing.len(), codex_expected_hooks().len());
    }

    #[test]
    fn missing_codex_hooks_reports_only_absent_entries() {
        let json = serde_json::json!({
            "hooks": {
                "SessionStart": [{
                    "matcher": "startup|resume",
                    "hooks": [{"command": "crs hook --target codex session-start"}]
                }]
            }
        });

        let missing = missing_codex_hooks(&json);
        assert_eq!(missing.len(), codex_expected_hooks().len() - 1);
        assert!(!missing.iter().any(|m| m.starts_with("SessionStart")));
        assert!(missing.iter().any(|m| m.starts_with("Stop ->")));
    }

    #[test]
    fn missing_codex_hooks_formats_entries_with_and_without_matcher() {
        let json = serde_json::json!({});
        let missing = missing_codex_hooks(&json);

        assert!(
            missing
                .iter()
                .any(|m| m == "PreToolUse [Bash] -> crs hook --target codex pre-tool-use"),
            "expected matcher-bracketed entry, got: {missing:?}"
        );
        assert!(
            missing
                .iter()
                .any(|m| m == "Stop -> crs hook --target codex stop"),
            "expected matcher-less entry, got: {missing:?}"
        );
    }

    #[test]
    fn hook_array_contains_command_rejects_wrong_matcher() {
        let json = serde_json::json!({
            "hooks": {
                "PreToolUse": [{
                    "matcher": "Edit",
                    "hooks": [{"command": "crs hook --target codex pre-tool-use"}]
                }]
            }
        });

        assert!(!hook_array_contains_command(
            &json,
            "PreToolUse",
            Some("Bash"),
            "crs hook --target codex pre-tool-use"
        ));
    }

    #[test]
    fn hook_array_contains_command_rejects_wrong_command() {
        let json = serde_json::json!({
            "hooks": {
                "PreToolUse": [{
                    "matcher": "Bash",
                    "hooks": [{"command": "some other command"}]
                }]
            }
        });

        assert!(!hook_array_contains_command(
            &json,
            "PreToolUse",
            Some("Bash"),
            "crs hook --target codex pre-tool-use"
        ));
    }

    #[test]
    fn hook_array_contains_command_rejects_unexpected_matcher_when_none_expected() {
        let json = serde_json::json!({
            "hooks": {
                "Stop": [{
                    "matcher": "unexpected",
                    "hooks": [{"command": "crs hook --target codex stop"}]
                }]
            }
        });

        assert!(!hook_array_contains_command(
            &json,
            "Stop",
            None,
            "crs hook --target codex stop"
        ));
    }

    #[test]
    fn hook_array_contains_command_true_when_matcher_absent_as_expected() {
        let json = serde_json::json!({
            "hooks": {
                "Stop": [{
                    "hooks": [{"command": "crs hook --target codex stop"}]
                }]
            }
        });

        assert!(hook_array_contains_command(
            &json,
            "Stop",
            None,
            "crs hook --target codex stop"
        ));
    }

    #[test]
    fn is_op_plugin_prefix_matches_exact_form() {
        let prefix = vec![
            "op".to_string(),
            "plugin".to_string(),
            "run".to_string(),
            "--".to_string(),
        ];
        assert!(is_op_plugin_prefix(&prefix));
    }

    #[test]
    fn is_op_plugin_prefix_rejects_wrong_length() {
        let prefix = vec!["op".to_string(), "plugin".to_string(), "run".to_string()];
        assert!(!is_op_plugin_prefix(&prefix));
    }

    #[test]
    fn is_op_plugin_prefix_rejects_wrong_words() {
        let prefix = vec![
            "op".to_string(),
            "item".to_string(),
            "run".to_string(),
            "--".to_string(),
        ];
        assert!(!is_op_plugin_prefix(&prefix));
    }

    #[test]
    fn command_key_extracts_first_token() {
        assert_eq!(command_key("git commit -m 'hi'"), "git");
        assert_eq!(command_key("  cargo test  "), "cargo");
    }

    #[test]
    fn command_key_falls_back_on_unparseable_input() {
        // Unbalanced quote can't be split by shell-words; falls back to trimmed raw string.
        assert_eq!(command_key("echo 'unterminated"), "echo 'unterminated");
    }

    #[test]
    fn command_key_empty_string() {
        assert_eq!(command_key(""), "");
    }

    #[test]
    fn parse_hook_event_known_values() {
        use coursers_core::hook_pipeline::HookEvent;
        assert_eq!(
            parse_hook_event("pre-tool-use"),
            Some(HookEvent::PreToolUse)
        );
        assert_eq!(
            parse_hook_event("post-tool-use"),
            Some(HookEvent::PostToolUse)
        );
        assert_eq!(parse_hook_event("stop"), Some(HookEvent::Stop));
        assert_eq!(
            parse_hook_event("subagent-stop"),
            Some(HookEvent::SubagentStop)
        );
    }

    #[test]
    fn parse_hook_event_unknown_value_returns_none() {
        assert_eq!(parse_hook_event("not-a-real-event"), None);
        assert_eq!(parse_hook_event(""), None);
    }

    #[test]
    fn codex_backend_filename_session_start() {
        use coursers_core::hook_pipeline::HookEvent;
        assert_eq!(
            codex_backend_filename(HookEvent::SessionStart, None),
            Some("session-start.crux")
        );
    }

    #[test]
    fn codex_backend_filename_post_tool_use_edit_write() {
        use coursers_core::hook_pipeline::HookEvent;
        assert_eq!(
            codex_backend_filename(HookEvent::PostToolUse, Some("Edit")),
            Some("post-tool-use-edit-write.crux")
        );
        assert_eq!(
            codex_backend_filename(HookEvent::PostToolUse, Some("Write")),
            Some("post-tool-use-edit-write.crux")
        );
    }

    #[test]
    fn codex_backend_filename_post_tool_use_bash_default() {
        use coursers_core::hook_pipeline::HookEvent;
        assert_eq!(
            codex_backend_filename(HookEvent::PostToolUse, Some("Bash")),
            Some("post-tool-use-bash.crux")
        );
        assert_eq!(
            codex_backend_filename(HookEvent::PostToolUse, None),
            Some("post-tool-use-bash.crux")
        );
    }

    #[test]
    fn codex_backend_filename_session_end_is_none() {
        use coursers_core::hook_pipeline::HookEvent;
        assert_eq!(codex_backend_filename(HookEvent::SessionEnd, None), None);
    }

    #[test]
    fn format_tokens_under_1000() {
        assert_eq!(format_tokens(0), "~0 tokens");
        assert_eq!(format_tokens(999), "~999 tokens");
    }

    #[test]
    fn format_tokens_thousands_format() {
        assert_eq!(format_tokens(1000), "~1.0K tokens");
        assert_eq!(format_tokens(1500), "~1.5K tokens");
        assert_eq!(format_tokens(123_456), "~123.5K tokens");
    }

    #[test]
    fn trunc_pads_short_strings() {
        assert_eq!(trunc("hi", 5), "hi   ");
    }

    #[test]
    fn trunc_cuts_long_strings() {
        assert_eq!(trunc("abcdefgh", 4), "abcd");
    }

    #[test]
    fn trunc_exact_width_unchanged() {
        assert_eq!(trunc("abcd", 4), "abcd");
    }

    #[test]
    fn build_profile_defaults_build_without_panic() {
        // Smoke test: no explicit overrides should still produce a usable config.
        let _cfg = crate::build_profile(None, None, None);
    }

    #[test]
    fn build_profile_with_explicit_profile_name() {
        let _cfg = crate::build_profile(Some("codex".to_string()), None, None);
    }
}
