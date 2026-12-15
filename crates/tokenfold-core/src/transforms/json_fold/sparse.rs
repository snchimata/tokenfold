//! Sparse rows carry a bucket ID and inline cells. Fixed layouts share invariant
//! scalars across all rows, so only the remaining cells are stored inline.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use super::{COLS, MIN_ROWS, ROWS};

pub(super) const SHAPES: &str = "__tf_shapes__";
const ABSENT: i64 = -1;
pub(super) const FIXED_V1: &str = "fixed_v1";
pub(super) const MAX_COLUMNS: usize = 128;
const MAX_SHAPES: usize = 128;

pub(crate) fn is_sparse_frame(map: &Map<String, Value>) -> bool {
    map.len() == 3 && map.contains_key(COLS) && map.contains_key(ROWS) && map.contains_key(SHAPES)
}

pub(crate) fn contains_bounded_frames(value: &Value) -> bool {
    contains_bounded_frames_checked(value, &mut || false).expect("unbounded scan cannot expire")
}

pub(crate) fn contains_bounded_frames_checked(
    value: &Value,
    expired: &mut (impl FnMut() -> bool + ?Sized),
) -> Option<bool> {
    if expired() {
        return None;
    }
    match value {
        Value::Object(map)
            if is_sparse_frame(map) || crate::transforms::scalar_array::is_frame(map) =>
        {
            Some(true)
        }
        Value::Object(map) => contains_in_children(map.values(), expired),
        Value::Array(items) => contains_in_children(items.iter(), expired),
        _ => Some(false),
    }
}

fn contains_in_children<'a>(
    values: impl Iterator<Item = &'a Value>,
    expired: &mut (impl FnMut() -> bool + ?Sized),
) -> Option<bool> {
    for value in values {
        if contains_bounded_frames_checked(value, expired)? {
            return Some(true);
        }
    }
    Some(false)
}

pub(super) struct Layout {
    columns: Vec<String>,
    shapes: Vec<Vec<i64>>,
    buckets: Vec<usize>,
}

impl Layout {
    pub(super) fn plan(items: &[Value], expired: &mut impl FnMut() -> bool) -> Option<Self> {
        if items.len() < MIN_ROWS || !items.first()?.is_object() {
            return None;
        }
        let mut column_index = HashMap::new();
        let mut column_names = Vec::new();
        let mut name_costs = Vec::new();
        let mut shape_index = HashMap::new();
        let mut signatures = Vec::new();
        let mut buckets = Vec::with_capacity(items.len());
        let mut removed = 0usize;
        let mut row_overhead = 0usize;
        for item in items {
            if expired() {
                return None;
            }
            let fields = item.as_object()?;
            if fields.len() > MAX_COLUMNS
                || [COLS, ROWS, SHAPES].iter().any(|k| fields.contains_key(*k))
            {
                return None;
            }
            let mut signature = Vec::with_capacity(fields.len());
            for name in fields.keys() {
                if expired() {
                    return None;
                }
                let column = if let Some(&column) = column_index.get(name.as_str()) {
                    column
                } else {
                    if column_names.len() == MAX_COLUMNS {
                        return None;
                    }
                    let column = column_names.len();
                    column_names.push(name.as_str());
                    // Count the encoded key once; the removed object colon is one more byte.
                    name_costs.push(serde_json::to_vec(name).ok()?.len());
                    column_index.insert(name.as_str(), column);
                    column
                };
                removed = removed.checked_add(name_costs[column] + 1)?;
                signature.push(column);
            }
            let bucket = if let Some(&bucket) = shape_index.get(&signature) {
                bucket
            } else {
                if signatures.len() == MAX_SHAPES {
                    return None;
                }
                let bucket = signatures.len();
                signatures.push(signature.clone());
                shape_index.insert(signature, bucket);
                bucket
            };
            row_overhead =
                row_overhead.checked_add(digits(bucket) + usize::from(!fields.is_empty()))?;
            buckets.push(bucket);
        }
        let width = column_names.len();
        if width == 0 {
            return None;
        }
        let mut shapes = Vec::with_capacity(signatures.len());
        for signature in signatures {
            if expired() {
                return None;
            }
            let mut shape = vec![ABSENT; width];
            for (ordinal, column) in signature.into_iter().enumerate() {
                shape[column] = ordinal as i64;
            }
            shapes.push(shape);
        }
        // Replaced object/array delimiters and row commas cost the same. Add only the
        // new wrapper, bucket IDs and metadata to decide whether to try this candidate.
        let names_len = 2 + width - 1 + name_costs.into_iter().sum::<usize>();
        let shapes_len = 2 + shapes.len() - 1
            + shapes
                .iter()
                .map(|shape| {
                    let cells = shape
                        .iter()
                        .map(|&n| if n == ABSENT { 2 } else { digits(n as usize) });
                    2 + width - 1 + cells.sum::<usize>()
                })
                .sum::<usize>();
        let wrapper_len = COLS.len() + ROWS.len() + SHAPES.len() + 13;
        if removed
            <= row_overhead
                .saturating_add(names_len)
                .saturating_add(shapes_len)
                .saturating_add(wrapper_len)
        {
            return None;
        }
        Some(Self {
            columns: column_names.into_iter().map(str::to_owned).collect(),
            shapes,
            buckets,
        })
    }

    pub(super) fn encode(
        self,
        items: Vec<Value>,
        expired: &mut impl FnMut() -> bool,
    ) -> Option<Value> {
        let mut rows = Vec::with_capacity(items.len());
        for (item, bucket) in items.into_iter().zip(self.buckets) {
            let Value::Object(fields) = item else {
                unreachable!("sparse rows checked")
            };
            let mut cells = Vec::with_capacity(fields.len() + 1);
            cells.push(Value::from(bucket));
            for (_, value) in fields {
                if expired() {
                    return None;
                }
                cells.push(value);
            }
            rows.push(Value::Array(cells));
        }
        let mut folded = Map::new();
        folded.insert(COLS.into(), Value::from(self.columns));
        folded.insert(SHAPES.into(), Value::from(self.shapes));
        folded.insert(ROWS.into(), Value::Array(rows));
        Some(Value::Object(folded))
    }
}

fn digits(value: usize) -> usize {
    value.checked_ilog10().map_or(1, |n| n as usize + 1)
}

#[derive(Clone, Copy)]
pub(super) enum Cell<'a> {
    Inline(usize),
    Fixed(&'a Value),
}

impl<'a> Cell<'a> {
    pub(super) fn get(self, row: &'a [Value]) -> &'a Value {
        match self {
            Self::Inline(i) => &row[i],
            Self::Fixed(value) => value,
        }
    }
}

pub(super) type Column<'a> = (&'a str, Cell<'a>);

pub(super) struct Frame<'a> {
    pub(super) rows: &'a [Value],
    shapes: Vec<Vec<Column<'a>>>,
    fixed_count: usize,
}

impl<'a> Frame<'a> {
    pub(super) fn read(
        fields: &'a Map<String, Value>,
        expired: &mut impl FnMut() -> bool,
    ) -> Option<Self> {
        let columns = fields.get(COLS)?.as_array()?;
        let rows = fields.get(ROWS)?.as_array()?;
        if columns.is_empty() || columns.len() > MAX_COLUMNS || rows.len() < MIN_ROWS {
            return None;
        }
        let mut names_seen = HashSet::new();
        let columns = columns
            .iter()
            .map(|name| {
                let name = name.as_str()?;
                (!expired() && names_seen.insert(name)).then_some(name)
            })
            .collect::<Option<Vec<_>>>()?;
        let (shapes, fixed_count) = match fields.get(SHAPES)? {
            Value::Object(meta) if meta.len() == 1 => {
                let fixed = meta.get(FIXED_V1)?.as_array()?;
                if fixed.is_empty() || fixed.len() > columns.len() {
                    return None;
                }
                let mut constants = vec![None; columns.len()];
                let mut next = 0;
                for pair in fixed {
                    let [index, value] = pair.as_array()?.as_slice() else {
                        return None;
                    };
                    let index = usize::try_from(index.as_u64()?).ok()?;
                    if expired() || index < next || value.is_object() || value.is_array() {
                        return None;
                    }
                    *constants.get_mut(index)? = Some(value);
                    next = index + 1;
                }
                let mut inline = 0;
                let layout = columns
                    .into_iter()
                    .zip(constants)
                    .map(|(name, value)| {
                        let cell = match value {
                            Some(value) => Cell::Fixed(value),
                            None => {
                                let cell = Cell::Inline(inline);
                                inline += 1;
                                cell
                            }
                        };
                        (name, cell)
                    })
                    .collect();
                (vec![layout], fixed.len())
            }
            Value::Array(shapes) if !shapes.is_empty() && shapes.len() <= MAX_SHAPES => {
                (Self::layouts(&columns, shapes, expired)?, 0)
            }
            _ => return None,
        };
        let frame = Self {
            rows,
            shapes,
            fixed_count,
        };
        for row in rows {
            if expired() {
                return None;
            }
            frame.row(row)?;
        }
        Some(frame)
    }

    fn layouts(
        columns: &[&'a str],
        shapes: &[Value],
        expired: &mut impl FnMut() -> bool,
    ) -> Option<Vec<Vec<Column<'a>>>> {
        let mut layouts = Vec::with_capacity(shapes.len());
        for shape in shapes {
            let shape = shape.as_array()?.as_slice();
            if expired() || shape.len() != columns.len() {
                return None;
            }
            let mut positions = vec![None; columns.len()];
            let mut present = 0;
            for (&name, cell) in columns.iter().zip(shape) {
                if expired() {
                    return None;
                }
                let ordinal = cell.as_i64()?;
                if ordinal == ABSENT {
                    continue;
                }
                let ordinal = usize::try_from(ordinal).ok()?;
                if positions
                    .get_mut(ordinal)?
                    .replace((name, Cell::Inline(ordinal)))
                    .is_some()
                {
                    return None;
                }
                present += 1;
            }
            // No duplicate ordinal and no gap: emitted fields follow the original row order.
            layouts.push(
                positions
                    .into_iter()
                    .take(present)
                    .collect::<Option<Vec<_>>>()?,
            );
        }
        Some(layouts)
    }

    pub(super) fn row(&self, row: &'a Value) -> Option<(&[Column<'a>], &'a [Value])> {
        let row = row.as_array()?;
        if self.fixed_count != 0 {
            let columns = &self.shapes[0];
            return (columns.len() - self.fixed_count == row.len()).then_some((columns, row));
        }
        let (bucket, cells) = row.split_first()?;
        let bucket = usize::try_from(bucket.as_u64()?).ok()?;
        let columns = self.shapes.get(bucket)?;
        (columns.len() == cells.len()).then_some((columns, cells))
    }
}
