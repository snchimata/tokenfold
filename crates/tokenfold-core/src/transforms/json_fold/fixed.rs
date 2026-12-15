//! Ordered dense rows can share a scalar once instead of repeating it in every row.

use serde_json::{Value, json};

use super::sparse::{FIXED_V1, MAX_COLUMNS, SHAPES};
use super::{COLS, MIN_ROWS, ROWS};
use crate::transforms::json::write_json_checked;

pub(super) fn fold(
    items: &mut [Value],
    cols: &[String],
    expired: &mut impl FnMut() -> bool,
) -> Option<Value> {
    if items.len() < MIN_ROWS || cols.len() > MAX_COLUMNS || expired() {
        return None;
    }
    let first = items[0].as_object()?;
    let mut fixed: Vec<_> = first
        .values()
        .map(|v| !v.is_array() && !v.is_object())
        .collect();
    for item in &items[1..] {
        if expired() || !fixed.contains(&true) {
            return None;
        }
        for ((keep, base), cell) in fixed
            .iter_mut()
            .zip(first.values())
            .zip(item.as_object()?.values())
        {
            if expired() {
                return None;
            }
            // JSON number equality alone would conflate -0.0 and 0.0.
            *keep = *keep
                && cell == base
                && cell.as_f64().map(f64::to_bits) == base.as_f64().map(f64::to_bits);
        }
    }
    let mut positions = Vec::new();
    let mut shared = serde_json::Map::new();
    let mut varying = Vec::new();
    let mut removed = 0;
    for (index, cell) in first.values().enumerate() {
        if fixed[index] && !cols[index].starts_with("__tf_") {
            removed += write_json_checked(cell, &mut *expired).ok()??.len() + 1;
            positions.push(index);
            shared.insert(cols[index].clone(), cell.clone());
        } else {
            fixed[index] = false;
            varying.push(&cols[index]);
        }
    }
    if positions.is_empty() {
        return None;
    }
    // An all-constant row loses only width - 1 commas, leaving an empty array.
    removed -= usize::from(varying.is_empty());
    let shape = json!({ (FIXED_V1): shared, "positions": positions });
    let overhead = SHAPES.len() + 4 + write_json_checked(&shape, &mut *expired).ok()??.len();
    if removed.checked_mul(items.len())? <= overhead {
        return None;
    }

    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        if expired() {
            return None;
        }
        let fields = item.as_object_mut().expect("ordered columns checked");
        let cells = fields
            .values_mut()
            .zip(&fixed)
            .filter(|(_, shared)| !**shared)
            .map(|(cell, _)| cell.take())
            .collect();
        rows.push(Value::Array(cells));
    }
    let mut frame = json!({ (SHAPES): shape, (COLS): varying });
    frame[ROWS] = Value::Array(rows);
    Some(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_only_exact_scalars_in_order() {
        let mut rows: Vec<_> = (0..20)
            .map(|i| {
                json!({
                    "key":i, "state":"same\nvalue", "sign":if i == 0 {-0.0} else {0.0},
                    "list":[true], "done":null
                })
            })
            .collect();
        let original = serde_json::to_vec(&rows).unwrap();
        let cols = rows[0]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let frame = fold(&mut rows, &cols, &mut || false).unwrap();
        assert_eq!(
            frame[SHAPES],
            json!({"all_rows_v1":{"state":"same\nvalue","done":null},"positions":[1,4]})
        );
        assert_eq!(frame[ROWS][1], json!([1, 0.0, [true]]));
        assert_eq!(
            super::super::unfold_json(&serde_json::to_vec(&frame).unwrap()).unwrap(),
            original
        );
    }

    #[test]
    fn skips_unprofitable_rows_and_bounds_planning() {
        let cols = ["v".to_owned()];
        let mut rows = vec![json!({"v":1}); 2];
        let original = rows.clone();
        assert!(fold(&mut rows, &cols, &mut || false).is_none());
        assert_eq!(rows, original);
        rows.resize(64, rows[0].clone());
        let mut ticks = 0;
        assert!(
            fold(&mut rows, &cols, &mut || {
                ticks += 1;
                ticks > 5
            })
            .is_none()
        );
        let frame = fold(&mut rows, &cols, &mut || false).unwrap();
        assert_eq!(frame[ROWS], json!(vec![json!([]); 64]));
    }
}
