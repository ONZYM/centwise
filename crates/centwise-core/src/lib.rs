//! Cache-aware cost replay. Pure arithmetic: no files, no network.
use std::collections::HashMap;

/// Microdollars per 1M tokens, so tokens * rate = picodollars.
/// Totals stay exact; rounding happens only when a number is displayed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rates {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    /// Equal to `input` when the provider has no write surcharge.
    pub write: u64,
    /// One-hour write. Only Anthropic models use it here.
    pub write_1h: u64,
}

/// How long a cached prefix survives after its last use.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CacheLife {
    /// 5 minutes, or 1 hour if the session wrote one-hour caches.
    Anthropic,
    /// A lifetime the provider documents.
    Fixed(i64),
    /// No documented lifetime: (pessimistic, optimistic), in milliseconds.
    Unknown(i64, i64),
}

#[derive(Clone, Debug)]
pub struct Price {
    pub base: Rates,
    /// (threshold, rates): once a prompt exceeds the threshold, the whole
    /// request is billed at these rates. Sorted by threshold.
    pub tiers: Vec<(u64, Rates)>,
    pub max_input: Option<u64>,
    pub life: CacheLife,
}

impl Price {
    pub fn flat(base: Rates, life: CacheLife) -> Self {
        Price { base, tiers: Vec::new(), max_input: None, life }
    }
    pub fn rates(&self, prompt_tokens: u64) -> &Rates {
        self.tiers.iter().rev().find(|(t, _)| prompt_tokens > *t).map_or(&self.base, |(_, r)| r)
    }
}

/// One request, as reported by the provider. No prompt text.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Usage {
    pub fresh: u64,
    pub cache_read: u64,
    pub write: u64,
    pub write_1h: u64,
    /// Includes reasoning tokens.
    pub output: u64,
}

impl Usage {
    pub fn total_input(&self) -> u64 {
        self.fresh + self.cache_read + self.write + self.write_1h
    }
    pub fn cost_pico(&self, p: &Price) -> u128 {
        let r = p.rates(self.total_input());
        let x = |t: u64, r: u64| t as u128 * r as u128;
        x(self.fresh, r.input)
            + x(self.cache_read, r.cache_read)
            + x(self.write, r.write)
            + x(self.write_1h, r.write_1h)
            + x(self.output, r.output)
    }
}

#[derive(Clone, Debug)]
pub struct Turn {
    pub at_ms: i64,
    pub model: String,
    /// Which user prompt this request belongs to.
    pub prompt: u32,
    pub usage: Usage,
}

/// `Confirmed`: reuse only the prefix the log proves was unchanged (high cost).
/// `Assumed`: reuse everything this model saw last time (low cost).
#[derive(Clone, Copy, PartialEq)]
pub enum Reuse {
    Confirmed,
    Assumed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Outcome {
    pub pico: u128,
    /// Requests whose prompt is larger than the chosen model accepts.
    pub too_large: usize,
}

struct Warm {
    tokens: u64,
    at_ms: i64,
    turn: usize,
}

/// What the session cost. None if any model has no price.
pub fn actual(turns: &[Turn], prices: &HashMap<String, Price>) -> Option<u128> {
    turns.iter().map(|t| Some(t.usage.cost_pico(prices.get(&t.model)?))).sum()
}

/// What one session would have cost if `pick` had chosen each model.
/// Returns None if a price is missing: never guess a price.
pub fn replay<'a>(
    turns: &'a [Turn],
    prices: &HashMap<String, Price>,
    reuse: Reuse,
    pick: impl Fn(usize, &'a Turn) -> &'a str,
) -> Option<Outcome> {
    // Providers with automatic caching log no writes, so any uncached token
    // may be cached for the next request. Otherwise "fresh" was never cached.
    let implicit = turns.iter().all(|t| t.usage.write + t.usage.write_1h == 0);
    let one_hour = turns.iter().any(|t| t.usage.write_1h > 0);
    let cacheable = |u: &Usage| if implicit { u.total_input() } else { u.total_input() - u.fresh };

    let mut warm: HashMap<&str, Warm> = HashMap::new();
    let mut last_actual: HashMap<&str, usize> = HashMap::new();
    let mut out = Outcome::default();

    for (i, t) in turns.iter().enumerate() {
        let m = pick(i, t);
        let price = prices.get(m)?;
        let u = &t.usage;
        let state = warm.get(m);

        // Same model, same cache history as reality: use the logged usage as is.
        let unchanged =
            m == t.model && state.map(|w| w.turn) == last_actual.get(m).copied();

        let sim = if unchanged {
            *u
        } else {
            let ttl = match (price.life, reuse) {
                (CacheLife::Anthropic, _) => if one_hour { 3_600_000 } else { 300_000 },
                (CacheLife::Fixed(ms), _) => ms,
                (CacheLife::Unknown(low, _), Reuse::Confirmed) => low,
                (CacheLife::Unknown(_, high), Reuse::Assumed) => high,
            };
            let body = cacheable(u);
            let hit = match state {
                Some(w) if t.at_ms - w.at_ms <= ttl => match reuse {
                    Reuse::Confirmed => w.tokens.min(u.cache_read),
                    Reuse::Assumed => w.tokens.min(body),
                },
                _ => 0,
            };
            let long = one_hour && price.life == CacheLife::Anthropic;
            Usage {
                fresh: u.total_input() - body,
                cache_read: hit,
                write: if long { 0 } else { body - hit },
                write_1h: if long { body - hit } else { 0 },
                output: u.output,
            }
        };

        out.pico += sim.cost_pico(price);
        if price.max_input.is_some_and(|max| u.total_input() > max) {
            out.too_large += 1;
        }
        warm.insert(m, Warm { tokens: cacheable(u), at_ms: t.at_ms, turn: i });
        last_actual.insert(&t.model, i);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rates(input: u64, output: u64, read: u64, write: u64) -> Rates {
        Rates { input, output, cache_read: read, write, write_1h: input * 2 }
    }
    fn prices() -> HashMap<String, Price> {
        let a = CacheLife::Anthropic;
        let mut tiered = Price::flat(rates(1_000_000, 5_000_000, 100_000, 1_000_000), CacheLife::Unknown(300_000, 3_600_000));
        tiered.tiers = vec![(40_000, rates(2_000_000, 10_000_000, 200_000, 2_000_000))];
        tiered.max_input = Some(60_000);
        HashMap::from([
            ("large".into(), Price::flat(rates(3_000_000, 15_000_000, 300_000, 3_750_000), a)),
            ("small".into(), Price::flat(rates(1_000_000, 5_000_000, 100_000, 1_250_000), a)),
            ("tiered".into(), tiered),
        ])
    }
    /// 30 calls, 20k tokens growing by 1.5k, 400 output, one model.
    fn session(gap_ms: i64) -> Vec<Turn> {
        (0..30u64)
            .map(|i| {
                let total = 20_000 + 1_500 * i;
                let read = if i == 0 || gap_ms > 300_000 { 0 } else { total - 1_500 };
                Turn {
                    at_ms: i as i64 * gap_ms,
                    model: "large".into(),
                    prompt: i as u32 + 1,
                    usage: Usage { cache_read: read, write: total - read, output: 400, ..Default::default() },
                }
            })
            .collect()
    }
    /// The same session as an automatic-caching provider would log it.
    fn implicit(gap_ms: i64) -> Vec<Turn> {
        let mut s = session(gap_ms);
        for t in &mut s {
            t.usage.fresh = t.usage.write;
            t.usage.write = 0;
        }
        s
    }
    fn run(s: &[Turn], r: Reuse, f: fn(usize) -> &'static str) -> u128 {
        let names: Vec<&'static str> = (0..s.len()).map(f).collect();
        replay(s, &prices(), r, |i, _| names[i]).unwrap().pico
    }
    const BOTH: [Reuse; 2] = [Reuse::Confirmed, Reuse::Assumed];

    #[test]
    fn replaying_reality_costs_exactly_reality() {
        for make in [session, implicit] {
            for gap in [20_000, 600_000] {
                let mut s = make(gap);
                s[0].usage.cache_read = 5_000; // warm start from an earlier session
                s[7].model = "small".into();
                s[9].model = "tiered".into();
                for r in BOTH {
                    let got = replay(&s, &prices(), r, |_, t| &t.model).unwrap().pico;
                    assert_eq!(Some(got), actual(&s, &prices()));
                }
            }
        }
    }
    #[test]
    fn no_routing_means_zero_savings() {
        let s = session(20_000);
        assert_eq!(Some(run(&s, Reuse::Confirmed, |_| "large")), actual(&s, &prices()));
    }
    #[test]
    fn low_bound_never_exceeds_high_bound() {
        for make in [session, implicit] {
            let mut s = make(400_000);
            for t in s.iter_mut().step_by(3) {
                t.model = "small".into();
            }
            for f in [(|_| "large") as fn(usize) -> &'static str, |_| "tiered", |i| if i % 4 == 1 { "small" } else { "tiered" }] {
                assert!(run(&s, Reuse::Assumed, f) <= run(&s, Reuse::Confirmed, f));
            }
        }
    }
    #[test]
    fn one_detour_to_a_cheaper_model_can_cost_more() {
        let s = session(20_000);
        let detour = run(&s, Reuse::Confirmed, |i| if i == 20 { "small" } else { "large" });
        assert!(detour > actual(&s, &prices()).unwrap());
    }
    #[test]
    fn expired_cache_is_not_reused() {
        let s = session(600_000);
        let cold: u128 = s.iter()
            .map(|t| Usage { cache_read: 0, write: t.usage.total_input(), ..t.usage }.cost_pico(&prices()["small"]))
            .sum();
        assert_eq!(run(&s, Reuse::Assumed, |_| "small"), cold);
    }
    #[test]
    fn one_hour_writes_keep_the_cache_warm_longer() {
        let mut s = session(600_000);
        for t in &mut s {
            t.usage.write_1h = t.usage.write;
            t.usage.write = 0;
        }
        let cold: u128 = s.iter().map(|t| t.usage.cost_pico(&prices()["small"])).sum();
        assert!(run(&s, Reuse::Assumed, |_| "small") < cold);
    }
    #[test]
    fn automatic_caching_logs_still_warm_the_other_model() {
        let s = implicit(20_000);
        let cold: u128 = s.iter()
            .map(|t| Usage { fresh: t.usage.total_input(), output: 400, ..Default::default() }.cost_pico(&prices()["small"]))
            .sum();
        assert!(run(&s, Reuse::Confirmed, |_| "small") < cold / 2);
    }
    #[test]
    fn long_prompts_use_the_long_prompt_price_for_the_whole_request() {
        let p = &prices()["tiered"];
        let at = |fresh| Usage { fresh, ..Default::default() }.cost_pico(p);
        assert_eq!(at(40_000), 40_000 * 1_000_000);
        assert_eq!(at(40_001), 40_001 * 2_000_000);
    }
    #[test]
    fn prompts_over_the_context_limit_are_counted() {
        let s = session(20_000); // largest prompt: 63,500 tokens
        let r = replay(&s, &prices(), Reuse::Confirmed, |_, _| "tiered").unwrap();
        assert_eq!(r.too_large, 3);
    }
    #[test]
    fn unknown_price_is_an_error_not_a_guess() {
        assert_eq!(replay(&session(20_000), &prices(), Reuse::Confirmed, |_, _| "mystery"), None);
    }
    /// Prints the table in README.md.
    #[test]
    fn table() {
        let s = session(20_000);
        let base = actual(&s, &prices()).unwrap() as f64;
        type Pick = fn(usize) -> &'static str;
        let cases: [(&str, Pick); 5] = [
            ("all large", |_| "large"),
            ("call 21 small", |i| if i == 20 { "small" } else { "large" }),
            ("every 5th small", |i| if i % 5 == 4 { "small" } else { "large" }),
            ("alternate", |i| if i % 2 == 1 { "small" } else { "large" }),
            ("all small", |_| "small"),
        ];
        for (name, f) in cases {
            let c = run(&s, Reuse::Confirmed, f) as f64;
            println!("{name:16} ${:.3}  {:+.1}%", c / 1e12, 100.0 * (c - base) / base);
        }
    }
}
