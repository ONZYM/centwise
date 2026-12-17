#!/usr/bin/env python3
"""Trim LiteLLM's price catalogue to what CentWise needs.

Usage: python3 tools/trim_prices.py model_prices_and_context_window.json > crates/centwise/data/prices.json
Source: https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json
"""
import json, re, sys
KEEP = re.compile(r"^(input_cost_per_token|output_cost_per_token|cache_read_input_token_cost|"
                  r"cache_creation_input_token_cost|cache_creation_input_token_cost_above_1hr)(_above_\d+k_tokens)?$")
src = json.load(open(sys.argv[1]))
out = {}
for name, m in sorted(src.items()):
    if m.get("mode") not in ("chat", "responses", "completion"):
        continue
    if m.get("input_cost_per_token") is None or m.get("output_cost_per_token") is None:
        continue
    e = {k: v for k, v in m.items() if KEEP.match(k) and isinstance(v, (int, float))}
    e["litellm_provider"] = m.get("litellm_provider", "")
    for k in ("max_input_tokens", "supports_function_calling"):
        if m.get(k):
            e[k] = m[k]
    out[name] = e
print("{")
print(",\n".join(f"{json.dumps(k)}:{json.dumps(v, separators=(',', ':'))}" for k, v in out.items()))
print("}")
