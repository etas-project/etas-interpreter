//! Immutable, independently compressed pages of runtime layout records.
//! The program owns the archive. Concurrent calls materialize each touched page once.
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::sync::OnceLock;

const DEFAULT_PAGE: usize = 64;
const MAX_BYTES: usize = 512 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(bound = "")]
pub(crate) struct PagedTable<T, const PAGE: usize = DEFAULT_PAGE> {
    pages: Vec<Page<T>>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(bound = "")]
struct Page<T> {
    raw_len: u32,
    data: ByteBuffer,
    #[serde(skip)]
    decoded: OnceLock<Option<Box<[T]>>>,
}

impl<T: Serialize + DeserializeOwned, const PAGE: usize> PagedTable<T, PAGE> {
    pub(crate) fn encode<'a>(mut rows: impl ExactSizeIterator<Item = &'a T>) -> Result<Self, String>
    where
        T: 'a,
    {
        let mut pages = Vec::with_capacity(rows.len().div_ceil(PAGE));
        let mut compressor = zstd::bulk::Compressor::new(1).map_err(|e| e.to_string())?;
        let mut batch = Vec::with_capacity(PAGE);
        let mut raw = Vec::new();
        while rows.len() > 0 {
            batch.clear();
            batch.extend(rows.by_ref().take(PAGE));
            raw.clear();
            bincode::serde::encode_into_std_write(&batch, &mut raw, bincode::config::standard())
                .map_err(|e| e.to_string())?;
            if raw.len() > MAX_BYTES {
                return Err("runtime layout page exceeds the artifact size limit".into());
            }
            let data = compressor.compress(&raw).map_err(|e| e.to_string())?;
            pages.push(Page {
                raw_len: raw.len() as u32,
                data: ByteBuffer(data),
                decoded: OnceLock::new(),
            });
        }
        Ok(Self { pages })
    }

    pub(crate) fn get(&self, slot: usize) -> Option<&T> {
        let page = self.pages.get(slot / PAGE)?;
        let values = page
            .decoded
            .get_or_init(|| {
                let raw_len = page.raw_len as usize;
                if raw_len > MAX_BYTES {
                    return None;
                }
                let raw = zstd::bulk::decompress(&page.data.0, raw_len).ok()?;
                if raw.len() != raw_len {
                    return None;
                }
                let (values, used): (Box<[T]>, _) = bincode::serde::decode_from_slice(
                    &raw,
                    bincode::config::standard().with_limit::<MAX_BYTES>(),
                )
                .ok()?;
                (used == raw.len() && values.len() <= PAGE).then_some(values)
            })
            .as_ref()?;
        values.get(slot % PAGE)
    }

    pub(crate) fn backing_bytes(&self) -> usize {
        self.pages.capacity() * std::mem::size_of::<Page<T>>()
            + self
                .pages
                .iter()
                .map(|page| {
                    page.data.0.capacity()
                        + page
                            .decoded
                            .get()
                            .and_then(Option::as_ref)
                            .map_or(0, |v| std::mem::size_of_val(&**v))
                })
                .sum::<usize>()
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
