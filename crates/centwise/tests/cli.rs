//! Runs the real program against invented logs.
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(home: &Path, args: &[&str]) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_centwise"))
        .args(args)
        .env("HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .output()
        .unwrap();
    (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
}
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/home")
}
fn has(text: &str, parts: &[&str]) {
    for p in parts {
        assert!(text.contains(p), "missing {p:?} in:\n{text}");
    }
}
/// A home folder containing one log file.
fn home(name: &str, file: &str, text: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    add(&dir, file, text);
    dir
}
fn add(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}
fn claude_line(id: &str, output: u64, extra: &str) -> String {
    format!(
        r#"{{"type":"assistant","timestamp":"2026-12-16T09:00:00Z","requestId":"r{id}","cwd":"/w/demo"{extra},"message":{{"id":"m{id}","model":"claude-opus-5-5","usage":{{"input_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":100000,"output_tokens":{output}}}}}}}"#
    ) + "\n"
}

#[test]
fn all_three_agents_are_read() {
    // The Codex and Gemini totals were checked against ccusage 20.1.3.
    let (ok, t) = run(&fixtures(), &["sessions"]);
    assert!(ok);
    has(&t, &["3 session(s)", "$1.112", "$0.411", "$0.389", "claude", "codex", "gemini"]);
}
#[test]
fn a_cheaper_model_for_one_prompt_can_cost_more() {
    let (ok, t) = run(&fixtures(), &["whatif", "--agent", "claude", "--session", "main", "--prompt", "4", "--model", "claude-sonnet-5"]);
    assert!(ok);
    has(&t, &["$1.112", "$1.837", "+65.2%"]);
    let (_, t) = run(&fixtures(), &["check", "--agent", "claude", "--model", "claude-sonnet-5"]);
    has(&t, &["6 look cheaper", "6  actually cost MORE", "-$0.093", "+$0.725"]);
}
#[test]
fn the_model_already_used_costs_the_same() {
    for (agent, model, cost) in [("claude", "claude-opus-5-5", "$1.112"), ("codex", "gpt-6.1-sol", "$0.411"), ("gemini", "gemini-3.1-pro-preview", "$0.389")] {
        let (_, t) = run(&fixtures(), &["whatif", "--agent", agent, "--model", model]);
        has(&t, &[cost, "+0.0%"]);
    }
}
#[test]
fn any_priced_model_can_be_compared_and_ranked() {
    let (ok, t) = run(&fixtures(), &["whatif", "--all-models", "--top", "5"]);
    assert!(ok);
    has(&t, &["more. Use --top"]);
    let (ok, t) = run(&fixtures(), &["whatif", "--all-models", "--provider", "xai"]);
    assert!(ok, "{t}");
    let (ok, t) = run(&fixtures(), &["whatif", "--all-models", "--provider", "nobody"]);
    assert!(!ok);
    has(&t, &["Known:", "anthropic"]);
}
#[test]
fn unknown_models_are_refused_with_suggestions() {
    let (ok, t) = run(&fixtures(), &["whatif", "--model", "opus-5-5"]);
    assert!(!ok);
    has(&t, &["no price for model", "claude-opus-5-5"]);
}
#[test]
fn repeated_lines_and_resumed_history_count_once() {
    let first = claude_line("1", 1, "") + &claude_line("1", 1000, "");
    let h = home("dupes", ".claude/projects/p/a.jsonl", &first);
    add(&h, ".claude/projects/p/b.jsonl", &(claude_line("1", 1000, "") + &claude_line("2", 1000, "")));
    let (_, t) = run(&h, &["sessions"]);
    // Two requests at $0.50 + $0.02 each.
    has(&t, &["2 session(s), $1.040"]);
}
#[test]
fn subagents_are_separate_sessions() {
    let h = home("side", ".claude/projects/p/a.jsonl", &(claude_line("1", 1, "") + &claude_line("2", 1, r#","isSidechain":true,"agentId":"x""#)));
    has(&run(&h, &["sessions"]).1, &["2 session(s)", "a:x"]);
}
#[test]
fn problems_are_reported_not_hidden() {
    let h = home("bad", ".claude/projects/p/a.jsonl", &(claude_line("1", 1, "") + "{broken\n"));
    add(&h, ".claude/projects/p/b.jsonl", &claude_line("2", 1, "").replace("claude-opus-5-5", "mystery-9"));
    add(
        &h,
        ".codex/sessions/f.jsonl",
        "{\"type\":\"session_meta\",\"payload\":{\"forked_from_id\":\"z\"}}\n",
    );
    let (ok, t) = run(&h, &["whatif"]);
    assert!(ok);
    has(&t, &["1 session(s), 1 request(s)", "no price for 'mystery-9'", "damaged line", "forked Codex session"]);
}
#[test]
fn other_tools_can_supply_a_file() {
    let h = home("generic", "log.jsonl", concat!(
        r#"{"session":"s","time":"2026-12-16T09:00:00Z","model":"gpt-6.1-sol","input":10000,"output":100,"prompt":1}"#, "\n",
        r#"{"session":"s","time":"2026-12-16T09:01:00Z","model":"gpt-6.1-sol","input":500,"cache_read":10000,"output":100,"prompt":2}"#, "\n"));
    let file = h.join("log.jsonl");
    let (ok, t) = run(&h, &["whatif", "--file", file.to_str().unwrap(), "--model", "claude-haiku-5-5"]);
    assert!(ok, "{t}");
    has(&t, &["1 session(s), 2 request(s)", "$0.024"]);
}
#[test]
fn prompts_too_big_for_a_model_are_flagged_and_listed_last() {
    let (_, t) = run(&fixtures(), &["whatif", "--agent", "claude", "--model", "gpt-4o-mini", "--model", "gpt-4", "--model", "claude-fable-5-2"]);
    has(&t, &["too large for it"]);
    assert!(t.find("gpt-4 ").unwrap() > t.find("claude-fable-5-2").unwrap());
}
#[test]
fn no_logs_and_bad_options_explain_themselves() {
    let h = home("empty", "x.txt", "");
    let (ok, t) = run(&h, &["whatif"]);
    assert!(!ok);
    has(&t, &["no usage logs found", "--file"]);
    for (args, why) in [(vec!["whatif", "--prompt", "2"], "needs --session"), (vec!["whatif", "--nope"], "unknown option"), (vec!["dance"], "unknown command")] {
        let (ok, t) = run(&fixtures(), &args);
        assert!(!ok);
        has(&t, &[why]);
    }
}
