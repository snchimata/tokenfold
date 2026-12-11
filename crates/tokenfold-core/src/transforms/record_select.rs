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
    expired: &impl Fn() -> bool,
) -> Option<ReversibleTextPlan> {
    text_select::plan_with_checked(
        text,
        query,
        visible_budget,
        namespace,
        EvidenceProducer::RecordSelect,
        expired,
        |text, query, budget| text_select::select_units(text, query, budget, false, expired),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn record_deadline_during_planning_returns_no_partial_frame() {
        let filler = "inventory staff inspected ordinary shipments at the west dock\r\n";
        let input = format!(
            "Start of dispatch records\r\n{}Special escalation number is 4821\r\n{}End of dispatch records\r\n",
            filler.repeat(64),
            filler.repeat(64)
        );
        let query = "escalation number";
        let budget = input.len() / 5;
        let normal = plan_reversible(&input, query, budget, "sdk", &|| false).unwrap();
        assert!(String::from_utf8(normal.wire).unwrap().contains("4821"));
        assert!(!normal.originals.is_empty());

        let checks = Cell::new(0);
        let expired = || {
            checks.set(checks.get() + 1);
            checks.get() >= 12
        };
        assert!(plan_reversible(&input, query, budget, "sdk", &expired).is_none());
        assert_eq!(checks.get(), 12, "stop when cancellation is first observed");
    }
}
