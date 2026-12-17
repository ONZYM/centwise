# CentWise

**See what your coding agents really cost, and whether a cheaper model would have helped.**

CentWise reads the usage logs Claude Code and Codex already keep on your computer. It prices every request, then replays your sessions against other models with prompt caching included. No proxy, no account, no prompts leaving your machine.

> **Status: pre-release.** The replay engine in `crates/centwise-core` works and is tested. The commands below describe v0.1 and are not available yet.

## Why caching matters

Agents resend the whole conversation on every call, and most of it is billed at a steep cache discount. A different model can't use that cache. Switching mid-session means paying to build it again.

We simulated a 30-call session where the small model costs a third of the large one:

| What you do | Session cost | Change |
|---|---:|---:|
| Stay on the large model | $0.775 | |
| Send **one** call (the 21st) to the small model | $0.818 | **5.6% more** |
| Send every fifth call to the small model | $0.765 | 1.3% less |
| Alternate between the two | $0.655 | 15.4% less |
| Use the small model throughout | $0.258 | 66.7% less |

A calculator that ignores caching would price the first row at $3.94 and report $3.16 "saved" when nothing had changed.

<details>
<summary>Simulation settings</summary>

The context starts at 20,000 tokens and grows by 1,500 per call. Each call returns 400 output tokens, calls are 20 seconds apart, and caches last 5 minutes.

Example prices per million tokens:

| Model | Input | Output | Cache read | Cache write |
|---|---:|---:|---:|---:|
| Large | $3 | $15 | $0.30 | $3.75 |
| Small | $1 | $5 | $0.10 | $1.25 |

Run it yourself: `cargo test -p centwise-core table -- --nocapture`
</details>

These figures cover cost only. They don't show whether the small model would have done the job.

## Planned for v0.1

```bash
centwise import                       # read local Claude Code and Codex logs
centwise report                       # actual cost per session, to check replays against
centwise whatif --model <model-id>    # replay your sessions on another model
centwise whatif --policy new-sessions --model <model-id>
centwise prices                       # show every price used, its date and source
```

`whatif` gives a range when the logs can't settle how much cache would have been reused. If a price is missing, it stops and says so.

## What the numbers mean

- **API-equivalent cost.** On a subscription, this is what your usage would have cost at list prices, not what you paid.
- **Same work assumed.** A replay keeps your logged token counts. Another model might write more, need more attempts or fail.
- **Estimate, not invoice.** Your provider's bill is the final word.

## Privacy

These are the rules v0.1 is being built to:

- Logs are read locally and never changed.
- CentWise stores token counts, model names, timestamps and project folder names. It does not store prompts, replies or code.
- It sends no telemetry. The network is used only when you run `centwise prices --update`.

## Not in scope

CentWise does not choose models for you, block spending or judge answer quality. It shows you the evidence so you can decide.

For daily and monthly usage reports, use [ccusage](https://github.com/ccusage/ccusage). It covers many more agents.

## Contributing

The most useful contributions are:

1. Redacted log samples from different Claude Code and Codex versions.
2. Price corrections, with a link to the provider's page.
3. Cases where the replay engine gives a result you can show is wrong.

Remove prompts, replies, code, paths and account details before sharing a log.

## License

[MIT](./LICENSE)
