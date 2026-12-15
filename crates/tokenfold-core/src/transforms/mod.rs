//! Transform implementations. Each submodule exposes a pure function over bytes/text; the
//! pipeline (`crate::pipeline`) owns all bookkeeping (token counts, `TransformReport`,
//! safety validation/rollback). Canonical IDs and ordering live in `crate::modes`.

pub(crate) mod config;
pub mod dense_paths;
pub mod diff;
#[cfg(feature = "html")]
pub(crate) mod html;
pub mod json;
pub mod json_dict;
pub mod json_fold;
pub(crate) mod json_numeric_summary;
pub mod json_prune;
pub mod json_string_offload;
pub mod log_fold;
pub(crate) mod log_select;
pub mod logs;
pub(crate) mod mixed;
pub mod pip;
pub mod progress;
pub mod record_select;
pub mod redaction;
pub(crate) mod runs;
pub mod rust_diagnostics;
pub(crate) mod scalar_array;
pub mod schema;
pub mod search;
pub(crate) mod signals;
pub(crate) mod table;
pub(crate) mod terminal;
pub mod text_select;

pub use crate::modes::TransformId;
