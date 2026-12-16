//! `json_field_fold` transform.
//!
//! Content-aware, **losslessly reversible** structural compression for generic JSON data
//! (`InputFormat::Json`). Where `json_minify` only removes whitespace, this transform removes
//! the dominant source of token waste in data-JSON: **repeated object keys**. An array of N
//! objects that all share the same keys emits each key N times; folding rewrites it to a
//! columnar form that emits each key exactly once.
//!
//! ```text
//! [ {"id":1,"role":"member"}, {"id":2,"role":"member"} ]
//!   -> {"__tf_cols__":["id","role"],"__tf_rows__":[[1,"member"],[2,"member"]]}
//! ```
//!
//! The fold is applied recursively (values are folded before their enclosing array is), so
//! nested arrays-of-objects fold too. It is a pure structural rewrite — every value is
//! preserved — so `unfold_json` reconstructs the original data exactly (as a `serde_json`
//! value; number *spelling* like `1e10` may be renormalized by re-serialization, but the
//! numeric value is unchanged). The pipeline gates adoption on that round-trip
//! (`round_trips`), so a fold that would ever lose data is rolled back rather than emitted.

use std::collections::{HashMap, HashSet};

use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::{Map, Value};

use super::scalar_array;

mod fixed;
mod sparse;

pub const FIXED_ID: &str = "json_fixed_columns";

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Columns {
    Legacy,
    Ordered,
    Fixed,
}

pub(crate) use sparse::{
    contains_bounded_frames, contains_bounded_frames_checked, is_sparse_frame,
};

/// Canonical transform id, as registered with the pipeline.
pub const TRANSFORM_ID: &str = "json_field_fold";

/// Semantic version of this transform's output behavior.
pub const TRANSFORM_VERSION: &str = "1.1.0";

/// Reserved keys marking a folded array. Chosen to be collision-unlikely in real data; any
/// actual collision is caught by the pipeline's round-trip safety gate, never corrupts data.
const COLS: &str = "__tf_cols__";
const ROWS: &str = "__tf_rows__";

/// Minimum array length worth folding. Below this the `{cols,rows}` framing overhead can
/// exceed the saved keys; the pipeline also rolls back any net regression, so this is only a
/// cheap early-out, not the correctness boundary.
const MIN_ROWS: usize = 2;

#[derive(Debug, thiserror::Error)]
pub enum JsonFoldError {
    #[error("invalid json: {0}")]
    Invalid(#[from] serde_json::Error),
}

/// Folds arrays of homogeneous objects in `input` into columnar `{__tf_cols__, __tf_rows__}`
/// form. No-op-safe: empty input returns empty; input with no foldable arrays returns a
/// (compact) re-serialization with the same data.
pub fn fold_json(input: &[u8]) -> Result<Vec<u8>, JsonFoldError> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_slice(input)?;
    let folded =
        fold_value(value, Columns::Legacy, &mut || false).expect("unbounded fold cannot expire");
    Ok(serde_json::to_vec(&folded)?)
}

/// Cancel at the parse, rewrite or serialization stage instead of returning a partial frame.
pub(crate) fn fold_json_checked(
    input: &[u8],
    expired: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, JsonFoldError> {
    fold_columns_checked(input, Columns::Legacy, expired)
}

pub(crate) fn fold_columns_checked(
    input: &[u8],
    layout: Columns,
    mut cancel: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>, JsonFoldError> {
    // A cancelled layout may have already moved cells out of its input.
    let mut cancelled = false;
    let mut expired = || {
        cancelled = cancelled || cancel();
        cancelled
    };
    if input.is_empty() {
        return Ok((!expired()).then(Vec::new));
    }
    if layout != Columns::Legacy && input.len() > crate::sdk::MAX_RESTORE_BYTES {
        return Ok((!expired()).then(|| input.to_vec()));
    }
    let Some(value) = super::json::parse_json_checked(input, &mut expired)? else {
        return Ok(None);
    };
    let Some(folded) = fold_value(value, layout, &mut expired) else {
        return Ok(None);
    };
    Ok(super::json::write_json_checked(&folded, expired)?)
}

/// Inverse of [`fold_json`]: expands every `{__tf_cols__, __tf_rows__}` node back into an
/// array of objects. This is the reversible half that makes the transform safe.
pub fn unfold_json(input: &[u8]) -> Result<Vec<u8>, JsonFoldError> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_slice(input)?;
    if contains_bounded_frames(&value) {
        let value = crate::safety::parse_unambiguous_json(input)?;
        return super::json::write_json_limited(
            &Unfolded(&value, &|| false),
            crate::sdk::MAX_RESTORE_BYTES,
        )?
        .ok_or_else(|| {
            <serde_json::Error as serde::ser::Error>::custom(
                "restored folded JSON exceeds the byte limit",
            )
            .into()
        });
    }
    let unfolded = unfold_value(&value);
    Ok(serde_json::to_vec(&unfolded)?)
}

pub(crate) fn unfold_json_limited(
    input: &[u8],
    max_bytes: usize,
) -> serde_json::Result<Option<Vec<u8>>> {
    let value = serde_json::from_slice(input)?;
    super::json::write_json_limited(&Unfolded(&value, &|| false), max_bytes)
}

pub(crate) fn unfold_json_limited_checked(
    input: &[u8],
    max_bytes: usize,
    mut expired: impl FnMut() -> bool,
) -> serde_json::Result<Option<Vec<u8>>> {
    let Some(value) = super::json::parse_json_checked(input, &mut expired)? else {
        return Ok(None);
    };
    let clock = std::cell::RefCell::new(expired);
    let check = || (clock.borrow_mut())();
    let result =
        super::json::write_json_limited_checked(&Unfolded(&value, &check), max_bytes, &check);
    if check() { Ok(None) } else { result }
}

struct Unfolded<'a>(&'a Value, &'a dyn Fn() -> bool);

impl Serialize for Unfolded<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::Error as _;

        let expired = self.1;
        if expired() {
            return Err(S::Error::custom("folded JSON decode deadline"));
        }
        match self.0 {
            Value::Object(fields) => {
                if scalar_array::is_frame(fields) {
                    let frame = scalar_array::Frame::read(fields, &mut || expired())
                        .ok_or_else(|| S::Error::custom("invalid scalar array frame"))?;
                    let mut seq = serializer.serialize_seq(Some(frame.items))?;
                    for (value, count) in frame.runs {
                        for _ in 0..count {
                            seq.serialize_element(&Unfolded(value, expired))?;
                        }
                    }
                    return seq.end();
                }
                if is_sparse_frame(fields) {
                    let frame = sparse::Frame::read(fields, &mut || expired())
                        .ok_or_else(|| S::Error::custom("invalid sparse JSON column frame"))?;
                    let mut seq = serializer.serialize_seq(Some(frame.rows.len()))?;
                    for row in frame.rows {
                        let (columns, row) = frame.row(row).expect("sparse row validated");
                        seq.serialize_element(&UnfoldedRow {
                            columns,
                            row,
                            expired,
                        })?;
                    }
                    return seq.end();
                }
                if let Some((cols, rows)) = frame_parts(fields)
                    && rows.iter().all(|row| {
                        !expired() && row.as_array().is_some_and(|v| v.len() == cols.len())
                    })
                    && let Some(names) = cols
                        .iter()
                        .map(|col| (!expired()).then(|| col.as_str()).flatten())
                        .collect::<Option<Vec<_>>>()
                {
                    // Legacy JSON objects keep the first key position and the last cell.
                    let mut indices = HashMap::new();
                    let mut order = Vec::new();
                    for (i, name) in names.into_iter().enumerate() {
                        if expired() {
                            return Err(S::Error::custom("column decode deadline"));
                        }
                        if !indices.contains_key(name) {
                            order.push(name);
                        }
                        indices.insert(name, i);
                    }
                    let mut columns = Vec::with_capacity(order.len());
                    for name in order {
                        if expired() {
                            return Err(S::Error::custom("column decode deadline"));
                        }
                        columns.push((name, sparse::Cell::Inline(indices[name])));
                    }
                    let mut seq = serializer.serialize_seq(Some(rows.len()))?;
                    for row in rows {
                        seq.serialize_element(&UnfoldedRow {
                            columns: &columns,
                            row: row.as_array().expect("validated row"),
                            expired,
                        })?;
                    }
                    return seq.end();
                }
                if expired() {
                    return Err(S::Error::custom("column decode deadline"));
                }
                let mut map = serializer.serialize_map(Some(fields.len()))?;
                for (key, value) in fields {
                    map.serialize_entry(key, &Unfolded(value, expired))?;
                }
                map.end()
            }
            Value::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for value in items {
                    seq.serialize_element(&Unfolded(value, expired))?;
                }
                seq.end()
            }
            _ => self.0.serialize(serializer),
        }
    }
}

struct UnfoldedRow<'a> {
    columns: &'a [sparse::Column<'a>],
    row: &'a [Value],
    expired: &'a dyn Fn() -> bool,
}

impl Serialize for UnfoldedRow<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.columns.len()))?;
        for &(name, cell) in self.columns {
            map.serialize_entry(name, &Unfolded(cell.get(self.row), self.expired))?;
        }
        map.end()
    }
}

/// True iff unfolding `after` reproduces `before` exactly (as JSON values). The pipeline's
/// safety gate for this transform — folding is only adopted when this holds.
pub fn round_trips(before: &[u8], after: &[u8]) -> bool {
    let (Ok(before_v), Ok(after_v)) = (
        serde_json::from_slice::<Value>(before),
        crate::safety::parse_unambiguous_json(after),
    ) else {
        return false;
    };
    if contains_bounded_frames(&after_v) {
        matches_unfolded(&before_v, &after_v, false, &mut || false)
    } else {
        unfold_value(&after_v) == before_v
    }
}

/// Verify the inverse without building a third (expanded) JSON tree.
pub(crate) fn round_trips_checked(
    before: &[u8],
    after: &[u8],
    literal: bool,
    mut expired: impl FnMut() -> bool,
) -> bool {
    use super::json::{parse_json_checked, strip_whitespace, write_json_checked};
    use crate::codec::contains_folded_frame_checked;
    use crate::safety::{parse_unambiguous_json_checked, validated_json_matches_minified};

    let original = if literal {
        parse_unambiguous_json_checked(before, &mut expired)
    } else {
        parse_json_checked(before, &mut expired)
    };
    let Ok(Some(original)) = original else {
        return false;
    };
    if literal && contains_folded_frame_checked(&original, &mut expired) != Some(false) {
        return false;
    }
    let Ok(Some(candidate)) = parse_unambiguous_json_checked(after, &mut expired) else {
        return false;
    };
    if literal {
        match contains_folded_frame_checked(&candidate, &mut expired) {
            None => return false,
            Some(false) => {
                // A document without framing is decoded by minifying its wire bytes.
                return strip_whitespace(after, &mut expired).is_some_and(|decoded| {
                    validated_json_matches_minified(before, &decoded, expired)
                });
            }
            Some(true) => {}
        }
    }
    if !matches_unfolded(&original, &candidate, literal, &mut expired) {
        return false;
    }
    drop(candidate);
    // Strict matching also compared object order and numeric spelling of the two trees.
    // Check the source wire against that canonical serialization to catch literal changes.
    !expired()
        && (!literal
            || write_json_checked(&original, &mut expired).is_ok_and(|written| {
                written.is_some_and(|decoded| {
                    validated_json_matches_minified(before, &decoded, expired)
                })
            }))
}

fn matches_unfolded(
    original: &Value,
    candidate: &Value,
    literal: bool,
    expired: &mut impl FnMut() -> bool,
) -> bool {
    if expired() {
        return false;
    }
    if let Some(fields) = candidate
        .as_object()
        .filter(|fields| scalar_array::is_frame(fields))
    {
        let Some(frame) = scalar_array::Frame::read(fields, expired) else {
            return false;
        };
        let Some(items) = original
            .as_array()
            .filter(|items| items.len() == frame.items)
        else {
            return false;
        };
        return items
            .iter()
            .zip(
                frame
                    .runs
                    .into_iter()
                    .flat_map(|(value, count)| std::iter::repeat_n(value, count)),
            )
            .all(|(original, value)| matches_unfolded(original, value, literal, expired));
    }
    if let Some(fields) = candidate
        .as_object()
        .filter(|fields| is_sparse_frame(fields))
    {
        let Some(frame) = sparse::Frame::read(fields, expired) else {
            return false;
        };
        let Some(source_rows) = original
            .as_array()
            .filter(|rows| rows.len() == frame.rows.len())
        else {
            return false;
        };
        return source_rows.iter().zip(frame.rows).all(|(source, row)| {
            let (columns, cells) = frame.row(row).expect("sparse row validated");
            let Some(fields) = source.as_object().filter(|o| o.len() == columns.len()) else {
                return false;
            };
            let mut ordered = fields.iter();
            columns.iter().all(|(name, cell)| {
                let cell = cell.get(cells);
                let value = if literal {
                    ordered
                        .next()
                        .filter(|(key, _)| key.as_str() == *name)
                        .map(|(_, v)| v)
                } else {
                    fields.get(*name)
                };
                value.is_some_and(|value| matches_unfolded(value, cell, literal, expired))
            })
        });
    }
    if let Some((cols, rows)) = candidate.as_object().and_then(frame_parts)
        && cols.iter().all(|col| !expired() && col.is_string())
        && rows
            .iter()
            .all(|row| !expired() && row.as_array().is_some_and(|row| row.len() == cols.len()))
    {
        let Some(source_rows) = original
            .as_array()
            .filter(|source| source.len() == rows.len())
        else {
            return false;
        };
        let mut seen = HashSet::with_capacity(cols.len());
        if !cols
            .iter()
            .all(|col| !expired() && seen.insert(col.as_str().expect("column checked")))
        {
            return false;
        }
        return source_rows.iter().zip(rows).all(|(source, row)| {
            if expired() {
                return false;
            }
            let Some(source) = source.as_object().filter(|obj| obj.len() == cols.len()) else {
                return false;
            };
            let mut ordered = source.iter();
            cols.iter()
                .zip(row.as_array().expect("width checked"))
                .all(|(col, cell)| {
                    let key = col.as_str().expect("column checked");
                    let value = if literal {
                        ordered
                            .next()
                            .filter(|(actual, _)| *actual == key)
                            .map(|(_, value)| value)
                    } else {
                        source.get(key)
                    };
                    value.is_some_and(|value| matches_unfolded(value, cell, literal, expired))
                })
        });
    }
    match (original, candidate) {
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(a, b)| matches_unfolded(a, b, literal, expired))
        }
        (Value::Object(left), Value::Object(right)) if literal => {
            left.len() == right.len()
                && left.iter().zip(right).all(|((key, a), (other, b))| {
                    key == other && matches_unfolded(a, b, literal, expired)
                })
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, a)| {
                    right
                        .get(key)
                        .is_some_and(|b| matches_unfolded(a, b, literal, expired))
                })
        }
        (Value::String(left), Value::String(right)) => {
            left.len() == right.len()
                && left
                    .as_bytes()
                    .chunks(4096)
                    .zip(right.as_bytes().chunks(4096))
                    .all(|(a, b)| !expired() && a == b)
        }
        (Value::Number(left), Value::Number(right)) if literal => {
            // The public decoder reserializes once before unfolding the columns.
            serde_json::from_str::<serde_json::Number>(&right.to_string())
                .is_ok_and(|decoded| decoded.to_string() == left.to_string())
        }
        _ => original == candidate,
    }
}

fn fold_value(value: Value, layout: Columns, expired: &mut impl FnMut() -> bool) -> Option<Value> {
    if expired() {
        return None;
    }
    Some(match value {
        Value::Array(mut items) => {
            for item in &mut items {
                *item = fold_value(item.take(), layout, expired)?;
            }
            let sparse = layout != Columns::Legacy;
            let Some(cols) = array_columns(&items, sparse, expired) else {
                if sparse && let Some(layout) = sparse::Layout::plan(&items, expired) {
                    return layout.encode(items, expired);
                }
                return (!expired()).then_some(Value::Array(items));
            };
            if layout == Columns::Fixed
                && let Some(frame) = fixed::fold(&mut items, &cols, expired)
            {
                return Some(frame);
            }
            let mut rows = Vec::with_capacity(items.len());
            for item in items {
                let Value::Object(mut obj) = item else {
                    unreachable!("columns already checked");
                };
                let mut values = Vec::with_capacity(cols.len());
                for col in &cols {
                    if expired() {
                        return None;
                    }
                    values.push(obj.remove(col).expect("column already checked"));
                }
                rows.push(Value::Array(values));
            }
            let mut folded = Map::new();
            folded.insert(
                COLS.to_string(),
                Value::Array(cols.into_iter().map(Value::String).collect()),
            );
            folded.insert(ROWS.to_string(), Value::Array(rows));
            Value::Object(folded)
        }
        Value::Object(mut map) => {
            for val in map.values_mut() {
                *val = fold_value(val.take(), layout, expired)?;
            }
            Value::Object(map)
        }
        _ => value,
    })
}

/// Returns the column names if `items` is a foldable array (>= MIN_ROWS objects sharing the
/// same key set, none empty, none already using the reserved markers), else `None`.
fn array_columns(
    items: &[Value],
    ordered: bool,
    expired: &mut impl FnMut() -> bool,
) -> Option<Vec<String>> {
    if items.len() < MIN_ROWS {
        return None;
    }
    let first = items[0].as_object()?;
    if first.is_empty() || first.contains_key(COLS) || first.contains_key(ROWS) {
        return None;
    }
    // Column order is the first object's key order; membership is a set check so objects that
    // carry the same keys in a different order still fold (values are placed by key, so this
    // stays lossless).
    let mut cols = Vec::with_capacity(first.len());
    for key in first.keys() {
        if expired() {
            return None;
        }
        cols.push(key.clone());
    }
    for item in items {
        let obj = item.as_object()?;
        if obj.len() != cols.len() {
            return None;
        }
        let compatible = if ordered {
            obj.keys()
                .zip(&cols)
                .all(|(actual, col)| !expired() && actual == col)
        } else {
            cols.iter().all(|k| !expired() && obj.contains_key(k))
        };
        if !compatible {
            return None;
        }
    }
    Some(cols)
}

fn unfold_value(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            if let Some(arr) = try_unfold_node(map) {
                arr
            } else {
                let mut out = Map::new();
                for (k, val) in map {
                    out.insert(k.clone(), unfold_value(val));
                }
                Value::Object(out)
            }
        }
        Value::Array(items) => Value::Array(items.iter().map(unfold_value).collect()),
        _ => v.clone(),
    }
}

/// Expands one `{__tf_cols__, __tf_rows__}` node back to an array of objects, or `None` if
/// `map` isn't a well-formed folded node (wrong keys, wrong types, or a row whose width
/// doesn't match the column count — all of which mean it's real data, not our framing).
fn frame_parts(map: &Map<String, Value>) -> Option<(&[Value], &[Value])> {
    if map.len() != 2 {
        return None;
    }
    let cols = map.get(COLS)?.as_array()?;
    let rows = map.get(ROWS)?.as_array()?;
    Some((cols, rows))
}

/// The mixed codec accepts only well-formed column frames, not legacy dictionary
/// frames or the standalone JSON decoder's permissive duplicate-column fallback.
pub(crate) fn checked_column_frames(
    value: &Value,
    mut expired: impl FnMut() -> bool,
) -> Option<bool> {
    fn walk(value: &Value, found: &mut bool, expired: &mut impl FnMut() -> bool) -> bool {
        if expired() {
            return false;
        }
        match value {
            Value::Object(fields) => {
                if is_sparse_frame(fields) {
                    if sparse::Frame::read(fields, expired).is_none() {
                        return false;
                    }
                    *found = true;
                } else if fields.len() == 2 {
                    if fields.contains_key("__tf_dict__") && fields.contains_key("__tf_data__") {
                        return false;
                    }
                    if fields.contains_key(COLS) && fields.contains_key(ROWS) {
                        let Some((cols, rows)) = frame_parts(fields) else {
                            return false;
                        };
                        let mut names = HashSet::with_capacity(cols.len());
                        if cols.is_empty()
                            || rows.len() < MIN_ROWS
                            || cols.iter().any(|name| {
                                expired() || !name.as_str().is_some_and(|name| names.insert(name))
                            })
                            || rows.iter().any(|row| {
                                expired()
                                    || row.as_array().is_none_or(|cells| cells.len() != cols.len())
                            })
                        {
                            return false;
                        }
                        *found = true;
                    }
                }
                fields.values().all(|child| walk(child, found, expired))
            }
            Value::Array(items) => items.iter().all(|child| walk(child, found, expired)),
            _ => true,
        }
    }
    let mut found = false;
    let valid = walk(value, &mut found, &mut expired);
    (!expired()).then_some(valid && found)
}

fn try_unfold_node(map: &Map<String, Value>) -> Option<Value> {
    let (cols, rows) = frame_parts(map)?;
    let col_names: Vec<&str> = cols.iter().map(|c| c.as_str()).collect::<Option<_>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let vals = row.as_array()?;
        if vals.len() != col_names.len() {
            return None;
        }
        let mut obj = Map::new();
        for (name, val) in col_names.iter().zip(vals) {
            obj.insert((*name).to_string(), unfold_value(val));
        }
        out.push(Value::Object(obj));
    }
    Some(Value::Array(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(b: &[u8]) -> Value {
        serde_json::from_slice(b).unwrap()
    }

    #[test]
    fn new_sparse_frames_refuse_invalid_order_sentinels_and_ragged_rows() {
        for bytes in [
            br#"{"__tf_cols__":["a","b"],"__tf_shapes__":[[0,0]],"__tf_rows__":[[0,1,2],[0,3,4]]}"#
                .as_slice(),
            br#"{"__tf_cols__":["a","b"],"__tf_shapes__":[[0,-2]],"__tf_rows__":[[0,1],[0,2]]}"#,
            br#"{"__tf_cols__":["a","b"],"__tf_shapes__":[[1,-1]],"__tf_rows__":[[0,1],[0,2]]}"#,
            br#"{"__tf_cols__":["a","b"],"__tf_shapes__":[[0,-1]],"__tf_rows__":[[0],[0,2]]}"#,
            br#"{"__tf_cols__":["a","b"],"__tf_shapes__":[[0,-1]],"__tf_rows__":[[99,1],[0,2]]}"#,
            br#"{"__tf_cols__":["a","b"],"__tf_shapes__":[[0,1]],"__tf_shapes__":[[0,-1]],"__tf_rows__":[[0,1],[0,2]]}"#,
        ] {
            assert!(
                unfold_json(bytes).is_err(),
                "{}",
                String::from_utf8_lossy(bytes)
            );
            assert!(crate::decode(bytes, crate::DecodeFormat::Json).is_err());
        }
    }

    #[test]
    fn fixed_columns_restore_order_and_exact_literals() {
        let frame = br#"{"__tf_cols__":["id","flags"],"__tf_shapes__":{"all_rows_v1":{"role":"a\"b","ratio":-0.0,"aux":null},"positions":[1,3,4]},"__tf_rows__":[[1,true],[2,false]]}"#;
        let expected = br#"[{"id":1,"role":"a\"b","flags":true,"ratio":-0.0,"aux":null},{"id":2,"role":"a\"b","flags":false,"ratio":-0.0,"aux":null}]"#;
        assert_eq!(
            crate::decode(frame, crate::DecodeFormat::Json).unwrap(),
            expected
        );
        assert!(round_trips_checked(expected, frame, true, || false));
        let changed = String::from_utf8_lossy(expected).replace("-0.0", "0.0");
        assert!(!round_trips_checked(
            changed.as_bytes(),
            frame,
            true,
            || false
        ));
        assert_eq!(checked_column_frames(&parse(frame), || false), Some(true));
        let constant = br#"{"__tf_cols__":[],"__tf_shapes__":{"all_rows_v1":{"a":false},"positions":[0]},"__tf_rows__":[[],[]]}"#;
        assert_eq!(
            unfold_json(constant).unwrap(),
            br#"[{"a":false},{"a":false}]"#
        );
    }

    #[test]
    fn fixed_columns_refuse_ambiguous_metadata_and_wrong_row_width() {
        for (shape, rows) in [
            (r#"{"fixed_v1":[[0,1]]}"#, "[[1],[2]]"),
            (r#"{"all_rows_v1":{},"positions":[]}"#, "[[1,2],[3,4]]"),
            (
                r#"{"all_rows_v1":{"c":1,"d":2},"positions":[1,0]}"#,
                "[[1,2],[3,4]]",
            ),
            (
                r#"{"all_rows_v1":{"c":1,"d":2},"positions":[1,1]}"#,
                "[[1,2],[3,4]]",
            ),
            (
                r#"{"all_rows_v1":{"c":1},"positions":[3]}"#,
                "[[1,2],[3,4]]",
            ),
            (
                r#"{"all_rows_v1":{"c":1},"positions":[-1]}"#,
                "[[1,2],[3,4]]",
            ),
            (
                r#"{"all_rows_v1":{"c":{}},"positions":[0]}"#,
                "[[1,2],[3,4]]",
            ),
            (
                r#"{"all_rows_v1":{"c":[]},"positions":[0]}"#,
                "[[1,2],[3,4]]",
            ),
            (
                r#"{"all_rows_v1":{"c":1},"positions":[0,1]}"#,
                "[[1,2],[3,4]]",
            ),
            (
                r#"{"all_rows_v1":{"c":1},"positions":[0],"extra":true}"#,
                "[[1,2],[3,4]]",
            ),
            (
                r#"{"all_rows_v1":{"c":1,"c":2},"positions":[0]}"#,
                "[[1,2],[3,4]]",
            ),
            (
                r#"{"all_rows_v1":{"a":1},"positions":[0]}"#,
                "[[1,2],[3,4]]",
            ),
            (
                r#"{"all_rows_v1":{"__tf_ref__":1},"positions":[0]}"#,
                "[[1,2],[3,4]]",
            ),
            (r#"{"all_rows_v1":{"c":1},"positions":[0]}"#, "[[1],[2,3]]"),
            (
                r#"{"all_rows_v1":{"c":1},"positions":[0]}"#,
                "[[1,2],[3,4,5]]",
            ),
        ] {
            let frame = format!(
                r#"{{"__tf_cols__":["a","b"],"__tf_shapes__":{shape},"__tf_rows__":{rows}}}"#
            );
            assert!(
                crate::decode(frame.as_bytes(), crate::DecodeFormat::Json).is_err(),
                "{frame}"
            );
        }
    }

    #[test]
    fn fixed_columns_bound_constant_expansion_and_honor_deadlines() {
        let frame = serde_json::json!({
            (COLS): [],
            (sparse::SHAPES): {"all_rows_v1":{"a":"a".repeat(4096)},"positions":[0]},
            (ROWS): vec![Vec::<Value>::new(); 2048],
        });
        let bytes = serde_json::to_vec(&frame).unwrap();
        assert!(crate::decode(&bytes, crate::DecodeFormat::Json).is_err());
        assert_eq!(
            unfold_json_limited_checked(&bytes, bytes.len(), || false).unwrap(),
            None
        );
        let mut ticks = 0;
        assert_eq!(
            checked_column_frames(&frame, || {
                ticks += 1;
                ticks > 10
            }),
            None
        );
    }

    #[test]
    fn sparse_expansion_respects_size_and_time_limits() {
        let columns = "repeated-column-name".repeat(256);
        let rows = vec![serde_json::json!([0, 42]); 20];
        let frame = serde_json::json!({
            (COLS):[columns], (sparse::SHAPES):[[0]], (ROWS):rows
        })
        .to_string();
        assert_eq!(
            unfold_json_limited_checked(frame.as_bytes(), frame.len(), || false).unwrap(),
            None
        );
        assert_eq!(
            unfold_json_limited_checked(frame.as_bytes(), 1024 * 1024, || true).unwrap(),
            None
        );
    }

    #[test]
    fn timed_toon_proof_obeys_the_public_sparse_inverse_limit() {
        let frame = serde_json::json!({
            (COLS): ["a".repeat(4096)],
            (sparse::SHAPES): [[0]],
            (ROWS): vec![[0, 0]; 2048],
        });
        assert!(crate::decode(frame.to_string().as_bytes(), crate::DecodeFormat::Json).is_err());
        assert!(crate::codec::toon_literal_json(&frame, Some(&mut || false)).is_err());
        assert_eq!(
            crate::codec::toon_literal_json(&frame, Some(&mut || true)).unwrap(),
            None
        );
    }

    #[test]
    fn checked_unfold_proof_preserves_literal_and_legacy_requirements() {
        let nested = br#"[ {"id":1,"data":[{"n":1},{"n":2}]}, {"id":2,"data":[{"n":3},{"n":4}]} ]"#;
        let nested_frame = fold_json(nested).unwrap();
        for (before, after, legacy, literal) in [
            (nested.as_slice(), nested_frame.as_slice(), true, true),
            (
                br#"[{"a":1,"b":2},{"b":3,"a":4}]"#,
                br#"{"__tf_cols__":["a","b"],"__tf_rows__":[[1,2],[4,3]]}"#,
                true,
                false,
            ),
            (
                br#"[{"n":-0.0},{"n":1}]"#,
                br#"{"__tf_cols__":["n"],"__tf_rows__":[[0.0],[1]]}"#,
                true,
                false,
            ),
            (
                br#"[{"n":1e0},{"n":2}]"#,
                br#"{"__tf_cols__":["n"],"__tf_rows__":[[1.0],[2]]}"#,
                true,
                false,
            ),
            (
                br#"[{"text":"\u0061"},{"text":"b"}]"#,
                br#"{"__tf_cols__":["text"],"__tf_rows__":[["a"],["b"]]}"#,
                true,
                false,
            ),
            (
                br#"[{"n":0,"n":1},{"n":2}]"#,
                br#"{"__tf_cols__":["n"],"__tf_rows__":[[1],[2]]}"#,
                true,
                false,
            ),
            (
                br#"[{"a":1,"b":2}]"#,
                br#"{"__tf_cols__":["a","a"],"__tf_rows__":[[1,1]]}"#,
                false,
                false,
            ),
            (
                br#"[{"a":1,"b":2}]"#,
                br#"{"__tf_cols__":["a","b"],"__tf_rows__":[[1]]}"#,
                false,
                false,
            ),
            (br#"{ "n":1e0 }"#, br#"{"n":1e0}"#, true, true),
            (br#"{"n": 1 2}"#, br#"{"n":12}"#, false, false),
            (
                br#"{"__tf_data__":[1],"__tf_dict__":[]}"#,
                br#"{"__tf_data__":[1],"__tf_dict__":[]}"#,
                true,
                false,
            ),
        ] {
            assert_eq!(
                round_trips_checked(before, after, false, || false),
                legacy,
                "{before:?}"
            );
            assert_eq!(
                round_trips_checked(before, after, true, || false),
                literal,
                "{before:?}"
            );
        }

        let mut polls = 0usize;
        assert!(round_trips_checked(nested, &nested_frame, true, || {
            polls += 1;
            false
        }));
        for cutoff in [1, polls / 2, polls] {
            let mut remaining = cutoff;
            assert!(!round_trips_checked(nested, &nested_frame, true, || {
                remaining = remaining.saturating_sub(1);
                remaining == 0
            }));
        }
    }

    #[test]
    fn fixed_columns_reject_duplicate_keys_in_the_inverse_proof() {
        let original = br#"[{"a":1},{"a":1}]"#;
        let candidate = br#"{"__tf_shapes__":{"all_rows_v1":{"a":0,"a":1},"positions":[0]},"__tf_cols__":[],"__tf_rows__":[[],[]]}"#;
        assert!(unfold_json(candidate).is_err());
        assert!(!round_trips_checked(original, candidate, true, || false));
        assert!(!round_trips(original, candidate));
    }

    #[test]
    fn fixed_columns_never_retry_partially_consumed_rows_after_a_cancellation_pulse() {
        let rows: Vec<_> = (0..6)
            .map(|id| serde_json::json!({"id":id,"region":"north-west hub"}))
            .collect();
        let input = serde_json::to_vec(&rows).unwrap();
        let mut polls = 0;
        let folded = fold_columns_checked(&input, Columns::Fixed, || {
            polls += 1;
            false
        })
        .unwrap()
        .unwrap();
        assert!(parse(&folded)["__tf_shapes__"]["all_rows_v1"].is_object());
        for cutoff in 1..=polls {
            let mut tick = 0;
            let result = fold_columns_checked(&input, Columns::Fixed, || {
                tick += 1;
                tick == cutoff
            })
            .unwrap();
            assert!(result.is_none(), "emitted after cancellation at {cutoff}");
        }
    }

    #[test]
    fn checked_fold_matches_the_unbounded_frame_or_discards_the_candidate() {
        let input = br#"[{"id":1,"entries":[{"name":"a"},{"name":"b"}]},{"id":2,"entries":[{"name":"c"},{"name":"d"}]}]"#;
        let mut polls = 0usize;
        let folded = fold_json_checked(input, || {
            polls += 1;
            false
        })
        .unwrap()
        .unwrap();
        assert_eq!(folded, fold_json(input).unwrap());
        assert!(round_trips(input, &folded));
        for cutoff in 1..=polls {
            let mut remaining = cutoff;
            assert!(
                fold_json_checked(input, || {
                    remaining = remaining.saturating_sub(1);
                    remaining == 0
                })
                .unwrap()
                .is_none(),
                "emitted a candidate after poll {cutoff}"
            );
        }
    }

    #[test]
    fn folds_homogeneous_array_and_removes_repeated_keys() {
        let input = br#"[{"id":1,"role":"member"},{"id":2,"role":"member"}]"#;
        let out = fold_json(input).unwrap();
        let s = String::from_utf8(out.clone()).unwrap();
        assert!(s.contains("__tf_cols__"), "expected folded form, got {s}");
        // "role" appears once as a column, not once per row.
        assert_eq!(s.matches("role").count(), 1);
        // and it round-trips
        assert!(round_trips(input, &out));
        assert_eq!(
            fold_columns_checked(input, Columns::Ordered, || false).unwrap(),
            Some(out)
        );
    }

    #[test]
    fn fold_then_unfold_reproduces_original_value() {
        let input = br#"{"count":2,"results":[{"a":1,"b":2},{"a":3,"b":4}]}"#;
        let folded = fold_json(input).unwrap();
        let unfolded = unfold_json(&folded).unwrap();
        assert_eq!(parse(&unfolded), parse(input));
    }

    #[test]
    fn nested_arrays_of_objects_fold_too() {
        let input = br#"{"groups":[{"users":[{"id":1},{"id":2}]},{"users":[{"id":3},{"id":4}]}]}"#;
        let out = fold_json(input).unwrap();
        assert!(round_trips(input, &out));
        // both the outer "groups" array and each inner "users" array are homogeneous → folded.
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("__tf_cols__"));
    }

    #[test]
    fn heterogeneous_array_is_left_alone() {
        // different key sets → not foldable, must stay a plain array (still round-trips).
        let input = br#"[{"a":1},{"b":2}]"#;
        let out = fold_json(input).unwrap();
        assert_eq!(parse(&out), parse(input));
        assert!(!String::from_utf8(out).unwrap().contains("__tf_cols__"));
    }

    #[test]
    fn array_of_non_objects_is_left_alone() {
        let input = br#"[1,2,3,4]"#;
        let out = fold_json(input).unwrap();
        assert_eq!(parse(&out), parse(input));
    }

    #[test]
    fn single_object_array_is_not_folded() {
        let input = br#"[{"a":1,"b":2}]"#;
        let out = fold_json(input).unwrap();
        assert!(!String::from_utf8(out).unwrap().contains("__tf_cols__"));
    }

    #[test]
    fn same_keys_different_order_still_folds_losslessly() {
        let input = br#"[{"a":1,"b":2},{"b":4,"a":3}]"#;
        let out = fold_json(input).unwrap();
        assert!(round_trips(input, &out));
    }

    #[test]
    fn source_data_using_reserved_markers_does_not_round_trip_falsely() {
        // If real data already looks like our framing, folding must not silently corrupt it.
        // Here the array isn't foldable anyway; the point is unfold doesn't misread real data
        // that happens to be a genuine 2-key object with other names.
        let input = br#"{"__tf_cols__":["x"],"__tf_rows__":[[1]]}"#;
        // This *is* a valid folded node shape; unfold would expand it. round_trips guards the
        // pipeline: folding this input produces identical bytes (nothing foldable), and
        // unfold(after) != before, so the pipeline would not adopt a fold here.
        let folded = fold_json(input).unwrap();
        assert!(!round_trips(input, &folded));
    }

    #[test]
    fn empty_input_is_a_noop() {
        assert!(fold_json(b"").unwrap().is_empty());
        assert!(unfold_json(b"").unwrap().is_empty());
    }

    #[test]
    fn invalid_json_is_rejected() {
        assert!(fold_json(b"{not json").is_err());
    }

    #[test]
    fn numbers_and_nulls_survive_the_round_trip() {
        let input = br#"[{"n":1.5,"z":null,"b":true},{"n":2.5,"z":null,"b":false}]"#;
        let out = fold_json(input).unwrap();
        assert!(round_trips(input, &out));
    }

    use proptest::prelude::*;

    // Arbitrary JSON (integer numbers only, to keep value-equality exact — float spelling is
    // the one thing re-serialization may renormalize, and it's covered by the unit test above).
    fn arb_json() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i64>().prop_map(|n| Value::Number(n.into())),
            "[^\"\\\\]{0,12}".prop_map(Value::String),
        ];
        leaf.prop_recursive(4, 48, 6, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
                prop::collection::hash_map("[a-z]{1,6}", inner, 0..6)
                    .prop_map(|m| Value::Object(m.into_iter().collect())),
            ]
        })
    }

    proptest! {
        // The core safety guarantee: folding never loses data. For ANY JSON value, unfolding
        // the folded form reproduces it exactly, and round_trips() (the pipeline's gate) agrees.
        #[test]
        fn fold_then_unfold_is_the_identity_on_arbitrary_json(v in arb_json()) {
            let bytes = serde_json::to_vec(&v).unwrap();
            let folded = fold_json(&bytes).unwrap();
            prop_assert!(round_trips(&bytes, &folded), "round_trips() rejected a valid fold");
            let unfolded = unfold_json(&folded).unwrap();
            let back: Value = serde_json::from_slice(&unfolded).unwrap();
            prop_assert_eq!(back, v);
        }
    }
}
