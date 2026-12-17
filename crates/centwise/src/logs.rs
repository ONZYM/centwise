//! Reads agent logs. Keeps token counts, model names, times and folder names;
//! prompt and reply text is never stored.
use centwise_core::{Turn, Usage};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

/// (message ID, request ID) to position in the session.
type Index = HashMap<(String, String), usize>;

const MAX_LINE: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Session {
    pub agent: &'static str,
    pub id: String,
    pub project: String,
    pub turns: Vec<Turn>,
}

#[derive(Default, Debug)]
pub struct Skipped(pub BTreeMap<&'static str, usize>);
impl Skipped {
    fn add(&mut self, why: &'static str) {
        *self.0.entry(why).or_default() += 1;
    }
}

pub struct Roots {
    pub claude: Vec<PathBuf>,
    pub codex: Vec<PathBuf>,
    pub gemini: Vec<PathBuf>,
}

impl Roots {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default();
        let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let claude = match env("CLAUDE_CONFIG_DIR") {
            Some(d) => vec![d.join("projects")],
            None => vec![home.join(".claude/projects"), home.join(".config/claude/projects")],
        };
        let codex = env("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
        Roots {
            claude,
            codex: vec![codex.join("sessions"), codex.join("archived_sessions")],
            gemini: vec![home.join(".gemini/tmp")],
        }
    }
}

pub fn load(roots: &Roots, skipped: &mut Skipped) -> Vec<Session> {
    let mut out = claude(&roots.claude, skipped);
    out.extend(codex(&roots.codex, skipped));
    out.extend(gemini(&roots.gemini, skipped));
    out
}

// ---- Claude Code ----------------------------------------------------------

fn claude(roots: &[PathBuf], skipped: &mut Skipped) -> Vec<Session> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut out = Vec::new();
    for path in files(roots, &["jsonl"]) {
        let file_id = stem(&path);
        // Subagents have their own context, so each one is its own session.
        let mut sessions: BTreeMap<String, (Session, Index)> = BTreeMap::new();
        let mut prompt = 0u32;
        lines(&path, skipped, |v, skipped| {
            let kind = v["type"].as_str().unwrap_or("");
            if kind == "user" && is_prompt(v) {
                prompt += 1;
            }
            if kind != "assistant" || !v["message"]["usage"].is_object() {
                return;
            }
            let (msg, u) = (&v["message"], &v["message"]["usage"]);
            let model = msg["model"].as_str().unwrap_or("");
            if model.is_empty() || model == "<synthetic>" {
                return;
            }
            let Some(at_ms) = v["timestamp"].as_str().and_then(parse_time) else {
                return skipped.add("no timestamp");
            };
            let total_write = n(&u["cache_creation_input_tokens"]);
            let write_1h = n(&u["cache_creation"]["ephemeral_1h_input_tokens"]).min(total_write);
            let usage = Usage {
                fresh: n(&u["input_tokens"]),
                cache_read: n(&u["cache_read_input_tokens"]),
                write: total_write - write_1h,
                write_1h,
                output: n(&u["output_tokens"]),
            };
            if usage == Usage::default() {
                return;
            }
            if u["speed"].as_str() == Some("fast") {
                skipped.add("fast mode, priced at standard rates");
            }
            let side = v["isSidechain"].as_bool().unwrap_or(false);
            let id = if side { format!("{file_id}:{}", v["agentId"].as_str().unwrap_or("subagent")) } else { file_id.clone() };
            let (session, index) = sessions.entry(id.clone()).or_insert_with(|| {
                (Session { agent: "claude", id, project: folder(v["cwd"].as_str()), turns: Vec::new() }, HashMap::new())
            });
            let key = (msg["id"].as_str().unwrap_or("").to_string(), v["requestId"].as_str().unwrap_or("").to_string());
            let turn = Turn { at_ms, model: model.to_string(), prompt, usage };
            if key.0.is_empty() {
                session.turns.push(turn);
            } else if let Some(&i) = index.get(&key) {
                // The same response is written once per content block; the last has the final count.
                session.turns[i].usage = usage;
            } else if seen.insert(key.clone()) {
                index.insert(key, session.turns.len());
                session.turns.push(turn);
            } // else: history copied from a resumed session
        });
        out.extend(sessions.into_values().map(|(s, _)| s).filter(|s| !s.turns.is_empty()));
    }
    out
}

/// A message the user typed, as opposed to a tool result or injected note.
fn is_prompt(v: &Value) -> bool {
    if v["isMeta"].as_bool() == Some(true) || v["isSidechain"].as_bool() == Some(true) || v["isCompactSummary"].as_bool() == Some(true) {
        return false;
    }
    match &v["message"]["content"] {
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty() && a.iter().all(|b| b["type"] != "tool_result"),
        _ => false,
    }
}

// ---- Codex ----------------------------------------------------------------

fn codex(roots: &[PathBuf], skipped: &mut Skipped) -> Vec<Session> {
    let mut names = HashSet::new();
    let mut out = Vec::new();
    for path in files(roots, &["jsonl"]) {
        let id = stem(&path);
        if !names.insert(id.clone()) {
            continue; // the same session, archived
        }
        let mut s = Session { agent: "codex", id, project: String::new(), turns: Vec::new() };
        let (mut model, mut prompt, mut forked) = (String::new(), 0u32, false);
        let mut previous: Option<Counts> = None;
        lines(&path, skipped, |v, skipped| {
            let p = &v["payload"];
            match (v["type"].as_str().unwrap_or(""), p["type"].as_str().unwrap_or("")) {
                ("session_meta", _) => {
                    forked |= p["forked_from_id"].is_string();
                    if s.project.is_empty() {
                        s.project = folder(p["cwd"].as_str());
                    }
                }
                ("turn_context", _) => {
                    if let Some(m) = p["model"].as_str() {
                        model = m.to_string();
                    }
                }
                ("event_msg", "user_message") => prompt += 1,
                ("event_msg", "token_count") if p["info"].is_object() => {
                    let total = Counts::read(&p["info"]["total_token_usage"]);
                    if total.is_some() && total == previous {
                        return; // the same totals repeated
                    }
                    let last = Counts::read(&p["info"]["last_token_usage"]);
                    let c = match (last, total, previous) {
                        (Some(l), _, _) => l,
                        (None, Some(t), Some(prev)) if t.input >= prev.input => t.minus(prev),
                        (None, Some(t), _) => t, // first entry, or the counter restarted
                        _ => return skipped.add("unreadable token count"),
                    };
                    if total.is_some() {
                        previous = total;
                    }
                    if c.input + c.output == 0 {
                        return;
                    }
                    if model.is_empty() {
                        return skipped.add("no model name");
                    }
                    let Some(at_ms) = v["timestamp"].as_str().and_then(parse_time) else {
                        return skipped.add("no timestamp");
                    };
                    let cached = c.cached.min(c.input);
                    let write = c.write.min(c.input - cached);
                    let usage = Usage { fresh: c.input - cached - write, cache_read: cached, write, write_1h: 0, output: c.output };
                    s.turns.push(Turn { at_ms, model: model.clone(), prompt, usage });
                }
                _ => {}
            }
        });
        if forked {
            // A fork repeats its parent's history, which would be counted twice.
            skipped.add("forked Codex session");
        } else if !s.turns.is_empty() {
            out.push(s);
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
struct Counts {
    input: u64,
    cached: u64,
    write: u64,
    output: u64,
}
impl Counts {
    fn read(v: &Value) -> Option<Self> {
        v["input_tokens"].as_u64()?;
        Some(Counts { input: n(&v["input_tokens"]), cached: n(&v["cached_input_tokens"]), write: n(&v["cache_write_input_tokens"]), output: n(&v["output_tokens"]) })
    }
    fn minus(self, o: Self) -> Self {
        Counts {
            input: self.input - o.input,
            cached: self.cached.saturating_sub(o.cached),
            write: self.write.saturating_sub(o.write),
            output: self.output.saturating_sub(o.output),
        }
    }
}

// ---- Gemini CLI -----------------------------------------------------------

fn gemini(roots: &[PathBuf], skipped: &mut Skipped) -> Vec<Session> {
    let mut out = Vec::new();
    for path in files(roots, &["json", "jsonl"]) {
        if path.parent().and_then(Path::file_name).is_none_or(|d| d != "chats") {
            continue;
        }
        let project = path.parent().and_then(Path::parent).map(|p| folder(p.to_str())).unwrap_or_default();
        let mut s = Session { agent: "gemini", id: stem(&path), project, turns: Vec::new() };
        let mut index: HashMap<String, usize> = HashMap::new();
        let (mut prompt, mut users, mut model) = (0u32, HashSet::new(), String::new());
        let mut message = |m: &Value, skipped: &mut Skipped| {
            let id = m["id"].as_str().unwrap_or("").to_string();
            match m["type"].as_str() {
                Some("user") if id.is_empty() || users.insert(id.clone()) => prompt += 1,
                Some("gemini") => {
                    if let Some(name) = m["model"].as_str() {
                        model = name.to_string();
                    }
                    let t = &m["tokens"];
                    if !t.is_object() {
                        return;
                    }
                    let (input, cached, output) = (n(&t["input"]), n(&t["cached"]), n(&t["output"]) + n(&t["thoughts"]));
                    let tool = n(&t["tool"]);
                    if input + cached + output == 0 {
                        return;
                    }
                    if model.is_empty() {
                        return skipped.add("no model name");
                    }
                    let Some(at_ms) = m["timestamp"].as_str().and_then(parse_time) else {
                        return skipped.add("no timestamp");
                    };
                    // "input" normally includes cached tokens. If the total only adds
                    // up with "cached" on top, this log counted them separately.
                    let separate = cached > 0 && (cached > input || t["total"].as_u64() == Some(input + cached + output + tool));
                    let fresh = if separate { input } else { input - cached } + tool;
                    let turn = Turn { at_ms, model: model.clone(), prompt, usage: Usage { fresh, cache_read: cached, output, ..Default::default() } };
                    match index.get(&id) {
                        Some(&i) if !id.is_empty() => s.turns[i] = turn, // later copy replaces earlier
                        _ => {
                            index.insert(id, s.turns.len());
                            s.turns.push(turn);
                        }
                    }
                }
                _ => {}
            }
        };
        if path.extension().is_some_and(|e| e == "json") {
            let doc = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            match doc {
                Some(d) => d["messages"].as_array().into_iter().flatten().for_each(|m| message(m, skipped)),
                None => skipped.add("unreadable file"),
            }
        } else {
            lines(&path, skipped, |v, skipped| message(v, skipped));
        }
        if !s.turns.is_empty() {
            out.push(s);
        }
    }
    out
}

// ---- Any other tool -------------------------------------------------------

/// One JSON object per request: session, time, model, input, cache_read,
/// cache_write, output, and optionally prompt. `input` excludes cached tokens.
pub fn generic(path: &Path, skipped: &mut Skipped) -> Result<Vec<Session>, String> {
    File::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut sessions: BTreeMap<String, Session> = BTreeMap::new();
    lines(path, skipped, |v, skipped| {
        let time = v["time"].as_i64().or_else(|| v["time"].as_str().and_then(parse_time));
        let (Some(at_ms), Some(model), Some(_)) = (time, v["model"].as_str(), v["input"].as_u64()) else {
            return skipped.add("missing time, model or input");
        };
        let id = v["session"].as_str().unwrap_or("default").to_string();
        let usage = Usage { fresh: n(&v["input"]), cache_read: n(&v["cache_read"]), write: n(&v["cache_write"]), write_1h: 0, output: n(&v["output"]) };
        sessions
            .entry(id.clone())
            .or_insert_with(|| Session { agent: "file", id, project: String::new(), turns: Vec::new() })
            .turns
            .push(Turn { at_ms, model: model.to_string(), prompt: n(&v["prompt"]) as u32, usage });
    });
    Ok(sessions.into_values().collect())
}

// ---- Helpers --------------------------------------------------------------

fn n(v: &Value) -> u64 {
    v.as_u64().or_else(|| v.as_f64().filter(|f| *f > 0.0).map(|f| f as u64)).unwrap_or(0)
}
fn stem(p: &Path) -> String {
    p.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}
fn folder(path: Option<&str>) -> String {
    path.unwrap_or("").rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or("").to_string()
}

fn files(roots: &[PathBuf], extensions: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut todo: Vec<PathBuf> = roots.to_vec();
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => todo.push(e.path()), // symlinks are not followed
                Ok(t) if t.is_file() && e.path().extension().is_some_and(|x| extensions.iter().any(|y| x == *y)) => found.push(e.path()),
                _ => {}
            }
        }
    }
    found.sort();
    found
}

fn lines(path: &Path, skipped: &mut Skipped, mut each: impl FnMut(&Value, &mut Skipped)) {
    let Ok(file) = File::open(path) else { return skipped.add("unreadable file") };
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.by_ref().take(MAX_LINE).read_until(b'\n', &mut buf) {
            Ok(0) => return,
            Err(_) => return skipped.add("unreadable file"),
            Ok(_) => {}
        }
        if buf.len() as u64 == MAX_LINE && buf.last() != Some(&b'\n') {
            return skipped.add("file with an oversized line");
        }
        if buf.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<Value>(&buf) {
            Ok(v) => each(&v, skipped),
            Err(_) => skipped.add("damaged line"),
        }
    }
}

/// RFC 3339 to Unix milliseconds.
pub fn parse_time(s: &str) -> Option<i64> {
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, sec) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut rest = s.get(19..)?;
    let mut ms = 0;
    if let Some(f) = rest.strip_prefix('.') {
        let digits = f.len() - f.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        ms = format!("{:0<3}", &f[..digits.min(3)]).parse().ok()?;
        rest = &f[digits..];
    }
    let offset = match rest.as_bytes().first()? {
        b'Z' | b'z' => 0,
        sign @ (b'+' | b'-') => {
            let m = rest.get(1..3)?.parse::<i64>().ok()? * 60 + rest.get(4..6)?.parse::<i64>().ok()?;
            if *sign == b'+' { m } else { -m }
        }
        _ => return None,
    };
    // Days since 1970-01-01 (Howard Hinnant's civil calendar algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(((days * 24 + h) * 60 + mi - offset) * 60_000 + sec * 1000 + ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-12-17T14:54:00.5+01:00"), Some(1_797_515_640_500));
        assert_eq!(parse_time("2024-02-29T00:00:00.123456Z"), Some(1_709_164_800_123));
        assert_eq!(parse_time("yesterday"), None);
    }
}
