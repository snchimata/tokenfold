//! Query-ranked selection of intact line records using the reversible text frame.

use super::json_prune::EvidenceProducer;
use super::text_select::{self, ReversibleTextPlan};

pub const TRANSFORM_ID: &str = "record_select";
pub const TRANSFORM_VERSION: &str = "1.0.0";

pub(crate) fn plan_reversible(
    text: &str,
    query: &str,
    visible_budget: usize,
    namespace: &str,
) -> Option<ReversibleTextPlan> {
    text_select::plan_with(
        text,
        query,
        visible_budget,
        namespace,
        EvidenceProducer::RecordSelect,
        |text, query, budget| text_select::select_units(text, query, budget, false),
    )
}
