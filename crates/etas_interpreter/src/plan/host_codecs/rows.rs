//! Codec slots are dense. A page may repeat one decoder for many nominal type
//! IDs. Share equal decoders while preserving the original slot numbers.
use super::Codec;
use etas_hir::PagedTable;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;

const WIDTH: usize = 64;

#[derive(Debug, Default)]
pub(crate) struct CodecRows {
    pages: Vec<Page>,
    values: Vec<Codec>,
    indices: Vec<u8>,
    len: usize,
}

#[derive(Debug)]
struct Page {
    first: u32,
    addressing: Addressing,
}

#[derive(Debug)]
enum Addressing {
    Constant,
    Direct,
    Indexed(u32),
}

impl CodecRows {
    pub(super) fn from_rows(rows: &[Codec]) -> Self {
        let mut table = Self::default();
        for chunk in rows.chunks(WIDTH) {
            table.push_page(chunk);
        }
        table.finish()
    }

    fn push_page(&mut self, rows: &[Codec]) {
        let first = self.values.len() as u32;
        let addressing = if rows.iter().all(|v| v == &rows[0]) {
            self.values.push(rows[0].clone());
            Addressing::Constant
        } else {
            let mut index = HashMap::with_capacity(rows.len());
            let mut offsets = [0u8; WIDTH];
            for (i, value) in rows.iter().enumerate() {
                offsets[i] = *index.entry(value).or_insert_with(|| {
                    let slot = (self.values.len() - first as usize) as u8;
                    self.values.push(value.clone());
                    slot
                });
            }
            if (rows.len() - index.len()) * size_of::<Codec>() > rows.len() {
                let start = self.indices.len() as u32;
                self.indices.extend_from_slice(&offsets[..rows.len()]);
                Addressing::Indexed(start)
            } else {
                self.values.truncate(first as usize);
                self.values.extend_from_slice(rows);
                Addressing::Direct
            }
        };
        self.pages.push(Page { first, addressing });
        self.len += rows.len();
    }

    fn finish(mut self) -> Self {
        self.pages.shrink_to_fit();
        self.values.shrink_to_fit();
        self.indices.shrink_to_fit();
        self
    }

    pub(crate) fn get(&self, slot: usize) -> Option<&Codec> {
        if slot >= self.len {
            return None;
        }
        let p = &self.pages[slot / WIDTH];
        let offset = match p.addressing {
            Addressing::Constant => 0,
            Addressing::Direct => slot % WIDTH,
            Addressing::Indexed(start) => self.indices[start as usize + slot % WIDTH] as usize,
        };
        Some(&self.values[p.first as usize + offset])
    }
}

impl Serialize for CodecRows {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        PagedTable::<Codec, WIDTH>::encode((0..self.len).map(|i| self.get(i).unwrap()))
            .map_err(serde::ser::Error::custom)?
            .serialize(s)
    }
}

impl<'de> Deserialize<'de> for CodecRows {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut table = Self::default();
        for page in PagedTable::<Codec, WIDTH>::deserialize(d)?.into_pages() {
            table.push_page(
                &page.ok_or_else(|| serde::de::Error::custom("invalid host codec page"))?,
            );
        }
        Ok(table.finish())
    }
}
