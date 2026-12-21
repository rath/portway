# Vendor prices

The vendors' published list prices, written as Portway `[prices]` tables to
copy into `portway.toml`. Checked against
[OpenAI's API pricing](https://developers.openai.com/api/docs/pricing) on
2026-11-18 for GPT-6.2 Astra and GPT-6.2 Sol and on 2026-10-26 for the
earlier OpenAI models,
[Anthropic's pricing](https://platform.claude.com/docs/en/about-claude/pricing)
on 2026-12-21 for Claude Opus 5.6 and Sonnet 5.6 and on 2026-11-10 for the
earlier Anthropic models, and
[Kimi's API pricing](https://platform.kimi.ai/docs/pricing/chat) on
2026-10-23. The Google Antigravity rates were checked on 2026-11-24.
GPT-6.3 Astra's Standard and Fast rates were checked against its
[model page](https://developers.openai.com/api/docs/models/gpt-6.3-astra)
on 2026-12-11.
Prices change, so check the source for each table before relying on a figure.
For ChatGPT, Claude, Kimi Code and Google AI subscriptions, Portway estimates
what the same tokens would cost on the API.

Rates are USD per million tokens. Each table is keyed by the model name the
client sends, and each tier by the value its request names; see
[prices](configuration.md#root-settings-and-prices) and
[service tiers](configuration.md#service-tiers).

## Which tier each client sends

| Client | Setting | Tier Portway records |
| --- | --- | --- |
| Codex 0.160 | standard speed | none |
| Codex 0.160 | `service_tier = "fast"` | `priority` |
| Codex 0.160 | `service_tier = "ultrafast"` | `ultrafast` |
| OpenAI API | `service_tier` | the value sent: `default`, `priority` or `fast`, `flex`, `ultrafast` |
| Claude Code 2.1.287 | standard | none |
| Claude Code 2.1.287 | fast mode (`/fast`) | `fast`, from `"speed": "fast"` |

`auto` is not priced here: it lets the vendor pick the class, so a request that
sends it stays unpriced.

## Cache-write estimates

`cache_write` is the default rate for writes whose lifetime is not reported.
It uses the vendor's default lifetime: 30 minutes for the listed OpenAI models
with separate write pricing, 5 minutes for Anthropic and Kimi. Lifetime-specific
rates override it when the response reports that breakdown. These are total
write prices, not surcharges on top of ordinary input.

Portway reads usage from the response, without changing the client's cache
settings. [OpenAI](https://developers.openai.com/api/docs/guides/prompt-caching)
reports 30-minute and 12-hour writes, and
[Anthropic](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)
reports 5-minute and 1-hour writes. Kimi's Messages API reports the same
5-minute/1-hour breakdown in its body. Its Chat Completions API puts only the
total in the body and the
[split in two response headers](https://platform.kimi.ai/docs/guide/context-caching),
`Msh-Usage-Cache-Write-Tokens-5m` and `Msh-Usage-Cache-Write-Tokens-1h`, which
Portway reads when they add up to that total; its Responses API reports only
the total. When lifetime is unknown, the default is an estimate and the usage
view flags it. Portway never infers a lifetime from the request's cache
options: Kimi locks an entry's lifetime at its first write, so the option a
request names is not proof of what it was billed.

Older records and responses without write counts cannot be reconstructed.
Their existing input-rate estimates remain, with missing-write counts shown.
Models without separately published write prices, such as `gpt-5.3-codex`,
keep the original three-rate table.

## What these tables leave out

- **Regional pricing.** OpenAI's data residency endpoints and Anthropic's
  US-only inference (`inference_geo: "us"`) cost 10% more.
- **Unpublished models.** Codex's `codex-auto-review` is not on OpenAI's
  pricing page. Use an explicit estimate such as the one below, or leave it
  unpriced.
- **Batch.** Batch API discounts are a separate API, not a request tier.

### Optional estimate for `codex-auto-review`

OpenAI's pricing page, checked on 2026-11-14, does not identify this model's
token rates or underlying model. For local accounting, one comparison is
GPT-5.4 Standard for requests with no tier and GPT-5.4 Fast for `priority`:

| Configuration table | Input | Output | Cache read |
| --- | --- | --- | --- |
| `prices."codex-auto-review"` | $2.50 | $15.00 | $0.25 |
| `prices."codex-auto-review".tiers.priority` | $5.00 | $30.00 | $0.50 |

These are USD per million tokens, used as an accounting estimate, not an
official reviewer price or evidence that the reviewer is GPT-5.4. Set
`input`, `output`, and `cache_read` in each table explicitly: an untiered
price alone leaves `priority` requests unpriced. Keep this estimate separate
from the published vendor tables when updating prices.

## OpenAI

Past 272K input tokens OpenAI bills the whole request at its long-context
rates, in every class: the `long_context` line on each table below, taken from
the long-context column of the same page. `gpt-5.3-codex` lists none.

`priority` and `fast` are one class under two names: Codex sends `priority`,
and the API accepts either since OpenAI renamed Priority processing to Fast
mode. `default` repeats the standard rates for clients that name it.
Ultrafast is published for `gpt-6-astra` and `gpt-6.1-sol`, and `gpt-5.6-sol`'s rates are
promotional "at least through November 21, 2026".
The GPT-6.2 Ultrafast tables use the promotional rate of 3× Standard through
February 28, 2027. OpenAI lists 6× Standard from March 1, 2027 (Pacific time).

```toml
[prices."gpt-6.3-astra"]
input = 8.0
output = 40.0
cache_read = 0.4
cache_write = 10.0
cache_write_30m = 10.0
cache_write_12h = 20.0
long_context = { above = 272000, input = 16.0, output = 60.0, cache_read = 0.8, cache_write = 20.0, cache_write_30m = 20.0, cache_write_12h = 40.0 }

[prices."gpt-6.3-astra".tiers.default]
input = 8.0
output = 40.0
cache_read = 0.4
cache_write = 10.0
cache_write_30m = 10.0
cache_write_12h = 20.0
long_context = { above = 272000, input = 16.0, output = 60.0, cache_read = 0.8, cache_write = 20.0, cache_write_30m = 20.0, cache_write_12h = 40.0 }

[prices."gpt-6.3-astra".tiers.priority]
input = 16.0
output = 80.0
cache_read = 0.8
cache_write = 20.0
cache_write_30m = 20.0
cache_write_12h = 40.0
long_context = { above = 272000, input = 32.0, output = 120.0, cache_read = 1.6, cache_write = 40.0, cache_write_30m = 40.0, cache_write_12h = 80.0 }

[prices."gpt-6.3-astra".tiers.fast]
input = 16.0
output = 80.0
cache_read = 0.8
cache_write = 20.0
cache_write_30m = 20.0
cache_write_12h = 40.0
long_context = { above = 272000, input = 32.0, output = 120.0, cache_read = 1.6, cache_write = 40.0, cache_write_30m = 40.0, cache_write_12h = 80.0 }

[prices."gpt-6.2-astra"]
input = 8.0
output = 40.0
cache_read = 0.4
cache_write = 10.0
cache_write_30m = 10.0
cache_write_12h = 20.0
long_context = { above = 272000, input = 16.0, output = 60.0, cache_read = 0.8, cache_write = 20.0, cache_write_30m = 20.0, cache_write_12h = 40.0 }

[prices."gpt-6.2-astra".tiers.default]
input = 8.0
output = 40.0
cache_read = 0.4
cache_write = 10.0
cache_write_30m = 10.0
cache_write_12h = 20.0
long_context = { above = 272000, input = 16.0, output = 60.0, cache_read = 0.8, cache_write = 20.0, cache_write_30m = 20.0, cache_write_12h = 40.0 }

[prices."gpt-6.2-astra".tiers.priority]
input = 16.0
output = 80.0
cache_read = 0.8
cache_write = 20.0
cache_write_30m = 20.0
cache_write_12h = 40.0
long_context = { above = 272000, input = 32.0, output = 120.0, cache_read = 1.6, cache_write = 40.0, cache_write_30m = 40.0, cache_write_12h = 80.0 }

[prices."gpt-6.2-astra".tiers.fast]
input = 16.0
output = 80.0
cache_read = 0.8
cache_write = 20.0
cache_write_30m = 20.0
cache_write_12h = 40.0
long_context = { above = 272000, input = 32.0, output = 120.0, cache_read = 1.6, cache_write = 40.0, cache_write_30m = 40.0, cache_write_12h = 80.0 }

[prices."gpt-6.2-astra".tiers.ultrafast]
input = 24.0
output = 120.0
cache_read = 1.2
cache_write = 30.0
cache_write_30m = 30.0
cache_write_12h = 60.0
long_context = { above = 272000, input = 48.0, output = 180.0, cache_read = 2.4, cache_write = 60.0, cache_write_30m = 60.0, cache_write_12h = 120.0 }

[prices."gpt-6.2-sol"]
input = 2.0
output = 10.0
cache_read = 0.1
cache_write = 2.5
cache_write_30m = 2.5
cache_write_12h = 5.0
long_context = { above = 272000, input = 4.0, output = 15.0, cache_read = 0.2, cache_write = 5.0, cache_write_30m = 5.0, cache_write_12h = 10.0 }

[prices."gpt-6.2-sol".tiers.default]
input = 2.0
output = 10.0
cache_read = 0.1
cache_write = 2.5
cache_write_30m = 2.5
cache_write_12h = 5.0
long_context = { above = 272000, input = 4.0, output = 15.0, cache_read = 0.2, cache_write = 5.0, cache_write_30m = 5.0, cache_write_12h = 10.0 }

[prices."gpt-6.2-sol".tiers.priority]
input = 4.0
output = 20.0
cache_read = 0.2
cache_write = 5.0
cache_write_30m = 5.0
cache_write_12h = 10.0
long_context = { above = 272000, input = 8.0, output = 30.0, cache_read = 0.4, cache_write = 10.0, cache_write_30m = 10.0, cache_write_12h = 20.0 }

[prices."gpt-6.2-sol".tiers.fast]
input = 4.0
output = 20.0
cache_read = 0.2
cache_write = 5.0
cache_write_30m = 5.0
cache_write_12h = 10.0
long_context = { above = 272000, input = 8.0, output = 30.0, cache_read = 0.4, cache_write = 10.0, cache_write_30m = 10.0, cache_write_12h = 20.0 }

[prices."gpt-6.2-sol".tiers.ultrafast]
input = 6.0
output = 30.0
cache_read = 0.3
cache_write = 7.5
cache_write_30m = 7.5
cache_write_12h = 15.0
long_context = { above = 272000, input = 12.0, output = 45.0, cache_read = 0.6, cache_write = 15.0, cache_write_30m = 15.0, cache_write_12h = 30.0 }

[prices."gpt-6-astra"]
input = 10.0
output = 50.0
cache_read = 1.0
cache_write = 12.5
cache_write_30m = 12.5
cache_write_12h = 25.0
long_context = { above = 272000, input = 20.0, output = 75.0, cache_read = 2.0, cache_write = 25.0, cache_write_30m = 25.0, cache_write_12h = 50.0 }

[prices."gpt-6-astra".tiers.default]
input = 10.0
output = 50.0
cache_read = 1.0
cache_write = 12.5
cache_write_30m = 12.5
cache_write_12h = 25.0
long_context = { above = 272000, input = 20.0, output = 75.0, cache_read = 2.0, cache_write = 25.0, cache_write_30m = 25.0, cache_write_12h = 50.0 }

[prices."gpt-6-astra".tiers.priority]
input = 20.0
output = 100.0
cache_read = 2.0
cache_write = 25.0
cache_write_30m = 25.0
cache_write_12h = 50.0
long_context = { above = 272000, input = 40.0, output = 150.0, cache_read = 4.0, cache_write = 50.0, cache_write_30m = 50.0, cache_write_12h = 100.0 }

[prices."gpt-6-astra".tiers.fast]
input = 20.0
output = 100.0
cache_read = 2.0
cache_write = 25.0
cache_write_30m = 25.0
cache_write_12h = 50.0
long_context = { above = 272000, input = 40.0, output = 150.0, cache_read = 4.0, cache_write = 50.0, cache_write_30m = 50.0, cache_write_12h = 100.0 }

[prices."gpt-6-astra".tiers.ultrafast]
input = 60.0
output = 300.0
cache_read = 6.0
cache_write = 75.0
cache_write_30m = 75.0
cache_write_12h = 150.0
long_context = { above = 272000, input = 120.0, output = 450.0, cache_read = 12.0, cache_write = 150.0, cache_write_30m = 150.0, cache_write_12h = 300.0 }

[prices."gpt-6-astra".tiers.flex]
input = 5.0
output = 25.0
cache_read = 0.5
cache_write = 6.25
cache_write_30m = 6.25
cache_write_12h = 12.5
long_context = { above = 272000, input = 10.0, output = 37.5, cache_read = 1.0, cache_write = 12.5, cache_write_30m = 12.5, cache_write_12h = 25.0 }

[prices."gpt-6.1-sol"]
input = 2.0
output = 10.0
cache_read = 0.1
cache_write = 2.5
cache_write_30m = 2.5
cache_write_12h = 5.0
long_context = { above = 272000, input = 4.0, output = 15.0, cache_read = 0.2, cache_write = 5.0, cache_write_30m = 5.0, cache_write_12h = 10.0 }

[prices."gpt-6.1-sol".tiers.default]
input = 2.0
output = 10.0
cache_read = 0.1
cache_write = 2.5
cache_write_30m = 2.5
cache_write_12h = 5.0
long_context = { above = 272000, input = 4.0, output = 15.0, cache_read = 0.2, cache_write = 5.0, cache_write_30m = 5.0, cache_write_12h = 10.0 }

[prices."gpt-6.1-sol".tiers.priority]
input = 4.0
output = 20.0
cache_read = 0.2
cache_write = 5.0
cache_write_30m = 5.0
cache_write_12h = 10.0
long_context = { above = 272000, input = 8.0, output = 30.0, cache_read = 0.4, cache_write = 10.0, cache_write_30m = 10.0, cache_write_12h = 20.0 }

[prices."gpt-6.1-sol".tiers.fast]
input = 4.0
output = 20.0
cache_read = 0.2
cache_write = 5.0
cache_write_30m = 5.0
cache_write_12h = 10.0
long_context = { above = 272000, input = 8.0, output = 30.0, cache_read = 0.4, cache_write = 10.0, cache_write_30m = 10.0, cache_write_12h = 20.0 }

[prices."gpt-6.1-sol".tiers.ultrafast]
input = 12.0
output = 60.0
cache_read = 0.6
cache_write = 15.0
cache_write_30m = 15.0
cache_write_12h = 30.0
long_context = { above = 272000, input = 24.0, output = 90.0, cache_read = 1.2, cache_write = 30.0, cache_write_30m = 30.0, cache_write_12h = 60.0 }

[prices."gpt-6.1-sol".tiers.flex]
input = 1.0
output = 5.0
cache_read = 0.05
cache_write = 1.25
cache_write_30m = 1.25
cache_write_12h = 2.5
long_context = { above = 272000, input = 2.0, output = 7.5, cache_read = 0.1, cache_write = 2.5, cache_write_30m = 2.5, cache_write_12h = 5.0 }

[prices."gpt-6.1-terra"]
input = 1.0
output = 5.0
cache_read = 0.05
cache_write = 1.25
cache_write_30m = 1.25
cache_write_12h = 2.5
long_context = { above = 272000, input = 2.0, output = 7.5, cache_read = 0.1, cache_write = 2.5, cache_write_30m = 2.5, cache_write_12h = 5.0 }

[prices."gpt-6.1-terra".tiers.default]
input = 1.0
output = 5.0
cache_read = 0.05
cache_write = 1.25
cache_write_30m = 1.25
cache_write_12h = 2.5
long_context = { above = 272000, input = 2.0, output = 7.5, cache_read = 0.1, cache_write = 2.5, cache_write_30m = 2.5, cache_write_12h = 5.0 }

[prices."gpt-6.1-terra".tiers.priority]
input = 2.0
output = 10.0
cache_read = 0.1
cache_write = 2.5
cache_write_30m = 2.5
cache_write_12h = 5.0
long_context = { above = 272000, input = 4.0, output = 15.0, cache_read = 0.2, cache_write = 5.0, cache_write_30m = 5.0, cache_write_12h = 10.0 }

[prices."gpt-6.1-terra".tiers.fast]
input = 2.0
output = 10.0
cache_read = 0.1
cache_write = 2.5
cache_write_30m = 2.5
cache_write_12h = 5.0
long_context = { above = 272000, input = 4.0, output = 15.0, cache_read = 0.2, cache_write = 5.0, cache_write_30m = 5.0, cache_write_12h = 10.0 }

[prices."gpt-6.1-terra".tiers.flex]
input = 0.5
output = 2.5
cache_read = 0.025
cache_write = 0.625
cache_write_30m = 0.625
cache_write_12h = 1.25
long_context = { above = 272000, input = 1.0, output = 3.75, cache_read = 0.05, cache_write = 1.25, cache_write_30m = 1.25, cache_write_12h = 2.5 }

[prices."gpt-6-sol"]
input = 2.0
output = 10.0
cache_read = 0.2
cache_write = 2.5
cache_write_30m = 2.5
cache_write_12h = 5.0
long_context = { above = 272000, input = 4.0, output = 15.0, cache_read = 0.4, cache_write = 5.0, cache_write_30m = 5.0, cache_write_12h = 10.0 }

[prices."gpt-6-sol".tiers.default]
input = 2.0
output = 10.0
cache_read = 0.2
cache_write = 2.5
cache_write_30m = 2.5
cache_write_12h = 5.0
long_context = { above = 272000, input = 4.0, output = 15.0, cache_read = 0.4, cache_write = 5.0, cache_write_30m = 5.0, cache_write_12h = 10.0 }

[prices."gpt-6-sol".tiers.priority]
input = 4.0
output = 20.0
cache_read = 0.4
cache_write = 5.0
cache_write_30m = 5.0
cache_write_12h = 10.0
long_context = { above = 272000, input = 8.0, output = 30.0, cache_read = 0.8, cache_write = 10.0, cache_write_30m = 10.0, cache_write_12h = 20.0 }

[prices."gpt-6-sol".tiers.fast]
input = 4.0
output = 20.0
cache_read = 0.4
cache_write = 5.0
cache_write_30m = 5.0
cache_write_12h = 10.0
long_context = { above = 272000, input = 8.0, output = 30.0, cache_read = 0.8, cache_write = 10.0, cache_write_30m = 10.0, cache_write_12h = 20.0 }

[prices."gpt-6-sol".tiers.flex]
input = 1.0
output = 5.0
cache_read = 0.1
cache_write = 1.25
cache_write_30m = 1.25
cache_write_12h = 2.5
long_context = { above = 272000, input = 2.0, output = 7.5, cache_read = 0.2, cache_write = 2.5, cache_write_30m = 2.5, cache_write_12h = 5.0 }

[prices."gpt-6-luna"]
input = 0.1
output = 0.5
cache_read = 0.01
cache_write = 0.125
cache_write_30m = 0.125
cache_write_12h = 0.25
long_context = { above = 272000, input = 0.2, output = 0.75, cache_read = 0.02, cache_write = 0.25, cache_write_30m = 0.25, cache_write_12h = 0.5 }

[prices."gpt-6-luna".tiers.default]
input = 0.1
output = 0.5
cache_read = 0.01
cache_write = 0.125
cache_write_30m = 0.125
cache_write_12h = 0.25
long_context = { above = 272000, input = 0.2, output = 0.75, cache_read = 0.02, cache_write = 0.25, cache_write_30m = 0.25, cache_write_12h = 0.5 }

[prices."gpt-6-luna".tiers.priority]
input = 0.2
output = 1.0
cache_read = 0.02
cache_write = 0.25
cache_write_30m = 0.25
cache_write_12h = 0.5
long_context = { above = 272000, input = 0.4, output = 1.5, cache_read = 0.04, cache_write = 0.5, cache_write_30m = 0.5, cache_write_12h = 1.0 }

[prices."gpt-6-luna".tiers.fast]
input = 0.2
output = 1.0
cache_read = 0.02
cache_write = 0.25
cache_write_30m = 0.25
cache_write_12h = 0.5
long_context = { above = 272000, input = 0.4, output = 1.5, cache_read = 0.04, cache_write = 0.5, cache_write_30m = 0.5, cache_write_12h = 1.0 }

[prices."gpt-6-luna".tiers.flex]
input = 0.05
output = 0.25
cache_read = 0.005
cache_write = 0.0625
cache_write_30m = 0.0625
cache_write_12h = 0.125
long_context = { above = 272000, input = 0.1, output = 0.375, cache_read = 0.01, cache_write = 0.125, cache_write_30m = 0.125, cache_write_12h = 0.25 }

[prices."gpt-5.6-sol"]
input = 4.0
output = 20.0
cache_read = 0.4
cache_write = 5.0
cache_write_30m = 5.0
cache_write_12h = 10.0
long_context = { above = 272000, input = 8.0, output = 30.0, cache_read = 0.8, cache_write = 10.0, cache_write_30m = 10.0, cache_write_12h = 20.0 }

[prices."gpt-5.6-sol".tiers.default]
input = 4.0
output = 20.0
cache_read = 0.4
cache_write = 5.0
cache_write_30m = 5.0
cache_write_12h = 10.0
long_context = { above = 272000, input = 8.0, output = 30.0, cache_read = 0.8, cache_write = 10.0, cache_write_30m = 10.0, cache_write_12h = 20.0 }

[prices."gpt-5.6-sol".tiers.priority]
input = 8.0
output = 40.0
cache_read = 0.8
cache_write = 10.0
cache_write_30m = 10.0
cache_write_12h = 20.0
long_context = { above = 272000, input = 16.0, output = 60.0, cache_read = 1.6, cache_write = 20.0, cache_write_30m = 20.0, cache_write_12h = 40.0 }

[prices."gpt-5.6-sol".tiers.fast]
input = 8.0
output = 40.0
cache_read = 0.8
cache_write = 10.0
cache_write_30m = 10.0
cache_write_12h = 20.0
long_context = { above = 272000, input = 16.0, output = 60.0, cache_read = 1.6, cache_write = 20.0, cache_write_30m = 20.0, cache_write_12h = 40.0 }

[prices."gpt-5.6-sol".tiers.flex]
input = 2.0
output = 10.0
cache_read = 0.2
cache_write = 2.5
cache_write_30m = 2.5
cache_write_12h = 5.0
long_context = { above = 272000, input = 4.0, output = 15.0, cache_read = 0.4, cache_write = 5.0, cache_write_30m = 5.0, cache_write_12h = 10.0 }

[prices."gpt-5.3-codex"]
input = 1.75
output = 14.0
cache_read = 0.175

[prices."gpt-5.3-codex".tiers.default]
input = 1.75
output = 14.0
cache_read = 0.175

[prices."gpt-5.3-codex".tiers.priority]
input = 3.5
output = 28.0
cache_read = 0.35

[prices."gpt-5.3-codex".tiers.fast]
input = 3.5
output = 28.0
cache_read = 0.35
```

## Anthropic

Anthropic draws no long-context line for most of these models: "Claude 4.6 and
later models (except Claude Haiku 5.5) … include the full 1M token context
window at standard pricing", and fast mode's rates apply across the whole
window too. Claude Haiku 5.5 is the exception: a prompt of over 100,000 tokens
pays five times the rates on every line, so its table carries
`above = 100000`. [Fast mode](https://platform.claude.com/docs/en/build-with-claude/fast-mode#pricing)
is available for Fable 5.2 and Opus 5.5, and remains a research preview for
Opus 5. Its cache reads use the model's cache multiplier on the fast input
rate (0.025 times on Fable 5.2, 0.05 times on Opus 5.5, 0.1 times on Opus 5).
The other models on Anthropic's page take the same shape.

Opus 5.6 and Sonnet 5.6 match their respective 5.5 models' standard and cache
rates. Opus 5.6 Fast is available on Google Cloud at launch. On the
Anthropic-managed service it costs $8 input, $40 output, $0.40 cache read,
$10 for 5-minute cache writes and $16 for 1-hour cache writes per million
tokens. The Opus 5.6 table below covers the first-party Claude API, where Fast
is still pending. [Fast mode availability](https://platform.claude.com/docs/en/build-with-claude/fast-mode#feature-availability)

```toml
[prices."claude-fable-5-2"]
input = 8.0
output = 40.0
cache_read = 0.2
cache_write = 10.0
cache_write_5m = 10.0
cache_write_1h = 16.0

[prices."claude-fable-5-2".tiers.fast]
input = 16.0
output = 80.0
cache_read = 0.4
cache_write = 20.0
cache_write_5m = 20.0
cache_write_1h = 32.0

[prices."claude-fable-5-1"]
input = 10.0
output = 50.0
cache_read = 0.25
cache_write = 12.5
cache_write_5m = 12.5
cache_write_1h = 20.0

[prices."claude-opus-5-6"]
input = 4.0
output = 20.0
cache_read = 0.2
cache_write = 5.0
cache_write_5m = 5.0
cache_write_1h = 8.0

[prices."claude-opus-5-5"]
input = 4.0
output = 20.0
cache_read = 0.2
cache_write = 5.0
cache_write_5m = 5.0
cache_write_1h = 8.0

[prices."claude-opus-5-5".tiers.fast]
input = 8.0
output = 40.0
cache_read = 0.4
cache_write = 10.0
cache_write_5m = 10.0
cache_write_1h = 16.0

[prices."claude-opus-5"]
input = 5.0
output = 25.0
cache_read = 0.5
cache_write = 6.25
cache_write_5m = 6.25
cache_write_1h = 10.0

[prices."claude-opus-5".tiers.fast]
input = 10.0
output = 50.0
cache_read = 1.0
cache_write = 12.5
cache_write_5m = 12.5
cache_write_1h = 20.0

[prices."claude-sonnet-5-6"]
input = 2.0
output = 10.0
cache_read = 0.1
cache_write = 2.5
cache_write_5m = 2.5
cache_write_1h = 4.0

[prices."claude-sonnet-5-5"]
input = 2.0
output = 10.0
cache_read = 0.1
cache_write = 2.5
cache_write_5m = 2.5
cache_write_1h = 4.0

[prices."claude-haiku-5-5"]
input = 0.1
output = 0.5
cache_read = 0.01
cache_write = 0.125
cache_write_5m = 0.125
cache_write_1h = 0.2
long_context = { above = 100000, input = 0.5, output = 2.5, cache_read = 0.05, cache_write = 0.625, cache_write_5m = 0.625, cache_write_1h = 1.0 }

[prices."claude-haiku-4-5-20251001"]
input = 1.0
output = 5.0
cache_read = 0.1
cache_write = 1.25
cache_write_5m = 1.25
cache_write_1h = 2.0
```

## Kimi

Kimi Code is a subscription, but the same models are sold per token on the API
platform, and that is what these tables use: the estimate is what the tokens
would cost on the API, not the subscription bill. K3 models bill cache writes
separately: 5-minute writes at the input rate and 1-hour writes at twice input.

```toml
[prices."k3.1-pro"]
input = 2.0
output = 10.0
cache_read = 0.2
cache_write = 2.0
cache_write_5m = 2.0
cache_write_1h = 4.0

[prices."k3.1-pro-highspeed"]
input = 4.0
output = 20.0
cache_read = 0.2
cache_write = 4.0
cache_write_5m = 4.0
cache_write_1h = 8.0
```

## Google Antigravity

The Antigravity CLI (`agy` 1.5.15) includes the thinking level in model IDs
such as `gemini-4-neon-high`. Each ID gets a base price. The per-token rate is
the same across levels, and thinking tokens count as output. Portway 0.4.2
and later reads Gemini's `usageMetadata` from these responses. The separate
`gemini-3.5-flash-lite` entry covers background requests that name it.
Orchestrator pairs a planner and an executor. Price their individual model
IDs when reported. A combined Orchestrator ID has no single token rate.
[Antigravity models](https://antigravity.google/docs/models)

These estimates use Standard Gemini Developer API rates and Google Cloud's
global on-demand partner-model rates, checked on 2026-11-24. For GPT-OSS
120B, Google Cloud publishes one input rate, so the estimate uses it for
cache reads too. Antigravity subscriptions and AI-credit overages have their
own billing terms. [Gemini API pricing](https://aistudio.google.com/docs/pricing) ·
[Google Cloud partner model pricing](https://cloud.google.com/model-garden/partner-models/pricing) ·
[Antigravity plans](https://antigravity.google/docs/plans)

On 2026-12-01 Carbon and Argon move to $4.00 input, $20.00 output and $0.20
cache read per million tokens. On 2027-01-01 Gemini 3.8 Flash moves to $1.50,
$7.50 and $0.15 respectively. Portway uses the configured rates when reading
stored usage, including earlier requests. Update the table when a comparison
should use the new rates.

If the config already contains a `[prices]` header, place these rows under it.

```toml
[prices]
"gemini-4-neon-low" = { input = 3.00, output = 15.00, cache_read = 0.15 }
"gemini-4-neon-medium" = { input = 3.00, output = 15.00, cache_read = 0.15 }
"gemini-4-neon-high" = { input = 3.00, output = 15.00, cache_read = 0.15 }
"gemini-4-neon-xhigh" = { input = 3.00, output = 15.00, cache_read = 0.15 }

# Introductory rates through November 30, 2026.
"gemini-4-carbon-low" = { input = 2.00, output = 10.00, cache_read = 0.10 }
"gemini-4-carbon-medium" = { input = 2.00, output = 10.00, cache_read = 0.10 }
"gemini-4-carbon-high" = { input = 2.00, output = 10.00, cache_read = 0.10 }
"gemini-4-argon-low" = { input = 2.00, output = 10.00, cache_read = 0.10 }
"gemini-4-argon-medium" = { input = 2.00, output = 10.00, cache_read = 0.10 }
"gemini-4-argon-high" = { input = 2.00, output = 10.00, cache_read = 0.10 }

"gemini-4-hydrogen-low" = { input = 1.50, output = 7.50, cache_read = 0.075 }
"gemini-4-hydrogen-medium" = { input = 1.50, output = 7.50, cache_read = 0.075 }
"gemini-4-hydrogen-high" = { input = 1.50, output = 7.50, cache_read = 0.075 }
"gemini-4-hydrogen-xhigh" = { input = 1.50, output = 7.50, cache_read = 0.075 }
# Estimate for Sonar using the standard Gemini 4 Hydrogen rates.
"gemini-4-hydrogen-sonar" = { input = 1.50, output = 7.50, cache_read = 0.075 }

# Introductory rates through December 31, 2026.
"gemini-3.8-flash-low" = { input = 0.75, output = 3.75, cache_read = 0.075 }
"gemini-3.8-flash-medium" = { input = 0.75, output = 3.75, cache_read = 0.075 }
"gemini-3.8-flash-high" = { input = 0.75, output = 3.75, cache_read = 0.075 }

"gemini-3.5-flash-lite" = { input = 0.30, output = 2.50, cache_read = 0.03 }

"claude-opus-5-5-low" = { input = 4.00, output = 20.00, cache_read = 0.20, cache_write = 5.00, cache_write_5m = 5.00, cache_write_1h = 8.00 }
"claude-opus-5-5-medium" = { input = 4.00, output = 20.00, cache_read = 0.20, cache_write = 5.00, cache_write_5m = 5.00, cache_write_1h = 8.00 }
"claude-opus-5-5-high" = { input = 4.00, output = 20.00, cache_read = 0.20, cache_write = 5.00, cache_write_5m = 5.00, cache_write_1h = 8.00 }

"claude-sonnet-5-5-low" = { input = 2.00, output = 10.00, cache_read = 0.10, cache_write = 2.50, cache_write_5m = 2.50, cache_write_1h = 4.00 }
"claude-sonnet-5-5-medium" = { input = 2.00, output = 10.00, cache_read = 0.10, cache_write = 2.50, cache_write_5m = 2.50, cache_write_1h = 4.00 }
"claude-sonnet-5-5-high" = { input = 2.00, output = 10.00, cache_read = 0.10, cache_write = 2.50, cache_write_5m = 2.50, cache_write_1h = 4.00 }

# Google Cloud lists a single input rate for gpt-oss-120b.
"gpt-oss-120b-medium" = { input = 0.09, output = 0.36, cache_read = 0.09 }
```
