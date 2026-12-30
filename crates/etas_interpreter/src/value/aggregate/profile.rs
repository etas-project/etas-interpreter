//! Counts logical element visits on successful SDK array projections. A task
//! scope keeps overlapping interpreter runs separate even on the same thread.
use std::{cell::Cell, future::Future};

use etas_utils::ProfileHandle;

tokio::task_local! {
    static COUNTERS: Option<Counters>;
}

struct Counters {
    sink: ProfileHandle,
    converted: Cell<u64>,
    reused: Cell<u64>,
    rechecked: Cell<u64>,
}

impl Drop for Counters {
    fn drop(&mut self) {
        for (name, count) in [
            ("converted", &self.converted),
            ("reused", &self.reused),
            ("rechecked", &self.rechecked),
        ] {
            self.sink
                .counter(format!("interpreter.array_projection.{name}"), count.get());
        }
    }
}

pub(crate) async fn profile_array_projections<F: Future>(
    sink: &ProfileHandle,
    run: F,
) -> F::Output {
    let counters = sink.is_enabled().then(|| Counters {
        sink: sink.clone(),
        converted: Cell::new(0),
        reused: Cell::new(0),
        rechecked: Cell::new(0),
    });
    COUNTERS.scope(counters, run).await
}

pub(super) fn record(converted: usize, reused: usize, rechecked: usize) {
    // Rechecked live slots are included in converted. Avoid logging and locking
    // in the element loop. Flush only once when the evaluation scope ends.
    let _ = COUNTERS.try_with(|state| {
        if let Some(counters) = state {
            for (counter, value) in [
                (&counters.converted, converted),
                (&counters.reused, reused),
                (&counters.rechecked, rechecked),
            ] {
                counter.set(counter.get().saturating_add(value as u64));
            }
        }
    });
}
