use crate::Status;
use crate::report::{
    CompressionReport, SimulationWaste, TransformStatus, UnitReport, WasteIndicator,
};

const CATEGORIES: [(&str, &str); 9] = [
    ("json_minify", "json_whitespace"),
    ("json_field_fold", "repeated_json_fields"),
    ("scalar_array_fold", "sparse_scalar_arrays"),
    ("search_fold", "repeated_search_paths"),
    ("path_fold", "repeated_path_prefixes"),
    ("table_fold", "repeated_table_cells"),
    ("line_runs", "repeated_lines"),
    ("stanza_runs", "repeated_stanzas"),
    ("log_field_fold", "repeated_log_fields"),
];

pub(super) fn stage_waste(report: &CompressionReport) -> SimulationWaste {
    let mut waste = SimulationWaste::new();
    if report.status != Status::Compressed {
        return waste;
    }
    for stage in &report.transforms {
        if stage.status != TransformStatus::Applied || stage.saved_tokens == 0 {
            continue;
        }
        let Some(&(transform, category)) = CATEGORIES.iter().find(|(id, _)| *id == stage.id) else {
            continue;
        };
        // These are measured consecutive stages, not independent counterfactuals.
        let indicator = waste.entry(category).or_insert(WasteIndicator {
            transform,
            tokens_saved: 0,
        });
        indicator.tokens_saved += stage.saved_tokens as u64;
    }
    waste
}

pub(super) fn provider_waste(saved: usize, units: &[UnitReport]) -> Option<SimulationWaste> {
    if saved == 0 {
        return Some(SimulationWaste::new());
    }
    let mut verified = false;
    for unit in units
        .iter()
        .filter(|unit| unit.sha256_before != unit.sha256_after)
    {
        if unit.skip_reason.is_some()
            || unit.lossless_proof.as_deref() != Some("json_whitespace_only")
        {
            return None;
        }
        verified = true;
    }
    // Use the adopted envelope delta, not an addition of non-additive unit counts.
    verified.then(|| {
        SimulationWaste::from([(
            "json_whitespace",
            WasteIndicator {
                transform: "json_minify",
                tokens_saved: saved as u64,
            },
        )])
    })
}
