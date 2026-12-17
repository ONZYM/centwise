//! Loads LiteLLM-format price lists and finds a model by the name a log uses.
use centwise_core::{CacheLife, Price, Rates};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

const BUNDLED: &str = include_str!("../data/prices.json");
pub const BUNDLED_DATE: &str = include_str!("../data/DATE");
const MIN: i64 = 60_000;

pub struct Entry {
    pub price: Price,
    pub provider: String,
    pub tools: bool,
}

pub struct Catalogue {
    pub entries: BTreeMap<String, Entry>,
    lower: HashMap<String, String>,
}

impl Catalogue {
    pub fn bundled() -> Self {
        Self::parse(BUNDLED).expect("bundled price list is valid")
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let root: Value = serde_json::from_str(text).map_err(|e| format!("price list is not valid JSON: {e}"))?;
        let root = root.as_object().ok_or("price list must be a JSON object")?;
        let entries: BTreeMap<_, _> = root.iter().filter_map(|(k, v)| Some((k.clone(), entry(k, v)?))).collect();
        if entries.is_empty() {
            return Err("price list contains no usable models".into());
        }
        let lower = entries.keys().map(|k| (k.to_lowercase(), k.clone())).collect();
        Ok(Catalogue { entries, lower })
    }

    /// Exact name first, then the same model without a provider prefix,
    /// bracketed variant or date suffix. Never a "closest" guess.
    pub fn find(&self, name: &str) -> Option<&str> {
        let full = name.trim().to_lowercase();
        let bare = full.rsplit('/').next().unwrap_or(&full);
        let bare = bare.split('[').next().unwrap_or(bare);
        let undated = strip_date(bare);
        [full.as_str(), bare, undated]
            .iter()
            .flat_map(|n| ["", "gemini/", "xai/", "deepseek/", "mistral/", "openrouter/"].iter().map(move |p| format!("{p}{n}")))
            .find_map(|n| self.lower.get(&n))
            .map(String::as_str)
    }

    pub fn suggest(&self, name: &str) -> Vec<&str> {
        let n = name.to_lowercase();
        let mut hits: Vec<&str> = self.entries.keys().map(String::as_str).filter(|k| k.to_lowercase().contains(&n)).collect();
        hits.sort_by_key(|k| (k.len(), k.to_string()));
        hits.truncate(8);
        hits
    }
}

fn strip_date(s: &str) -> &str {
    match s.rsplit_once('-') {
        Some((head, d)) if d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => s,
    }
}

fn entry(name: &str, v: &Value) -> Option<Entry> {
    if let Some(mode) = v.get("mode").and_then(Value::as_str) {
        if !matches!(mode, "chat" | "responses" | "completion") {
            return None;
        }
    }
    let base = rates(v, "", None)?;
    let mut tiers: Vec<(u64, Rates)> = Vec::new();
    for key in v.as_object()?.keys() {
        let Some(k) = key.strip_prefix("input_cost_per_token_above_").and_then(|r| r.strip_suffix("k_tokens")) else { continue };
        if let Ok(n) = k.parse::<u64>() {
            tiers.push((n * 1000, rates(v, &format!("_above_{n}k_tokens"), Some(&base))?));
        }
    }
    tiers.sort_by_key(|t| t.0);
    let provider = v.get("litellm_provider").and_then(Value::as_str).unwrap_or("").to_string();
    let writes_cost_extra = base.write != base.input;
    let life = if name.contains("claude") {
        CacheLife::Anthropic
    } else if writes_cost_extra && (provider == "openai" || provider.starts_with("azure")) {
        CacheLife::Fixed(30 * MIN) // GPT-5.6 and later: documented 30-minute lifetime
    } else {
        CacheLife::Unknown(5 * MIN, 60 * MIN)
    };
    Some(Entry {
        price: Price { base, tiers, max_input: v.get("max_input_tokens").and_then(Value::as_u64), life },
        provider,
        tools: v.get("supports_function_calling").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn rates(v: &Value, suffix: &str, base: Option<&Rates>) -> Option<Rates> {
    // Dollars per token to microdollars per million tokens. Prices have few
    // digits, so rounding to an integer recovers the exact published value.
    let get = |k: &str| v.get(format!("{k}{suffix}")).and_then(Value::as_f64).filter(|n| *n >= 0.0).map(|n| (n * 1e12).round() as u64);
    let input = get("input_cost_per_token")?;
    let write = get("cache_creation_input_token_cost").unwrap_or(input);
    // A tier that omits a rate keeps the base ratio to input.
    let scaled = |pick: fn(&Rates) -> u64| base.map(|b| if b.input == 0 { 0 } else { (pick(b) as u128 * input as u128 / b.input as u128) as u64 });
    Some(Rates {
        input,
        output: get("output_cost_per_token").or(base.map(|b| b.output))?,
        cache_read: get("cache_read_input_token_cost").or_else(|| scaled(|b| b.cache_read)).unwrap_or(input),
        write: if base.is_some() { get("cache_creation_input_token_cost").or_else(|| scaled(|b| b.write)).unwrap_or(write) } else { write },
        write_1h: get("cache_creation_input_token_cost_above_1hr").or_else(|| v.get(format!("cache_creation_input_token_cost_above_1hr{suffix}")).and_then(Value::as_f64).map(|n| (n * 1e12).round() as u64)).or_else(|| scaled(|b| b.write_1h)).unwrap_or(write),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_prices_survive_loading_exactly() {
        let c = Catalogue::bundled();
        let r = c.entries["claude-opus-5-5"].price.base;
        assert_eq!((r.input, r.output, r.cache_read, r.write, r.write_1h), (4_000_000, 20_000_000, 200_000, 5_000_000, 8_000_000));
        let h = &c.entries["claude-haiku-5-5"].price;
        assert_eq!(h.rates(100_000).input, 100_000);
        assert_eq!(h.rates(100_001).input, 500_000);
        assert_eq!(h.rates(100_001).write_1h, 1_000_000);
    }
    #[test]
    fn finds_names_the_way_logs_write_them() {
        let c = Catalogue::bundled();
        assert_eq!(c.find("claude-opus-5-5[1m]"), Some("claude-opus-5-5"));
        assert_eq!(c.find("anthropic/claude-opus-5-5"), Some("claude-opus-5-5"));
        assert_eq!(c.find("claude-opus-5-5-20991231"), Some("claude-opus-5-5"));
        assert_eq!(c.find("gemini/gemini-3.1-pro-preview"), Some("gemini/gemini-3.1-pro-preview"));
        assert_eq!(c.find("claude-opus"), None);
    }
    #[test]
    fn cache_lifetimes_follow_the_provider() {
        let c = Catalogue::bundled();
        assert_eq!(c.entries["claude-opus-5-5"].price.life, CacheLife::Anthropic);
        assert_eq!(c.entries["gpt-6.1-sol"].price.life, CacheLife::Fixed(1_800_000));
        assert!(matches!(c.entries["gemini-3.1-pro-preview"].price.life, CacheLife::Unknown(..)));
    }
    #[test]
    fn rejects_a_broken_list() {
        assert!(Catalogue::parse("nope").is_err());
        assert!(Catalogue::parse("{}").is_err());
    }
}
