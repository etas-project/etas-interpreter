//! Stable, thread-safe lookup cells for a checked, densely numbered ID space.
use std::sync::OnceLock;

const PAGE: usize = 64;

#[derive(Debug)]
pub(crate) struct LazySlots<T> {
    len: usize,
    pages: Box<[OnceLock<Box<[OnceLock<T>]>>]>,
}

impl<T> LazySlots<T> {
    pub(crate) fn new(len: usize) -> Self {
        Self {
            len,
            pages: (0..len.div_ceil(PAGE)).map(|_| OnceLock::new()).collect(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn get(&self, index: usize) -> Option<&OnceLock<T>> {
        if index >= self.len {
            return None;
        }
        let page = index / PAGE;
        let slots = self.pages[page].get_or_init(|| {
            let remaining = (self.len - page * PAGE).min(PAGE);
            (0..remaining).map(|_| OnceLock::new()).collect()
        });
        Some(&slots[index % PAGE])
    }
}
