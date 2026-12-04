use super::*;
use etas_hir::HirExpr;
use etas_types::Type;
use std::collections::{HashMap, HashSet};

impl SnapshotValidator<'_> {
    pub(super) fn construction_continuation(
        &self,
        continuation: &ContinuationSnapshot,
        context: &str,
    ) -> Result<(), String> {
        match continuation {
            ContinuationSnapshot::AggregateElement {
                expr,
                next_index,
                values,
                frame,
            } => {
                let operands;
                let elems: &[etas_hir::HirExprId] = match self.checked.hir.exprs.get(*expr) {
                    Some(HirExpr::Infer { .. }) => {
                        operands = self
                            .checked
                            .types
                            .agent_inferences
                            .get(expr)
                            .and_then(|f| f.routed_operands())
                            .ok_or_else(|| {
                                format!("{context}: missing checked inference operands")
                            })?;
                        &operands
                    }
                    Some(
                        HirExpr::Tuple { elems, .. }
                        | HirExpr::Array { elems, .. }
                        | HirExpr::List { elems, .. }
                        | HirExpr::Set { elems, .. },
                    ) => elems,
                    Some(HirExpr::Limited { bounds, .. }) => bounds,
                    _ => return Err(format!("{context}: missing checked aggregate construction")),
                };
                self.index_at_most(*next_index, elems.len(), context)?;
                if next_index.checked_sub(1) != Some(values.len()) {
                    return Err(format!(
                        "{context}: inconsistent evaluated aggregate elements"
                    ));
                }
                let bindings = frame.bindings_at(self.checked, etas_hir::HirOwner::Expr(*expr));
                for (value, expr) in values.iter().zip(elems) {
                    self.typed_expression_value(value, *expr, &bindings)?;
                }
                self.frame(frame, context)
            }
            ContinuationSnapshot::RecordField {
                expr,
                nominal_type,
                variant_symbol,
                next_index,
                values,
                frame,
            } => {
                let update = match self.checked.hir.exprs.get(*expr) {
                    Some(HirExpr::Record(record)) => record.base,
                    _ => None,
                };
                if *next_index == 0
                    && let Some(base) = update
                {
                    if nominal_type.is_some() || variant_symbol.is_some() || !values.is_empty() {
                        return Err(format!(
                            "{context}: record update base has inconsistent construction state"
                        ));
                    }
                    self.expr(base, context)?;
                    return self.frame(frame, context);
                }
                let fields =
                    self.record_construction(*expr, *nominal_type, *variant_symbol, context)?;
                if let Some(ty) = nominal_type {
                    self.type_id(*ty, &format!("{context} nominal record type"))?;
                }
                if let Some(symbol) = variant_symbol {
                    self.named_variant_fields(*symbol, *nominal_type, fields, context)?;
                }
                self.fields(fields, context)?;
                self.index_at_most(*next_index, fields.len(), context)?;
                let pending = next_index.checked_sub(1).ok_or_else(|| {
                    format!("{context}: record continuation has no pending field")
                })?;
                let types = self.construction_fields(*expr, *variant_symbol)?;
                let mut expected_names = if update.is_some() {
                    let supplied = fields
                        .iter()
                        .map(|field| match field {
                            HirFieldInit::Named { name, .. }
                            | HirFieldInit::Shorthand { name, .. } => name,
                        })
                        .collect::<HashSet<_>>();
                    let mut retained = types
                        .keys()
                        .filter(|name| !supplied.contains(name))
                        .cloned()
                        .collect::<Vec<_>>();
                    retained.sort();
                    retained
                } else {
                    Vec::new()
                };
                expected_names.extend(fields.iter().take(pending).map(|field| match field {
                    HirFieldInit::Named { name, .. } | HirFieldInit::Shorthand { name, .. } => {
                        name.clone()
                    }
                }));
                if !matches!(fields.get(pending), Some(HirFieldInit::Named { .. }))
                    || values.len() != expected_names.len()
                    || values
                        .iter()
                        .zip(&expected_names)
                        .any(|((actual, _), expected)| actual != expected)
                {
                    return Err(format!(
                        "{context}: record continuation has inconsistent evaluated fields"
                    ));
                }
                let bindings = frame.bindings_at(self.checked, etas_hir::HirOwner::Expr(*expr));
                for (name, value) in values {
                    let ty = *types
                        .get(name)
                        .ok_or("checkpoint record field has no checked type")?;
                    self.snapshot_value_in(value, call_target::ReferenceScope::CheckedSlot)?;
                    self.reference_value(value, ty, &bindings)?;
                }
                self.frame(frame, context)
            }
            ContinuationSnapshot::MapKey {
                expr,
                index,
                values,
                frame,
            }
            | ContinuationSnapshot::MapValue {
                expr,
                index,
                values,
                frame,
                ..
            } => {
                let Some(HirExpr::Map { entries, .. }) = self.checked.hir.exprs.get(*expr) else {
                    return Err(format!("{context}: missing checked map construction"));
                };
                self.index_below(*index, entries.len(), context)?;
                if values.len() != *index {
                    return Err(format!("{context}: inconsistent evaluated map entries"));
                }
                let bindings = frame.bindings_at(self.checked, etas_hir::HirOwner::Expr(*expr));
                for ((key, value), entry) in values.iter().zip(entries) {
                    self.typed_expression_value(key, entry.key, &bindings)?;
                    self.typed_expression_value(value, entry.value, &bindings)?;
                }
                if let ContinuationSnapshot::MapValue { key, .. } = continuation {
                    self.typed_expression_value(key, entries[*index].key, &bindings)?;
                }
                self.frame(frame, context)
            }
            _ => Err(format!("{context}: expected a construction continuation")),
        }
    }

    fn construction_fields(
        &self,
        expr: HirExprId,
        variant: Option<SymbolId>,
    ) -> Result<HashMap<String, TypeId>, String> {
        let mut ty = self
            .dispatch
            .producer_type(self.checked, expr)
            .ok_or("checkpoint record construction has no checked type")?;
        if let Some(variant) = variant {
            let symbol = self
                .checked
                .symbols
                .get(variant)
                .ok_or("checkpoint enum constructor has no checked symbol")?;
            let layouts = self.dispatch.host_codecs();
            let variant = layouts
                .enum_variant(ty, &symbol.name)
                .ok_or("checkpoint named enum has no checked layout")?;
            let names = variant
                .names()
                .ok_or("checkpoint enum constructor has no checked named field layout")?;
            return names
                .zip(variant.fields)
                .map(|(name, &slot)| {
                    if slot >= layouts.type_count {
                        return Err("checkpoint enum field has no materialized type".into());
                    }
                    Ok((name.to_owned(), TypeId(slot)))
                })
                .collect();
        }
        // Nominal field projection is allowed here; it does not make the
        // nominal value assignable to its representation.
        let mut layouts = crate::plan::code::CheckedValueTypes::default();
        let mut seen = HashSet::new();
        while seen.insert(ty) {
            match self.checked.type_store.get(ty) {
                Some(Type::Record(record)) => {
                    return Ok(record
                        .fields
                        .iter()
                        .map(|field| (field.name.clone(), field.ty))
                        .collect());
                }
                Some(Type::Refined { base, .. }) => ty = *base,
                Some(Type::Nominal(_) | Type::Applied { .. }) => {
                    ty = layouts.representation(self.checked, ty).map_err(|error| {
                        format!("checkpoint record has no checked representation: {error:?}")
                    })?;
                }
                _ => {
                    return Err(
                        "checkpoint construction does not have a checked record layout".into(),
                    );
                }
            }
        }
        Err("checkpoint record representation is cyclic".into())
    }
}
