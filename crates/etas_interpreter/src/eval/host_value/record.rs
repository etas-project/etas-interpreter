use std::collections::{HashMap, HashSet};

use super::*;

pub(super) fn decode_fields<'a, T: Copy>(
    fields: Vec<(String, HostValue)>,
    layout: impl ExactSizeIterator<Item = (&'a str, T)> + Clone,
    decode: impl Fn(HostValue, T) -> Result<InterpValue, String>,
) -> Result<InterpValue, String> {
    let mut indexed = HashMap::with_capacity(fields.len());
    let known: HashSet<_> = layout.clone().map(|(name, _)| name).collect();
    let mut unknown = None;
    for (name, value) in fields {
        if !known.contains(name.as_str()) && unknown.is_none() {
            unknown = Some(name.clone());
        }
        match indexed.entry(name) {
            std::collections::hash_map::Entry::Occupied(entry) => {
                return Err(format!(
                    "host record contains duplicate field `{}`",
                    entry.key()
                ));
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(value);
            }
        }
    }
    if let Some(name) = unknown {
        return Err(format!("host record contains unknown field `{name}`"));
    }
    let mut decoded = Vec::with_capacity(layout.len());
    for (field, ty) in layout {
        let (name, value) = indexed
            .remove_entry(field)
            .ok_or_else(|| format!("host record is missing field `{field}`"))?;
        let value =
            decode(value, ty).map_err(|error| format!("record field `{field}`: {error}"))?;
        decoded.push((name, value));
    }
    Ok(InterpValue::Record(RecordValue::new(decoded)))
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
