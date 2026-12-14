# tokencup-pricing

`PriceTable::bundled()` returns the offline catalog. `PriceTable::load` and
`save` read and write JSON. Use `merge_overrides` to replace complete rows by
model ID. A price row is an object with `input` and `output` rates in USD per
million tokens. The optional rates are `cache_read`, `cache_write`, and
`cache_write_1h`. An alias is a string containing the model ID of a price row
from the same vendor. Aliases use the current target rate after overrides.
A `null` row marks a recognized model with no published rate.

`lookup` returns the ID and price of the matching rate row. It tries exact
IDs, normalized IDs, then the longest vendor-scoped family prefix.
The harness supplies a default vendor for ambiguous bare IDs. Claude Code,
Antigravity and OpenCode can also report models from other vendors.

`Pricer` bills the disjoint token buckets provided by collectors. For context
tiers, the prompt size is fresh input plus cache reads and both cache-write
buckets. Above a threshold, its rates apply to the whole request. Missing
tier rates inherit the base rates. An omitted one-hour cache-write rate
defaults to 1.6 times the applicable five-minute write rate.

## Regenerate the bundled rates

From the repository root, fetch the current models.dev feed and regenerate
`data/prices.json` with the optional `net` feature.

```sh
cargo run -p tokencup-pricing --features net --example regenerate_prices
cargo test -p tokencup-pricing
```

To regenerate from a saved response, download the feed once and pass its path.

```sh
curl --fail --location https://models.dev/api.json --output models-dev.json
cargo run -p tokencup-pricing --example regenerate_prices -- models-dev.json
```

The generator uses the selected first-party providers in `src/models_dev.rs`
for API-equivalent usage estimates. It adds the harness-specific IDs from
`data/harness-models.json` when the feed has no exact rate for them.
`k3.1-pro` uses Moonshot's metered Kimi rate. `codex-auto-review` stays
unpriced until a rate is available. Refreshing this snapshot overwrites the
bundled rates. Keep local overrides in a separate file.

The `net` feature is disabled by default. It exposes the blocking
`fetch_models_dev()` function with rustls and a 15-second request timeout.
