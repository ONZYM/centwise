# CentWise

**See what your coding agents really cost, and whether a cheaper model would have helped.**

CentWise reads the usage logs that Claude Code, Codex and Gemini CLI keep on your computer. It replays your sessions on any of 4,700+ priced models, including the cost of rebuilding the prompt cache. No account, no proxy, nothing uploaded.

> **Status: early release.** So far it has only been tested on invented logs, where its Codex and Gemini totals match ccusage. Those tests run on Windows, macOS and Linux. It has not been tried on real logs yet, so please report anything that looks wrong.

## Install

You don't need Rust or any developer tools. Copy one line, paste it, press Enter.

**Windows:** open PowerShell (press the Windows key, type `PowerShell`, press Enter) and paste:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/ONZYM/centwise/releases/latest/download/centwise-installer.ps1 | iex"
```

**macOS and Linux:** open Terminal and paste:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ONZYM/centwise/releases/latest/download/centwise-installer.sh | sh
```

Then close the window, open a new one, and run `centwise whatif`.

The installer puts one small program in a `.local/bin` folder in your home folder. To remove CentWise, delete `centwise` (or `centwise.exe`) from that folder.

<details>
<summary>Other ways to install</summary>

- **Download it yourself.** The [latest release](https://github.com/ONZYM/centwise/releases/latest) has a ready-made file for each computer: `x86_64-pc-windows-msvc.zip` for most Windows PCs, `aarch64-apple-darwin` for Macs with Apple chips, `x86_64-apple-darwin` for older Intel Macs, and `x86_64-unknown-linux-gnu` for most Linux PCs.
- **Double-click on Windows.** Unzip the Windows file and double-click `centwise.exe`. It shows your report and waits until you press Enter. The program isn't signed yet, so Windows may say "Windows protected your PC". Click **More info**, then **Run anyway**.
- **From source,** if you already have [Rust](https://rustup.rs) 1.82 or later: `cargo install --git https://github.com/ONZYM/centwise centwise`
</details>

## Use

```bash
centwise whatif                                  # compare the main Claude, GPT and Gemini models
centwise whatif --model gpt-6-luna               # one model; repeat --model for more
centwise whatif --all-models --top 20            # rank every priced model that supports tools
centwise whatif --session ID --prompt 4 --model claude-sonnet-5-5   # hand over one prompt
centwise check --model claude-sonnet-5-5         # test handing over each prompt in turn
centwise sessions                                # list your sessions and their cost
centwise models gemini                           # search the price list
```

Filter with `--agent`, `--project`, `--session` and `--days`. Run `centwise help` for everything.

`check` looks for prompts that seem cheaper on another model but aren't. On the invented test session:

```text
6 look cheaper if you only compare prices. With the cache rebuild included:
       0  still cheaper
       6  actually cost MORE
```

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

## What the numbers mean

- **API-equivalent cost.** On a subscription, this is what your usage would have cost at list prices, not what you paid.
- **Same work assumed.** A replay keeps your logged token counts. Another model might write more, need more attempts or fail.
- **Estimate, not invoice.** Your provider's bill is the final word.
- **A range means the logs can't settle it.** They don't always show how much cache could have been reused, so you get the lowest and highest cost.

### Known limits

- Models split the same text into different numbers of tokens. This matters most when comparing across providers.
- Cache lifetimes: Claude uses 5 minutes, or 1 hour if your session used one-hour caching. GPT-5.6 and later use 30 minutes. Elsewhere the range covers 5 to 60 minutes, because no lifetime is guaranteed.
- Minimum cache sizes, fast and priority modes, batch discounts and tool fees are not included.
- Forked Codex sessions are left out, because they repeat their parent's history. CentWise tells you how many.
- Today's prices are applied to old sessions.
- A cheap model at the top of `--all-models` may not be able to do your work.

## Models and prices

Any model in the price list can be the "what if" model. The list is a snapshot of [LiteLLM's catalogue](https://github.com/BerriAI/litellm), dated in every report. To use a newer one:

```bash
curl -O https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json
centwise whatif --prices model_prices_and_context_window.json
```

If a model has no price, CentWise says so and leaves it out. It never guesses.

## Other tools

For a tool CentWise doesn't read, write one JSON object per request and pass it with `--file`:

```json
{"session":"a","time":"2026-12-17T09:00:00Z","model":"gpt-6.1-sol","input":500,"cache_read":10000,"cache_write":0,"output":100,"prompt":1}
```

`input` excludes cached tokens. `cache_read`, `cache_write`, `output` and `prompt` are optional.

## Privacy

- Logs are opened read-only, and nothing is written to disk.
- Prompts, replies and code are never stored or printed. Reports show model names, project folder names, session IDs and costs.
- The program has no network code.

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

[MIT](./LICENSE). Price data: see [THIRD_PARTY_NOTICES.md](./THIRD_PARTY_NOTICES.md).
