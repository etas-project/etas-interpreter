//! Indexed, immutable ABI records produced while installing the SDK.
use super::AbiShape;
use crate::lazy_slots::LazySlots;
use etas_types::TypeId;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct ShapeArchive {
    data: ByteBuffer,
    slots: ShapeSlots,
}

#[derive(Debug)]
struct ShapeSlots {
    ranges: Vec<(TypeId, ShapeRange)>,
    decoded: LazySlots<AbiShape>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ShapeRange {
    start: usize,
    len: usize,
}

impl ShapeSlots {
    fn new(ranges: Vec<(TypeId, ShapeRange)>) -> Self {
        Self {
            decoded: LazySlots::new(ranges.len()),
            ranges,
        }
    }
}

// Keep the installed map representation. Runtime lookup normally indexes the
// dense type IDs directly. Sparse archives retain their explicit IDs.
impl serde::Serialize for ShapeSlots {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.ranges.iter().map(|(id, range)| (id, range)))
    }
}
impl<'de> serde::Deserialize<'de> for ShapeSlots {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Slots;
        impl<'de> serde::de::Visitor<'de> for Slots {
            type Value = ShapeSlots;
            fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                out.write_str("ABI shape ranges by type ID")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut ranges = Vec::with_capacity(map.size_hint().unwrap_or(0).min(65536));
                while let Some(pair) = map.next_entry()? {
                    ranges.push(pair);
                }
                if !ranges.is_sorted_by_key(|(id, _)| *id) {
                    ranges.sort_unstable_by_key(|(id, _)| *id);
                }
                Ok(ShapeSlots::new(ranges))
            }
        }
        deserializer.deserialize_map(Slots)
    }
}

impl ShapeArchive {
    pub(super) fn backing_bytes(&self) -> usize {
        self.data.0.capacity()
            + self.slots.ranges.capacity() * std::mem::size_of::<(TypeId, ShapeRange)>()
            + self.slots.decoded.backing_bytes()
    }

    pub(super) fn encode(
        shapes: &HashMap<TypeId, AbiShape>,
    ) -> Result<Self, bincode::error::EncodeError> {
        let mut data = Vec::new();
        let mut ranges = Vec::with_capacity(shapes.len());
        for (ty, shape) in shapes.iter().collect::<BTreeMap<_, _>>() {
            let start = data.len();
            bincode::serde::encode_into_std_write(shape, &mut data, bincode::config::standard())?;
            ranges.push((
                *ty,
                ShapeRange {
                    start,
                    len: data.len() - start,
                },
            ));
        }
        Ok(Self {
            data: ByteBuffer(data),
            slots: ShapeSlots::new(ranges),
        })
    }

    pub(super) fn get(&self, ty: TypeId) -> Option<&AbiShape> {
        let ranges = &self.slots.ranges;
        let mut index = ty.0 as usize;
        if ranges.get(index).is_none_or(|(id, _)| *id != ty) {
            index = ranges.binary_search_by_key(&ty, |(id, _)| *id).ok()?;
        }
        let range = &ranges[index].1;
        Some(self.slots.decoded.get(index)?.get_or_init(|| {
            bincode::serde::decode_from_slice(
                &self.data.0[range.start..range.start + range.len],
                bincode::config::standard(),
            )
            .expect("installed checked ABI shape")
            .0
        }))
    }
}

/// Byte-buffer encoding lets the SDK decoder copy the records without visiting
/// every byte as a serde sequence element.
#[derive(Clone, Debug)]
struct ByteBuffer(Vec<u8>);
impl serde::Serialize for ByteBuffer {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}
impl<'de> serde::Deserialize<'de> for ByteBuffer {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Bytes;
        impl<'de> serde::de::Visitor<'de> for Bytes {
            type Value = ByteBuffer;
            fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                out.write_str("encoded ABI records")
            }
            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                Ok(ByteBuffer(bytes.to_vec()))
            }
            fn visit_byte_buf<E: serde::de::Error>(self, bytes: Vec<u8>) -> Result<Self::Value, E> {
                Ok(ByteBuffer(bytes))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut input: A,
            ) -> Result<Self::Value, A::Error> {
                let mut bytes = Vec::with_capacity(input.size_hint().unwrap_or(0));
                while let Some(byte) = input.next_element()? {
                    bytes.push(byte);
                }
                Ok(ByteBuffer(bytes))
            }
        }
        deserializer.deserialize_byte_buf(Bytes)
    }
}
