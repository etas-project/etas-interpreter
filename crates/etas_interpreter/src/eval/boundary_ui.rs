//! Checked UI actions cross this boundary only after source handlers decline
//! them. Endpoint witnesses are never accepted by the general Host decoder.
use super::*;
use crate::{driver::scheduler::TaskIdentity, host::HostServices};
use etas_host::{
    HostValue as V,
    ui::{Error, Operation, Request, Service},
};
use etas_types::TypeId;

impl EvalContext<'_> {
    pub(super) fn source_ui_action(&mut self, perform: &PendingPerform) -> Option<ControlSignal> {
        let (effect, action) = self.source_default_signature(perform)?;
        let op = Operation::parse(effect, action)?;
        let proof = perform.checked_action.as_ref()?;
        if proof.parameters.len() != perform.args.len() {
            return Some(ControlSignal::missing_checked_fact(
                "UI action lacks checked parameters",
                perform.span,
            ));
        }
        let owner = match self.task.logical_identity {
            TaskIdentity::Root => 0,
            TaskIdentity::Scheduled(task) => task.0 + 1,
        };
        let mut seen = std::collections::HashSet::new();
        let mut args: Vec<V> = match perform
            .args
            .iter()
            .map(|value| {
                self.ui_project(
                    value,
                    (op == Operation::Present).then_some(owner),
                    &mut seen,
                )
            })
            .collect::<Result<_, _>>()
        {
            Ok(args) => args,
            Err(reason) => return Some(ControlSignal::missing_checked_fact(reason, perform.span)),
        };
        if matches!(op, Operation::OpenFileDialog | Operation::SaveFileDialog) {
            let [_, path, _] = proof.parameters.as_slice() else {
                return Some(ControlSignal::missing_checked_fact(
                    "expected dialog root",
                    perform.span,
                ));
            };
            let region = match self.workspace_path_region(*path, &Default::default(), perform.span)
            {
                Ok(region) => region,
                Err(fault) => return Some(ControlSignal::Fault(Box::new(fault))),
            };
            args.push(V::String(region));
        }
        Some(ControlSignal::pending_host(PendingHostBoundary {
            request: HostBoundaryRequest::Ui(Request {
                id: self.next_host_request_id(),
                operation: op,
                owner,
                args,
                authority: self.host_authority(),
                trace: self.host_trace(),
                budget: self.host_budget(),
            }),
            decode: HostBoundaryDecode::Ui {
                result_type: proof.output,
            },
            span: perform.span,
            continuation: perform.continuation.clone(),
        }))
    }

    pub(crate) fn ui_service(
        &mut self,
        host: &dyn HostServices,
        request: &Request,
    ) -> Option<(Service, Option<std::rc::Rc<std::cell::Cell<bool>>>)> {
        if self.ui.is_none() {
            self.ui = host.ui_service(self.replay_keys.id());
        }
        let service = self.ui.clone()?;
        let admitted = (request.operation == Operation::OpenApp).then(|| {
            self.task
                .ui_owner
                .get_or_insert_with(|| super::run_state::UiOwner {
                    service: service.clone(),
                    owner: request.owner,
                    admitted: Default::default(),
                })
                .admitted
                .clone()
        });
        Some((service, admitted))
    }

    // Walk aggregate fields here so that nested UI capabilities in Frame,
    // DrawOp, Mesh and TextLayout never become generic serializable numbers.
    fn ui_project(
        &self,
        value: &InterpValue,
        presenting: Option<u64>,
        seen: &mut std::collections::HashSet<u64>,
    ) -> Result<V, String> {
        use crate::value::RangeBounds;
        let mut project = |v| self.ui_project(v, presenting, seen);
        let types = self.plan.dispatch.type_operands();
        Ok(match value {
            InterpValue::Nominal { ty, .. }
                if self.plan.dispatch.host_codecs().is_source_map(*ty) =>
            {
                // A drag is a UI transfer. Its limits are enforced by the
                // platform independently of the Memory storage budget.
                V::Map(
                    crate::value::source_map::entries(value)?
                        .into_iter()
                        .map(|(key, item)| Ok((project(key)?, project(item)?)))
                        .collect::<Result<_, String>>()?,
                )
            }
            InterpValue::Nominal { ty, value }
                if types.applied(*ty).is_some_and(|(ctor, _)| {
                    types.nominal_name(ctor) == Some("std.collections.Set")
                }) =>
            {
                // Mirror the UI decoder. A source Set stores a Map<T, unit>,
                // but the platform contract carries its keys as a list.
                let InterpValue::Record(record) = value.as_ref() else {
                    return Err("expected Set storage".into());
                };
                let values = record.get_ref("values").ok_or("missing Set storage")?;
                V::List(
                    crate::value::source_map::entries(values)?
                        .into_iter()
                        .map(|(key, _)| project(key))
                        .collect::<Result<_, _>>()?,
                )
            }
            // Source handlers and query methods see the full immutable
            // snapshot. Only the checked presentation boundary takes a
            // layout reference, which the app validates against its arena.
            InterpValue::Nominal { ty, value }
                if presenting.is_some() && types.nominal_name(*ty) == Some("std.ui.TextLayout") =>
            {
                let InterpValue::Record(record) = value.as_ref() else {
                    return Err("expected TextLayout storage".into());
                };
                let id = record
                    .get_ref("endpoint")
                    .ok_or("missing TextLayout endpoint")?;
                V::Record(vec![("endpoint".into(), project(id)?)])
            }
            InterpValue::Nominal { value, .. } => project(value)?,
            InterpValue::HostHandle(handle) => {
                if let Some((id, drawing)) = handle.ui_endpoint_parts() {
                    if let (Some(owner), Some(bytes)) = (presenting, drawing)
                        // Only the first use supplies the sealed drawing.
                        && seen.insert(id)
                        && !self
                            .ui
                            .as_ref()
                            .is_some_and(|service| service.layout_cached(owner, id))
                    {
                        V::Record(vec![
                            ("slot".into(), V::UInt(id.into())),
                            ("drawing".into(), V::Bytes(bytes.to_vec())),
                        ])
                    } else {
                        V::UInt(id.into())
                    }
                } else if handle.clock_domain_id().is_some() {
                    V::UInt(0)
                } else {
                    return Err("non-UI capability passed to a UI action".into());
                }
            }
            InterpValue::Array(values) => V::List(
                values
                    .borrow()
                    .iter()
                    .map(project)
                    .collect::<Result<_, _>>()?,
            ),
            InterpValue::Record(record) => V::Record(
                record
                    .borrow()
                    .iter()
                    .map(|(name, v)| Ok((name.to_owned(), project(v)?)))
                    .collect::<Result<_, String>>()?,
            ),
            InterpValue::Variant { name, fields } => V::Variant {
                name: name.to_string(),
                fields: fields.iter().map(project).collect::<Result<_, _>>()?,
            },
            InterpValue::OptionSome(item) => V::Variant {
                name: "Some".into(),
                fields: vec![project(item)?],
            },
            InterpValue::Range(value) => V::Record(vec![
                ("start".into(), project(&value.start)?),
                ("end".into(), project(&value.end)?),
                (
                    "include_start".into(),
                    V::Bool(matches!(
                        value.bounds,
                        RangeBounds::ClosedOpen | RangeBounds::ClosedClosed
                    )),
                ),
                (
                    "include_end".into(),
                    V::Bool(matches!(
                        value.bounds,
                        RangeBounds::OpenClosed | RangeBounds::ClosedClosed
                    )),
                ),
            ]),
            _ => super::host_value::interp_to_host_value(value)?,
        })
    }

    pub(crate) fn ui_result_value(
        &mut self,
        output: TypeId,
        operation: Operation,
        value: V,
    ) -> Result<InterpValue, String> {
        let decoded = self
            .plan
            .dispatch
            .host_codecs()
            .decode_ui(self, value, output)?;
        if matches!(operation, Operation::OpenApp | Operation::CloseApp)
            && let Some((owner, _)) = self.task.host_resource_owner()
        {
            self.scheduler.confirm_app(
                owner,
                (operation == Operation::OpenApp).then(|| decoded.clone()),
            );
        }
        if operation == Operation::CloseApp
            && let Some(owner) = self.task.ui_owner.take()
        {
            owner.admitted.set(false);
        }
        Ok(decoded)
    }

    pub(crate) fn ui_host_failure(
        &mut self,
        boundary: PendingHostBoundary,
        error: etas_host::HostError,
    ) -> ControlSignal {
        use etas_host::HostErrorCode;
        self.ui_failure(
            boundary,
            match error.code {
                HostErrorCode::AuthorityDenied => Error::Denied,
                HostErrorCode::Unsupported | HostErrorCode::ProviderUnavailable => {
                    Error::Unsupported
                }
                HostErrorCode::BudgetExceeded => Error::LimitExceeded,
                HostErrorCode::InvalidRequest => Error::InvalidInput,
                _ => Error::Platform,
            },
        )
    }

    pub(crate) fn ui_failure(
        &mut self,
        boundary: PendingHostBoundary,
        error: Error,
    ) -> ControlSignal {
        let Some(ty) = self.plan.dispatch.resolve_type(&["std", "ui", "UiError"]) else {
            return ControlSignal::missing_checked_fact("missing UiError", boundary.span);
        };
        match self.plan.dispatch.host_codecs().decode(error.value(), ty) {
            Ok(value) => self.raise_file_error(ty, value, boundary.continuation, boundary.span),
            Err(reason) => ControlSignal::missing_checked_fact(reason, boundary.span),
        }
    }
}
