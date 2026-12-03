# tokenfold-rag

**Local BM25 retrieval for LLM context and caller-published evidence.**

`tokenfold-rag` provides deterministic pure-Rust BM25 retrieval. No embedding model,
vector database or network client is required.

```sh
cargo add tokenfold-rag
```

## Quick start

```rust
use tokenfold_rag::{Bm25Index, Chunk};

let chunks = vec![Chunk { id: "payments".into(), text: "Payments listens on port 8443.".into() }];
let index = Bm25Index::build(&chunks);
let results = index.retrieve("payments port", 1);
assert_eq!(results[0].id, "payments");
```

## Evidence and limits

`Bm25Index` ranks caller-provided chunks. `EvidenceIndex::build` accepts an explicit list
of hashes and a namespace from `tokenfold-core::RetrievalStore`; it does not enumerate the
store. Search rechecks authorization, expiry and deletion before returning evidence.
Duplicate publication hashes are indexed once. Rebuild after changes; the index is not a
durable publication registry.

The Tokenfold MCP server exposes optional evidence queries through `tokenfold_retrieve`.
The host must publish a version-1 manifest and configure its path, store root and allowed
namespaces. Entry, index, query, result-count and total response-content budgets are bounded.
No partial row is represented as a complete original.

`vector::embed` is explicitly unavailable and returns an error. BM25 lexical matching is
not a claim of semantic recall or live task-quality qualification.

## Documentation

[Rust API](https://docs.rs/tokenfold-rag) · [Tokenfold overview](https://github.com/snchimata/tokenfold) · [License](https://github.com/snchimata/tokenfold/blob/main/LICENSE)
