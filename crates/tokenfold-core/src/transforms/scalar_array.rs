//! Type-local counts and a run list preserve repeated scalars without reordering arrays.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::codec::contains_folded_frame_checked;
use crate::safety::parse_unambiguous_json_checked;

pub(crate) const ID: &str = "scalar_array_fold";
pub(crate) const VERSION: &str = "1.0.0";
const GROUPS: &str = "__tf_scalar_groups__";
const ORDER: &str = "__tf_scalar_order__";
const TYPES: [&str; 6] = ["null", "boolean", "number", "string", "array", "object"];
const SLOT_STRIDE: usize = 8;
const MAX_ENTRIES: usize = 4096;
const MAX_RUNS: usize = 65_536;
const MAX_ITEMS: usize = crate::sdk::MAX_RESTORE_BYTES / 2;

pub(crate) fn is_frame(object: &Map<String, Value>) -> bool {
    object.len() == 2 && object.contains_key(GROUPS) && object.contains_key(ORDER)
}

pub(crate) fn fold_checked(
    input: &[u8],
    mut expired: impl FnMut() -> bool,
) -> serde_json::Result<Option<Vec<u8>>> {
    if input.is_empty() || input.len() > crate::sdk::MAX_RESTORE_BYTES {
        return Ok((!expired()).then(|| input.to_vec()));
    }
    let Some(value) = parse_unambiguous_json_checked(input, &mut expired)? else {
        return Ok(None);
    };
    match contains_folded_frame_checked(&value, &mut expired) {
        Some(false) => {}
        Some(true) => return Ok((!expired()).then(|| input.to_vec())),
        None => return Ok(None),
    }
    let mut changed = false;
    let Some(value) = fold_tree(value, &mut changed, &mut expired) else {
        return Ok(None);
    };
    if changed
        && let Some(wire) =
            super::json::write_json_limited_checked(&value, input.len() - 1, &mut expired)?
    {
        return Ok(Some(wire));
    }
    Ok((!expired()).then(|| input.to_vec()))
}

fn fold_tree(
    mut value: Value,
    changed: &mut bool,
    expired: &mut impl FnMut() -> bool,
) -> Option<Value> {
    if expired() {
        return None;
    }
    match &mut value {
        Value::Object(fields) => {
            for val in fields.values_mut() {
                *val = fold_tree(val.take(), changed, expired)?;
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                *item = fold_tree(item.take(), changed, expired)?;
            }
            if let Some(plan) = Plan::build(items, expired) {
                *changed = true;
                return plan.encode(std::mem::take(items), expired);
            }
        }
        _ => {}
    }
    (!expired()).then_some(value)
}

fn kind(value: &Value) -> usize {
    match value {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Number(_) => 2,
        Value::String(_) => 3,
        Value::Array(_) => 4,
        Value::Object(object) if is_frame(object) => 4,
        Value::Object(_) => 5,
    }
}

struct Plan {
    groups: [Vec<(usize, usize)>; TYPES.len()],
    order: Vec<(usize, usize)>,
}

impl Plan {
    fn build(items: &[Value], expired: &mut impl FnMut() -> bool) -> Option<Self> {
        if !(2..=MAX_ITEMS).contains(&items.len()) {
            return None;
        }
        let mut groups: [Vec<(usize, usize)>; TYPES.len()] = std::array::from_fn(|_| Vec::new());
        let mut order: Vec<(usize, usize)> = Vec::new();
        let mut seen = HashMap::new();
        let mut unique = 0;
        let mut removed_bytes = 0;
        for (index, value) in items.iter().enumerate() {
            if expired() {
                return None;
            }
            let bucket = kind(value);
            let group = &mut groups[bucket];
            let present = if bucket < 4 {
                let literal = serde_json::to_vec(value).ok()?;
                let bytes = literal.len();
                match seen.entry(literal) {
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        removed_bytes += bytes;
                        Some(*entry.get())
                    }
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(group.len());
                        None
                    }
                }
            } else {
                None
            };
            let entry = if let Some(entry) = present {
                group[entry].1 += 1;
                entry
            } else {
                if unique == MAX_ENTRIES {
                    return None;
                }
                unique += 1;
                group.push((index, 1));
                group.len() - 1
            };
            let slot = entry * SLOT_STRIDE + bucket;
            if let Some((_, run)) = order.last_mut().filter(|(previous, _)| *previous == slot) {
                *run += 1;
            } else {
                if order.len() == MAX_RUNS {
                    return None;
                }
                order.push((slot, 1));
            }
        }
        if removed_bytes == 0 {
            return None;
        }
        // Compare only the changed bytes: retained cell values are identical.
        let groups_len = 2 + groups.iter().filter(|group| !group.is_empty()).count() - 1
            + groups
                .iter()
                .zip(TYPES)
                .filter(|(group, _)| !group.is_empty())
                .map(|(group, name)| {
                    name.len() + 5 + group.len() - 1
                        + group
                            .iter()
                            .map(|(_, count)| digits(*count) + 3)
                            .sum::<usize>()
                })
                .sum::<usize>();
        let order_len = 2 + order.len() - 1
            + order
                .iter()
                .map(|(slot, count)| digits(*slot) + digits(*count) + 3)
                .sum::<usize>();
        let wrapper_len = GROUPS.len() + ORDER.len() + 9;
        (removed_bytes + items.len() + 1 > groups_len + order_len + wrapper_len)
            .then_some(Self { groups, order })
    }

    fn encode(self, mut items: Vec<Value>, expired: &mut impl FnMut() -> bool) -> Option<Value> {
        let mut groups = Map::new();
        for (name, slots) in TYPES.into_iter().zip(self.groups) {
            if slots.is_empty() {
                continue;
            }
            let mut entries = Vec::with_capacity(slots.len());
            for (index, count) in slots {
                if expired() {
                    return None;
                }
                entries.push(Value::Array(vec![Value::from(count), items[index].take()]));
            }
            groups.insert(name.into(), Value::Array(entries));
        }
        let mut order = Vec::with_capacity(self.order.len());
        for (slot, count) in self.order {
            if expired() {
                return None;
            }
            order.push(Value::Array(vec![Value::from(slot), Value::from(count)]));
        }
        Some(serde_json::json!({ (GROUPS): groups, (ORDER): order }))
    }
}

fn digits(value: usize) -> usize {
    value.checked_ilog10().map_or(1, |n| n as usize + 1)
}

pub(crate) struct Frame<'a> {
    pub(crate) runs: Vec<(&'a Value, usize)>,
    pub(crate) items: usize,
}

impl<'a> Frame<'a> {
    pub(crate) fn read(
        object: &'a Map<String, Value>,
        expired: &mut (impl FnMut() -> bool + ?Sized),
    ) -> Option<Self> {
        let groups = object.get(GROUPS)?.as_object()?;
        let order = object.get(ORDER)?.as_array()?;
        if groups.is_empty()
            || groups.len() > TYPES.len()
            || order.is_empty()
            || order.len() > MAX_RUNS
        {
            return None;
        }
        let mut slots: [Vec<(&Value, usize)>; TYPES.len()] = std::array::from_fn(|_| Vec::new());
        let mut unique = 0usize;
        for (name, group) in groups {
            let bucket = TYPES
                .iter()
                .position(|candidate| *candidate == name.as_str())?;
            let group = group.as_array()?;
            unique = unique.checked_add(group.len())?;
            if group.is_empty() || unique > MAX_ENTRIES {
                return None;
            }
            for entry in group {
                if expired() {
                    return None;
                }
                let [count, value] = entry.as_array()?.as_slice() else {
                    return None;
                };
                let count = positive_count(count)?;
                if kind(value) != bucket || (bucket >= 4 && count != 1) {
                    return None;
                }
                slots[bucket].push((value, count));
            }
        }
        let mut items = 0usize;
        let mut runs = Vec::new();
        for run in order {
            if expired() {
                return None;
            }
            let [slot, count] = run.as_array()?.as_slice() else {
                return None;
            };
            let id = usize::try_from(slot.as_u64()?).ok()?;
            let count = positive_count(count)?;
            let (value, available) = slots.get_mut(id % SLOT_STRIDE)?.get_mut(id / SLOT_STRIDE)?;
            *available = available.checked_sub(count)?;
            items = items.checked_add(count)?;
            if items > MAX_ITEMS {
                return None;
            }
            runs.push((*value, count));
        }
        if slots.iter().flatten().any(|(_, available)| *available != 0) {
            return None;
        }
        Some(Self { runs, items })
    }
}

fn positive_count(value: &Value) -> Option<usize> {
    let count = usize::try_from(value.as_u64()?).ok()?;
    (count > 0 && count <= MAX_ITEMS).then_some(count)
}
