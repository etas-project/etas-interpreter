use super::*;
mod store;
pub(crate) use store::ReplayLedger;

impl<'a> EvalContext<'a> {
    pub(crate) fn completed_host_boundary_kind(
        &self,
        occurrence: &crate::orchestration::BoundaryOccurrenceId,
    ) -> Option<&str> {
        self.completed_host_boundaries
            .get(occurrence)
            .map(|boundary| boundary.kind.as_ref())
    }

    pub(crate) fn record_completed_host_boundary(
        &mut self,
        occurrence: crate::orchestration::BoundaryOccurrenceId,
        kind: &str,
        key: etas_host::replay::ReplayFingerprint,
        result: impl Into<crate::orchestration::CompletedHostBoundaryResult>,
        span: Span,
    ) -> Result<(), crate::control::ExecutionFault> {
        self.completed_host_boundaries
            .record(occurrence, kind, key, result.into())
            .map_err(|reason| {
                crate::control::ExecutionFault::new(
                    AnalysisDiagnosticCode::MissingCheckedFact,
                    span,
                    reason,
                )
            })
    }

    pub(crate) fn completed_host_boundary_result(
        &self,
        occurrence: &crate::orchestration::BoundaryOccurrenceId,
        kind: &str,
        key: &etas_host::replay::ReplayFingerprint,
        span: Span,
    ) -> Result<Option<InterpValue>, crate::control::ExecutionFault> {
        let Some(completed) = self.checked_completed_boundary(occurrence, kind, key, span)? else {
            return Ok(None);
        };
        match completed.as_ref() {
            crate::orchestration::CompletedHostBoundaryResult::Runtime(result) => {
                Ok(Some(result.clone()))
            }
            _ => Err(replay_fault(
                span,
                "recorded boundary has a different result ABI",
            )),
        }
    }

    pub(crate) fn checked_completed_boundary(
        &self,
        occurrence: &crate::orchestration::BoundaryOccurrenceId,
        kind: &str,
        key: &etas_host::replay::ReplayFingerprint,
        span: Span,
    ) -> Result<
        Option<std::borrow::Cow<'_, crate::orchestration::CompletedHostBoundaryResult>>,
        crate::control::ExecutionFault,
    > {
        let Some(completed) = self.completed_host_boundaries.get(occurrence) else {
            return Ok(None);
        };
        if completed.kind.as_ref() != kind || completed.key != *key {
            return Err(replay_fault(
                span,
                "recorded boundary request fingerprint does not match the current request",
            ));
        }
        Ok(Some(completed.result()))
    }
}

fn replay_fault(span: Span, message: &str) -> crate::control::ExecutionFault {
    crate::control::ExecutionFault::new(AnalysisDiagnosticCode::MissingCheckedFact, span, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestration::{
        BoundaryOccurrenceId, CompletedHostBoundary, CompletedHostBoundaryResult,
    };

    fn completion(value: i32) -> CompletedHostBoundary {
        CompletedHostBoundary {
            occurrence: BoundaryOccurrenceId::HostRequest(etas_host::HostRequestId(0)),
            kind: "memory".into(),
            key: etas_host::replay::ReplayFingerprint::from_bytes([1; 32]),
            result: CompletedHostBoundaryResult::Runtime(InterpValue::i32(value)),
        }
    }

    fn upsert_boundary(
        ledger: &mut ReplayLedger,
        b: CompletedHostBoundary,
    ) -> Result<(), &'static str> {
        ledger.record(b.occurrence, &b.kind, b.key, b.result)
    }
    #[test]
    fn clock_receipts_depend_on_checkpoint_reachability() {
        for (body, expected) in [
            ("flow main() -> unit { return; }", false),
            (
                r#"import std.runtime.{checkpoint};
                flow save() -> unit { checkpoint("time"); }
                flow main() -> unit { save(); }"#,
                true,
            ),
        ] {
            let checked =
                crate::testing::project::checked_project(&format!("module app.main; {body}"));
            let plan = crate::Interpreter
                .plan(&checked, crate::api::PlanOptions)
                .plan
                .unwrap();
            assert_eq!(plan.may_checkpoint(), expected);
        }
    }

    #[test]
    fn replay_completion_updates_one_occurrence_without_changing_old_snapshots() {
        let mut ledger = ReplayLedger::default();
        upsert_boundary(&mut ledger, completion(1)).unwrap();
        let snapshot = ledger.snapshot();
        upsert_boundary(&mut ledger, completion(2)).unwrap();
        assert_eq!(ledger.snapshot().len(), 1);
        assert!(
            matches!(&ledger.snapshot()[0].result, CompletedHostBoundaryResult::Runtime(value) if value == &InterpValue::i32(2))
        );
        assert!(
            matches!(&snapshot[0].result, CompletedHostBoundaryResult::Runtime(value) if value == &InterpValue::i32(1))
        );
    }

    #[test]
    fn replay_completion_rejects_changed_request_identity_and_result_abi() {
        for case in 0..3 {
            let mut ledger = ReplayLedger::default();
            upsert_boundary(&mut ledger, completion(1)).unwrap();
            let mut changed = completion(2);
            match case {
                0 => changed.kind = "command".into(),
                1 => changed.key = etas_host::replay::ReplayFingerprint::from_bytes([2; 32]),
                2 => changed.result = CompletedHostBoundaryResult::Host(etas_host::HostValue::Unit),
                _ => unreachable!(),
            }
            assert!(upsert_boundary(&mut ledger, changed).is_err());
            assert_eq!(ledger.snapshot().len(), 1);
            assert!(
                matches!(&ledger.snapshot()[0].result, CompletedHostBoundaryResult::Runtime(value) if value == &InterpValue::i32(1))
            );
        }
    }

    #[test]
    fn replay_lookup_rejects_mismatch_instead_of_turning_it_into_a_cache_miss() {
        let checked = crate::testing::project::checked_project(
            "module app.main; flow main() -> unit { return; }",
        );
        let plan = crate::Interpreter
            .plan(&checked, crate::api::PlanOptions)
            .plan
            .unwrap();
        let lowered_fixture_94 = crate::testing::lowered(&checked);
        let (program, mut state) = EvalContextInput {
            replay_keys: super::super::replay::RunReplayKeys::start(
                &crate::api::RunOptions::default(),
            )
            .unwrap(),
            code_definitions: None,
            syntax_limits: Default::default(),
            storage_limits: Default::default(),
            event_observer: None,
            execution: etas_host::execution::ExecutionScope::new_owned(),
            checked: &lowered_fixture_94.runtime,
            plan: &plan,
            host_context: Default::default(),
            model_policy: Default::default(),
            execution_limits: Default::default(),
            cpu_threads: std::num::NonZeroUsize::MIN,
            runtime: None,
            cpu_min_work: 10_000,
            consumed_steps: 0,
            current_session: None,
            entry_item: checked.entry.unwrap(),
            entry_args: &[],
        }
        .into_parts();
        let original = completion(1);
        upsert_boundary(&mut state.completed_host_boundaries, original.clone()).unwrap();
        let ctx = EvalContext::new(program, &mut state);
        let span = item_span(&checked, checked.entry.unwrap());
        assert_eq!(
            ctx.completed_host_boundary_result(&original.occurrence, "memory", &original.key, span)
                .unwrap(),
            Some(InterpValue::i32(1))
        );
        assert!(
            ctx.completed_host_boundary_result(
                &original.occurrence,
                "approval",
                &original.key,
                span
            )
            .is_err()
        );
        assert!(
            ctx.completed_host_boundary_result(
                &original.occurrence,
                "memory",
                &etas_host::replay::ReplayFingerprint::from_bytes([2; 32]),
                span
            )
            .is_err()
        );
        assert!(
            ctx.completed_host_boundary_result(
                &BoundaryOccurrenceId::HostRequest(etas_host::HostRequestId(1)),
                "memory",
                &original.key,
                span
            )
            .unwrap()
            .is_none()
        );
    }
}
