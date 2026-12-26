//! Earlier execution images stored every sibling name at each checked field read.
//! Decode their pages with their original element type before converting the table.
use super::*;
use etas_hir::ImageIdMap;
use serde::{Deserialize, Deserializer, de::DeserializeOwned};

#[derive(Deserialize)]
struct Field {
    names: Vec<String>,
    slot: usize,
}

impl Field {
    fn convert(mut self) -> Result<CheckedRecordField, &'static str> {
        let arity = u32::try_from(self.names.len()).map_err(|_| "record has too many fields")?;
        if self.slot >= self.names.len() {
            return Err("invalid legacy record field slot");
        }
        Ok(CheckedRecordField {
            name: self.names.swap_remove(self.slot).into(),
            slot: self.slot as u32,
            arity,
        })
    }
}

fn read<'de, D, K, V, L>(
    d: D,
    convert: impl Fn(L) -> Result<V, &'static str>,
) -> Result<ImageIdMap<K, V>, D::Error>
where
    D: Deserializer<'de>,
    K: etas_core::Idx + Eq + std::hash::Hash + Ord + DeserializeOwned,
    V: DeserializeOwned,
    L: DeserializeOwned,
{
    if !crate::plan::pipeline::legacy_record_layouts() {
        return ImageIdMap::deserialize(d);
    }
    let mut old = ImageIdMap::<K, L>::deserialize(d)?;
    let map = std::mem::take(old.editable())
        .into_iter()
        .map(|(k, v)| Ok((k, convert(v)?)))
        .collect::<Result<HashMap<_, _>, &'static str>>()
        .map_err(serde::de::Error::custom)?;
    Ok(map.into())
}

pub(super) fn fields<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<ImageIdMap<HirExprId, CheckedRecordField>, D::Error> {
    read(d, Field::convert)
}

pub(super) fn constructions<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<ImageIdMap<HirExprId, RecordConstruction>, D::Error> {
    read(d, |c: RecordConstruction<Field>| {
        Ok(RecordConstruction {
            retained: c
                .retained
                .map(|fs| fs.into_iter().map(Field::convert).collect())
                .transpose()?,
            names: c.names,
            layout: c.layout,
            range: c.range,
        })
    })
}

pub(super) fn patterns<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<ImageIdMap<HirPatId, Vec<RecordPatternField>>, D::Error> {
    read(d, |ps: Vec<RecordPatternField<Field>>| {
        ps.into_iter()
            .map(|p| {
                Ok(RecordPatternField {
                    field: p.field.convert()?,
                    pat: p.pat,
                    span: p.span,
                })
            })
            .collect()
    })
}

pub(super) fn paths<'de, D: Deserializer<'de>>(d: D) -> Result<PathFields, D::Error> {
    read(d, |paths: HashMap<Vec<String>, Vec<PathField<Field>>>| {
        paths
            .into_iter()
            .map(|(key, fields)| {
                let fields = fields
                    .into_iter()
                    .map(|p| {
                        Ok(PathField {
                            field: p.field.map(Field::convert).transpose()?,
                            native: p.native,
                            value: p.value,
                            output: p.output,
                        })
                    })
                    .collect::<Result<_, &'static str>>()?;
                Ok((key, fields))
            })
            .collect()
    })
}
