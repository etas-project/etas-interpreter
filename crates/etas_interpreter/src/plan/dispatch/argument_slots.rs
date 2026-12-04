use etas_frontend::CheckedProject;
use etas_hir::HirExprId;
use etas_types::{DefaultArgument, method::MethodReceiver};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Only calls that rearrange values, inject defaults, or acquire a receiver
/// after evaluating arguments need an entry. Other calls pass their value
/// vector straight to the callee in source order.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ArgumentSlots {
    pub(crate) supplied: Vec<u32>,
    pub(crate) defaults: Vec<DefaultArgument>,
    pub(crate) arity: usize,
}

pub(super) fn lower(project: &CheckedProject) -> HashMap<HirExprId, ArgumentSlots> {
    let mut layouts = HashMap::new();
    let mut add = |expr, arity, supplied: Vec<u32>, defaults: &[DefaultArgument]| {
        if !defaults.is_empty()
            || supplied.len() != arity
            || !supplied.iter().copied().eq(0..arity as u32)
        {
            layouts.insert(
                expr,
                ArgumentSlots {
                    supplied,
                    arity,
                    defaults: defaults.to_vec(),
                },
            );
        }
    };
    for (&expr, call) in &project.types.declared_call_arguments {
        if !project.types.checked_method_calls.contains_key(&expr) {
            add(
                expr,
                call.argument_slots.len() + call.defaults.len(),
                call.argument_slots.clone(),
                &call.defaults,
            );
        }
    }
    for (&expr, method) in &project.types.checked_method_calls {
        let receiver = match method.receiver {
            MethodReceiver::Value { slot } => Some(slot),
            MethodReceiver::Updating { slot } if method.kind.is_agent() => Some(slot),
            _ => None,
        };
        let supplied = receiver
            .into_iter()
            .chain(method.argument_slots.iter().copied())
            .collect();
        add(
            expr,
            method.signature.params.len(),
            supplied,
            &method.defaults,
        );
    }
    layouts
}
