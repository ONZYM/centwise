use std::collections::HashMap;

/// Rates in microdollars per 1M tokens, so tokens * rate = picodollars.
/// Totals stay exact; rounding happens only when a number is displayed.
#[derive(Clone, Copy)]
pub struct Price {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub write_5m: u64, // set equal to `input` if the provider has no surcharge
    pub write_1h: u64,
}

/// One request, as reported by the provider. No prompt text.
#[derive(Clone, Copy, Default)]
pub struct Usage {
    pub fresh: u64,
    pub cache_read: u64,
    pub write_5m: u64,
    pub write_1h: u64,
    pub output: u64,
}

#[derive(Clone)]
pub struct Turn {
    pub at_ms: i64,
    pub model: String,
    pub usage: Usage,
}

impl Usage {
    pub fn total_input(&self) -> u64 {
        self.fresh + self.cache_read + self.write_5m + self.write_1h
    }
    pub fn cost_pico(&self, p: &Price) -> u128 {
        let x = |t: u64, r: u64| t as u128 * r as u128;
        x(self.fresh, p.input) + x(self.cache_read, p.cache_read)
            + x(self.write_5m, p.write_5m) + x(self.write_1h, p.write_1h)
            + x(self.output, p.output)
    }
}

/// `Confirmed`: reuse only the prefix the log proves was unchanged (high cost).
/// `Assumed`: reuse everything this model saw last time (low cost).
#[derive(Clone, Copy)]
pub enum Reuse { Confirmed, Assumed }

struct Warm { tokens: u64, at_ms: i64, ttl_ms: i64, turn: usize }

/// What one session would have cost if `pick` had chosen each model.
/// Returns None if a price is missing: never guess a price.
pub fn replay<'a>(
    turns: &'a [Turn],
    prices: &HashMap<String, Price>,
    reuse: Reuse,
    pick: impl Fn(usize, &'a Turn) -> &'a str,
) -> Option<u128> {
    let mut warm: HashMap<&str, Warm> = HashMap::new();
    let mut last_actual: HashMap<&str, usize> = HashMap::new();
    let mut total = 0u128;

    for (i, t) in turns.iter().enumerate() {
        let m = pick(i, t);
        let u = &t.usage;
        let state = warm.get(m);

        // Same model, same cache history as reality: use the logged usage as is.
        let unchanged = m == t.model
            && state.map(|w| w.turn) == last_actual.get(m).copied();

        let sim = if unchanged {
            *u
        } else {
            let cacheable = u.total_input() - u.fresh;
            let hit = match state {
                Some(w) if t.at_ms - w.at_ms <= w.ttl_ms => match reuse {
                    Reuse::Confirmed => w.tokens.min(u.cache_read),
                    Reuse::Assumed => w.tokens.min(cacheable),
                },
                _ => 0,
            };
            let write = cacheable - hit;
            let long = u.write_1h > 0;
            Usage {
                fresh: u.fresh,
                cache_read: hit,
                write_5m: if long { 0 } else { write },
                write_1h: if long { write } else { 0 },
                output: u.output,
            }
        };

        total += sim.cost_pico(prices.get(m)?);
        let ttl_ms = if u.write_1h > 0 { 3_600_000 } else { 300_000 };
        warm.insert(m, Warm {
            tokens: u.total_input() - u.fresh, at_ms: t.at_ms, ttl_ms, turn: i,
        });
        last_actual.insert(&t.model, i);
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prices() -> HashMap<String, Price> {
        HashMap::from([
            ("large".into(), Price { input: 3_000_000, output: 15_000_000, cache_read: 300_000, write_5m: 3_750_000, write_1h: 6_000_000 }),
            ("small".into(), Price { input: 1_000_000, output: 5_000_000, cache_read: 100_000, write_5m: 1_250_000, write_1h: 2_000_000 }),
        ])
    }
    /// 30 calls, 20k tokens growing by 1.5k, 400 output, 20 s apart, one model.
    fn session(gap_ms: i64) -> Vec<Turn> {
        (0..30u64).map(|i| {
            let total = 20_000 + 1_500 * i;
            let read = if i == 0 || gap_ms > 300_000 { 0 } else { total - 1_500 };
            Turn { at_ms: i as i64 * gap_ms, model: "large".into(),
                usage: Usage { cache_read: read, write_5m: total - read, output: 400, ..Default::default() } }
        }).collect()
    }
    fn actual(s: &[Turn]) -> u128 {
        s.iter().map(|t| t.usage.cost_pico(&prices()[&t.model])).sum()
    }
    fn run(s: &[Turn], r: Reuse, f: fn(usize) -> &'static str) -> u128 {
        let names: Vec<&'static str> = (0..s.len()).map(f).collect();
        replay(s, &prices(), r, |i, _| names[i]).unwrap()
    }

    #[test] fn replaying_reality_costs_exactly_reality() {
        for gap in [20_000, 600_000] {
            let mut s = session(gap);
            s[0].usage.cache_read = 5_000; // warm start from an earlier session
            s[7].model = "small".into();
            for r in [Reuse::Confirmed, Reuse::Assumed] {
                assert_eq!(replay(&s, &prices(), r, |_, t| &t.model), Some(actual(&s)));
            }
        }
    }
    #[test] fn no_routing_means_zero_savings() {
        let s = session(20_000);
        assert_eq!(run(&s, Reuse::Confirmed, |_| "large"), actual(&s));
    }
    #[test] fn low_bound_never_exceeds_high_bound() {
        let mut s = session(20_000);
        for i in (0..30).step_by(3) { s[i].model = "small".into(); s[i].usage.write_5m += s[i].usage.cache_read; s[i].usage.cache_read = 0; }
        assert!(run(&s, Reuse::Assumed, |_| "large") <= run(&s, Reuse::Confirmed, |_| "large"));
    }
    #[test] fn one_detour_to_a_cheaper_model_can_cost_more() {
        let s = session(20_000);
        assert!(run(&s, Reuse::Confirmed, |i| if i == 20 { "small" } else { "large" }) > actual(&s));
    }
    #[test] fn expired_cache_is_not_reused() {
        let s = session(600_000);
        let c = run(&s, Reuse::Assumed, |_| "small");
        let cold: u128 = s.iter().map(|t| Usage { cache_read: 0, write_5m: t.usage.total_input(), ..t.usage }.cost_pico(&prices()["small"])).sum();
        assert_eq!(c, cold);
    }
    #[test] fn unknown_price_is_an_error_not_a_guess() {
        assert_eq!(replay(&session(20_000), &prices(), Reuse::Confirmed, |_, _| "mystery"), None);
    }
    #[test] fn table() {
        let s = session(20_000); let a = actual(&s);
        let nocache: u128 = s.iter().map(|t| Usage { fresh: t.usage.total_input(), output: 400, ..Default::default() }.cost_pico(&prices()["large"])).sum();
        println!("actual {:.4} nocache {:.4}", a as f64/1e12, nocache as f64/1e12);
        let cases: [(&str, fn(usize)->&'static str);6] = [("all large",|_| "large"),("one detour@20",|i| if i==20 {"small"} else {"large"}),("every 5th",|i| if i%5==4 {"small"} else {"large"}),("alternate",|i| if i%2==1 {"small"} else {"large"}),("last10 small",|i| if i>=20 {"small"} else {"large"}),("all small",|_| "small")];
        for (n,f) in cases { let h=run(&s,Reuse::Confirmed,f); let l=run(&s,Reuse::Assumed,f);
            println!("{n:14} low {:.4} high {:.4} saving {:+.4} {:+.1}% naive {:+.4}", l as f64/1e12,h as f64/1e12,(a as f64-h as f64)/1e12,100.*(a as f64-h as f64)/a as f64,(nocache as f64-h as f64)/1e12); }
    }
}
