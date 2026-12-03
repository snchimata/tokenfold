# tokenfold-learn

**Generate reviewable compression-policy suggestions from Tokenfold usage reports.**

`tokenfold-learn` is a small Rust library that analyzes caller-supplied ledger
records and proposes policy changes. It performs no file or network I/O, does
not edit configuration, and never silently applies a recommendation.

```sh
cargo add tokenfold-learn tokenfold-core
```

## Quick start

```rust
use tokenfold_learn::propose_policy_changes;

let proposals = propose_policy_changes(&[]);
assert!(proposals.is_empty()); // No evidence, no recommendation.
```

Pass `tokenfold_core::stats::LedgerRecord` values from your own reporting
pipeline. Currently, the library considers compressed records, groups by preset,
and can suggest testing `balanced` when at least five `conservative` sessions
average less than 15% savings. A suggestion is not a performance guarantee;
review it against your workload before changing policy.

## Documentation

[Rust API](https://docs.rs/tokenfold-learn) · [Tokenfold overview](https://github.com/snchimata/tokenfold) · [License](https://github.com/snchimata/tokenfold/blob/main/LICENSE)
