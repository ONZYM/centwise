mod logs;
mod prices;

use centwise_core::{actual, replay, Outcome, Price, Reuse};
use logs::{Roots, Session, Skipped};
use prices::{Catalogue, Entry};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::process::ExitCode;

const HELP: &str = "\
centwise - what would your coding agent sessions have cost on another model?

USAGE
  centwise whatif [--model NAME]...   Replay whole sessions on other models
  centwise check --model NAME         Test handing over one prompt at a time
  centwise sessions                   List the sessions found, most expensive first
  centwise models [TEXT]              Search the price list

WHATIF
  --model NAME      Any model in the price list. Repeat to compare several.
                    Leave out for a short list from the main providers.
  --all-models      Rank every priced model that supports tools
  --provider NAME   With --all-models: one provider, such as openai or gemini
  --top N           With --all-models: rows to show (default 25)
  --prompt N        Hand over only prompt N. Needs --session.

FILTERS
  --agent NAME      claude, codex, gemini or file
  --session TEXT    Session ID, or the start of it
  --project TEXT    Project folder name
  --days N          Sessions active in the last N days

DATA
  --file PATH       Read requests from a JSONL file instead (see README)
  --prices PATH     Use another LiteLLM-format price list

Reads logs from Claude Code, Codex and Gemini CLI. Sends nothing anywhere.";

const LINEUP: &[&str] = &[
    "claude-fable-5-2", "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5",
    "gpt-6.3-astra", "gpt-6.1-sol", "gpt-6.1-terra", "gpt-6-luna",
    "gemini-3.1-pro-preview", "gemini-3.8-flash", "gemini-3.5-flash-lite",
];
const CAVEAT: &str = "Cost only. Assumes the same token counts; another model may use more or fail the task.";

#[derive(Default)]
struct Args {
    command: String,
    text: String,
    models: Vec<String>,
    all: bool,
    provider: Option<String>,
    top: Option<usize>,
    prompt: Option<u32>,
    agent: Option<String>,
    session: Option<String>,
    project: Option<String>,
    days: Option<i64>,
    file: Option<String>,
    prices: Option<String>,
}

fn parse_args(argv: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = argv;
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg} needs a value"));
        fn num<T: std::str::FromStr>(s: String, name: &str) -> Result<T, String> {
            s.parse().map_err(|_| format!("{name} needs a whole number, not '{s}'"))
        }
        match arg.as_str() {
            "-h" | "--help" | "help" => a.command = "help".into(),
            "-V" | "--version" => a.command = "version".into(),
            "--model" => a.models.push(value()?),
            "--all-models" => a.all = true,
            "--provider" => a.provider = Some(value()?),
            "--top" => a.top = Some(num(value()?, "--top")?),
            "--prompt" => a.prompt = Some(num(value()?, "--prompt")?),
            "--agent" => a.agent = Some(value()?),
            "--session" => a.session = Some(value()?),
            "--project" => a.project = Some(value()?),
            "--days" => a.days = Some(num(value()?, "--days")?),
            "--file" => a.file = Some(value()?),
            "--prices" => a.prices = Some(value()?),
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            s if a.command.is_empty() => a.command = s.into(),
            s if a.command == "models" && a.text.is_empty() => a.text = s.into(),
            s => return Err(format!("unexpected '{s}'")),
        }
    }
    if a.provider.is_some() && !a.all {
        return Err("--provider needs --all-models".into());
    }
    if a.prompt.is_some() && a.session.is_none() {
        return Err("--prompt needs --session, because prompt numbers restart in each session".into());
    }
    Ok(a)
}

fn main() -> ExitCode {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    // Opened by double-click: show the main report instead of the help, and keep
    // the window open, because it closes as soon as the program ends.
    let double_clicked = argv.is_empty() && own_console_window();
    if double_clicked {
        argv.push("whatif".into());
    }
    let code = match parse_args(argv.into_iter()).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("centwise: {e}");
            ExitCode::FAILURE
        }
    };
    if double_clicked {
        println!("\nFor more, open a terminal and run: centwise help\nPress Enter to close this window.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    code
}

/// True when Windows opened a console window just for this program, as it does
/// on a double-click, rather than it being run from a terminal.
#[cfg(windows)]
fn own_console_window() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
    }
    let mut ids = [0u32; 2];
    // SAFETY: the buffer holds `count` entries.
    unsafe { GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) == 1 }
}
#[cfg(not(windows))]
fn own_console_window() -> bool {
    false
}

fn run(a: Args) -> Result<(), String> {
    match a.command.as_str() {
        "" | "help" => return out(HELP),
        "version" => return out(concat!("centwise ", env!("CARGO_PKG_VERSION"))),
        "whatif" | "check" | "sessions" | "models" => {}
        c => return Err(format!("unknown command '{c}'. Try: centwise help")),
    }
    let cat = match &a.prices {
        Some(p) => Catalogue::parse(&std::fs::read_to_string(p).map_err(|e| format!("cannot read {p}: {e}"))?)?,
        None => Catalogue::bundled(),
    };
    if a.command == "models" {
        return models(&a, &cat);
    }
    let data = Data::load(&a, &cat)?;
    match a.command.as_str() {
        "whatif" => whatif(&a, &cat, &data),
        "check" => check(&a, &cat, &data),
        _ => sessions(&data),
    }
}

/// Sessions whose every request has a known price, with model names already
/// translated to price-list names.
struct Data {
    sessions: Vec<Session>,
    prices: HashMap<String, Price>,
    actual: Vec<u128>,
    notes: Vec<String>,
    price_source: String,
}

impl Data {
    fn load(a: &Args, cat: &Catalogue) -> Result<Self, String> {
        let mut skipped = Skipped::default();
        let mut all = match &a.file {
            Some(f) => logs::generic(f.as_ref(), &mut skipped)?,
            None => logs::load(&Roots::from_env(), &mut skipped),
        };
        if all.is_empty() {
            return Err("no usage logs found. Looked for Claude Code (~/.claude/projects), Codex (~/.codex/sessions) and Gemini CLI (~/.gemini/tmp). For another tool, use --file.".into());
        }
        if let Some(d) = a.days {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_millis() as i64);
            all.retain(|s| s.turns.iter().any(|t| t.at_ms >= now - d.saturating_mul(86_400_000)));
        }
        all.retain(|s| {
            a.agent.as_ref().is_none_or(|x| s.agent == x)
                && a.session.as_ref().is_none_or(|x| s.id.starts_with(x.as_str()))
                && a.project.as_ref().is_none_or(|x| s.project.to_lowercase().contains(&x.to_lowercase()))
        });
        if all.is_empty() {
            return Err("no session matches those filters".into());
        }
        let mut prices = HashMap::new();
        let mut unpriced: BTreeMap<String, usize> = BTreeMap::new();
        all.retain_mut(|s| {
            s.turns.sort_by_key(|t| t.at_ms);
            let unknown: HashSet<_> = s.turns.iter().filter(|t| cat.find(&t.model).is_none()).map(|t| t.model.clone()).collect();
            for m in &unknown {
                *unpriced.entry(m.clone()).or_default() += 1;
            }
            for t in &mut s.turns {
                if let Some(k) = cat.find(&t.model) {
                    prices.entry(k.to_string()).or_insert_with(|| cat.entries[k].price.clone());
                    t.model = k.to_string();
                }
            }
            unknown.is_empty()
        });
        let mut notes: Vec<String> = unpriced.iter().map(|(m, n)| format!("{n} session(s) left out: no price for '{m}'")).collect();
        notes.extend(skipped.0.iter().map(|(why, n)| format!("{n} record(s): {why}")));
        if all.is_empty() {
            return Err(format!("no session could be priced.\n  {}", notes.join("\n  ")));
        }
        let actual = all.iter().map(|s| actual(&s.turns, &prices).expect("priced above")).collect();
        let price_source = a.prices.clone().unwrap_or(format!("bundled list, {}", prices::BUNDLED_DATE.trim()));
        Ok(Data { sessions: all, prices, actual, notes, price_source })
    }
    fn total(&self) -> u128 {
        self.actual.iter().sum()
    }
    fn footer(&self) -> String {
        let mut s = format!("\n{CAVEAT}\nAPI list prices ({}), not your bill.", self.price_source);
        for n in &self.notes {
            s += &format!("\nNote: {n}");
        }
        s
    }
}

struct Row {
    name: String,
    low: u128,
    high: u128,
    too_large: usize,
}

/// Whole sessions on `name`, or only one prompt of them.
fn simulate(data: &Data, name: &str, price: &Price, prompt: Option<u32>) -> Row {
    let mut prices = data.prices.clone();
    prices.insert(name.to_string(), price.clone());
    let mut row = Row { name: name.into(), low: 0, high: 0, too_large: 0 };
    for s in &data.sessions {
        let go = |r| -> Outcome {
            replay(&s.turns, &prices, r, |_, t| if prompt.is_none_or(|p| p == t.prompt) { name } else { &t.model }).expect("all models priced")
        };
        let (low, high) = (go(Reuse::Assumed), go(Reuse::Confirmed));
        row.low += low.pico;
        row.high += high.pico;
        row.too_large += high.too_large;
    }
    row
}

fn resolve<'a>(cat: &'a Catalogue, name: &str) -> Result<(&'a str, &'a Entry), String> {
    match cat.find(name) {
        Some(k) => Ok((k, &cat.entries[k])),
        None => {
            let s = cat.suggest(name);
            let hint = if s.is_empty() { "Search with: centwise models TEXT".into() } else { format!("Did you mean: {}", s.join(", ")) };
            Err(format!("no price for model '{name}'. {hint}"))
        }
    }
}

fn whatif(a: &Args, cat: &Catalogue, data: &Data) -> Result<(), String> {
    let picks: Vec<(&str, &Entry)> = if a.all {
        everything(cat, a.provider.as_deref())?
    } else if a.models.is_empty() {
        LINEUP.iter().filter_map(|m| resolve(cat, m).ok()).collect()
    } else {
        a.models.iter().map(|m| resolve(cat, m)).collect::<Result<_, _>>()?
    };
    if let Some(p) = a.prompt {
        if !data.sessions.iter().any(|s| s.turns.iter().any(|t| t.prompt == p)) {
            return Err(format!("no requests found for prompt {p}"));
        }
    }
    let mut rows: Vec<Row> = picks.iter().map(|(k, e)| simulate(data, k, &e.price, a.prompt)).collect();
    rows.sort_by_key(|r| (r.too_large > 0, r.high, r.name.clone()));
    if a.all {
        let mut seen = HashSet::new();
        rows.retain(|r| seen.insert(r.name.rsplit('/').next().unwrap_or(&r.name).to_lowercase()));
    }
    let shown = if a.all { a.top.unwrap_or(25) } else { rows.len() };
    let hidden = rows.len().saturating_sub(shown);
    rows.truncate(shown);

    let total = data.total();
    let requests: usize = data.sessions.iter().map(|s| s.turns.len()).sum();
    let mut s = format!("{} session(s), {} request(s)\nActual API-equivalent cost: {}\n\n", data.sessions.len(), requests, usd(total));
    s += &match a.prompt {
        Some(p) => format!("If only prompt {p} had gone to:\n"),
        None => "If every request had gone to:\n".into(),
    };
    let w = rows.iter().map(|r| r.name.len()).max().unwrap_or(0).max(5);
    s += &format!("  {:w$}  {:>19}  {:>19}\n", "MODEL", "COST", "CHANGE");
    for r in &rows {
        let note = if r.too_large > 0 { format!("  {} request(s) too large for it", r.too_large) } else { verdict(r, total).into() };
        s += &format!("  {:w$}  {:>19}  {:>19}{note}\n", r.name, range(usd(r.low), usd(r.high)), range(pct(r.low, total), pct(r.high, total)));
    }
    if hidden > 0 {
        s += &format!("  ... {hidden} more. Use --top to see them.\n");
    }
    s += &data.footer();
    out(&s)
}

fn verdict(r: &Row, actual: u128) -> &'static str {
    if r.low < actual && r.high > actual { "  unclear from these logs" } else { "" }
}

/// First-party and open-model listings, without cloud resale copies.
fn everything<'a>(cat: &'a Catalogue, provider: Option<&str>) -> Result<Vec<(&'a str, &'a Entry)>, String> {
    const RESALE: &[&str] = &["bedrock", "azure", "vertex", "github_copilot", "sagemaker", "databricks", "snowflake"];
    let v: Vec<_> = cat
        .entries
        .iter()
        .filter(|(_, e)| e.tools && e.price.base.input > 0 && e.price.base.output > 0)
        .filter(|(_, e)| match provider {
            Some(p) => e.provider == p,
            None => !RESALE.iter().any(|r| e.provider.starts_with(r)),
        })
        .map(|(k, e)| (k.as_str(), e))
        .collect();
    if v.is_empty() {
        let known: std::collections::BTreeSet<_> = cat.entries.values().map(|e| e.provider.as_str()).collect();
        return Err(format!("no models for that provider. Known: {}", known.into_iter().collect::<Vec<_>>().join(", ")));
    }
    Ok(v)
}

/// For every prompt: does the simple estimate (same tokens, other price)
/// agree with a replay that rebuilds the cache?
fn check(a: &Args, cat: &Catalogue, data: &Data) -> Result<(), String> {
    let [name] = a.models.as_slice() else { return Err("check needs exactly one --model".into()) };
    let (name, e) = resolve(cat, name)?;
    let mut prices = data.prices.clone();
    prices.insert(name.into(), e.price.clone());

    let (mut prompts, mut simple_saves, mut confirmed, mut unclear, mut wrong) = (0, 0, 0, 0, 0);
    let mut worst: Vec<(i128, i128, &Session, u32)> = Vec::new();
    for (s, &actual) in data.sessions.iter().zip(&data.actual) {
        let mut by_prompt: BTreeMap<u32, (i128, bool)> = BTreeMap::new();
        for t in &s.turns {
            let entry = by_prompt.entry(t.prompt).or_insert((0, true));
            entry.0 += t.usage.cost_pico(&e.price) as i128 - t.usage.cost_pico(&prices[&t.model]) as i128;
            entry.1 &= t.model == name;
        }
        for (p, (simple, already)) in by_prompt {
            if already {
                continue;
            }
            prompts += 1;
            if simple >= 0 {
                continue;
            }
            simple_saves += 1;
            let go = |r| replay(&s.turns, &prices, r, |_, t| if t.prompt == p { name } else { &t.model }).expect("priced").pico as i128 - actual as i128;
            let (low, high) = (go(Reuse::Assumed), go(Reuse::Confirmed));
            if high < 0 {
                confirmed += 1;
            } else if low > 0 {
                wrong += 1;
                worst.push((low, simple, s, p));
            } else {
                unclear += 1;
            }
        }
    }
    let mut s = format!("Handing single prompts to {name}\n\n{prompts} prompt(s) checked in {} session(s)\n", data.sessions.len());
    s += &format!("{simple_saves} look cheaper if you only compare prices. With the cache rebuild included:\n");
    s += &format!("  {confirmed:>6}  still cheaper\n  {wrong:>6}  actually cost MORE\n  {unclear:>6}  unclear from these logs\n");
    if !worst.is_empty() {
        worst.sort_by_key(|w| std::cmp::Reverse(w.0));
        s += "\nLargest surprises:\n  SESSION     PROMPT  PRICES ONLY  WITH CACHE, AT LEAST\n";
        for (low, simple, sess, p) in worst.iter().take(5) {
            let id: String = sess.id.chars().take(10).collect();
            s += &format!("  {id:10}  {p:>6}  {:>11}  {:>20}\n", signed(*simple), signed(*low));
        }
    }
    s += &data.footer();
    out(&s)
}

fn sessions(data: &Data) -> Result<(), String> {
    let mut v: Vec<_> = data.sessions.iter().zip(&data.actual).collect();
    v.sort_by_key(|(_, c)| std::cmp::Reverse(**c));
    let mut s = format!("{} session(s), {} API-equivalent\n\n  {:>9}  {:>8}  {:7}  {:20}  SESSION\n", v.len(), usd(data.total()), "COST", "REQUESTS", "AGENT", "PROJECT");
    for (x, c) in v.iter().take(30) {
        let project: String = x.project.chars().take(20).collect();
        s += &format!("  {:>9}  {:>8}  {:7}  {project:20}  {}\n", usd(**c), x.turns.len(), x.agent, x.id);
    }
    if v.len() > 30 {
        s += &format!("  ... {} more\n", v.len() - 30);
    }
    for n in &data.notes {
        s += &format!("\nNote: {n}");
    }
    out(&s)
}

fn models(a: &Args, cat: &Catalogue) -> Result<(), String> {
    let q = a.text.to_lowercase();
    let hits: Vec<_> = cat.entries.iter().filter(|(k, _)| k.to_lowercase().contains(&q)).collect();
    if hits.is_empty() {
        return Err(format!("no model name contains '{}'", a.text));
    }
    let max = a.top.unwrap_or(40);
    let mut s = format!("{} of {} models. Dollars per million tokens.\n\n  {:48} {:>8} {:>8} {:>10} {:>11}\n", hits.len(), cat.entries.len(), "MODEL", "INPUT", "OUTPUT", "CACHE READ", "CACHE WRITE");
    let d = |r: u64| format!("{}", r as f64 / 1e6);
    for (k, e) in hits.iter().take(max) {
        let b = e.price.base;
        let long = if e.price.tiers.is_empty() { "" } else { "  higher for long prompts" };
        s += &format!("  {k:48} {:>8} {:>8} {:>10} {:>11}{long}\n", d(b.input), d(b.output), d(b.cache_read), d(b.write));
    }
    if hits.len() > max {
        s += &format!("  ... {} more. Add text to narrow the search.\n", hits.len() - max);
    }
    out(&s)
}

fn usd(pico: u128) -> String {
    let d = pico as f64 / 1e12;
    if d > 0.0 && d < 0.01 { format!("${d:.4}") } else if d < 10.0 { format!("${d:.3}") } else { format!("${d:.2}") }
}
fn signed(pico: i128) -> String {
    format!("{}{}", if pico < 0 { "-" } else { "+" }, usd(pico.unsigned_abs()))
}
fn pct(x: u128, actual: u128) -> String {
    if actual == 0 { return "n/a".into() }
    let p = 100.0 * (x as f64 - actual as f64) / actual as f64;
    format!("{:+.1}%", if p.abs() < 0.05 { 0.0 } else { p })
}
fn range(a: String, b: String) -> String {
    if a == b { a } else { format!("{a} to {b}") }
}

/// Printing to a closed pipe (`| head`) is not an error.
fn out(s: &str) -> Result<(), String> {
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{}", s.trim_end());
    Ok(())
}
