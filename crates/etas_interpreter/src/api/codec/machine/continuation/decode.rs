use super::support::*;
use super::*;
mod traversal;
pub(crate) use traversal::continuation_from_snapshot;

fn continuation_leaf_from_snapshot(
    limits: &etas_host::StorageLimits,
    value: &Value,
    checked: &etas_frontend::CheckedProject,
    kind: &str,
) -> Result<ContinuationSnapshot, String> {
    Ok(match kind {
        "complete_record_construction" => ContinuationSnapshot::CompleteRecordConstruction {
            id: required_u64(value, "id")?,
            task: serde_json::from_value(required(value, "task")?.clone())
                .map_err(|error| error.to_string())?,
            owner: serde_json::from_value(required(value, "owner")?.clone())
                .map_err(|error| error.to_string())?,
        },
        "model_text_next" => ContinuationSnapshot::ModelTextNext {
            frame: Box::new(
                crate::api::codec::checkpoint::model_request_frame_from_json(
                    limits,
                    required(value, "frame")?,
                    checked,
                )
                .map_err(|e| e.to_string())?,
            ),
            tail: crate::api::codec::checkpoint::input::model_tail_from_json(required(
                value, "tail",
            )?)
            .map_err(|e| e.to_string())?,
        },
        "default_arguments" => {
            let destination = match required(value, "operation")?.as_str() {
                Some("call") => crate::orchestration::ArgumentDestinationSnapshot::Call {
                    target: match required(value, "target")? {
                        value if value.is_null() => None,
                        value => Some(call_target_snapshot_from_json(limits, value)?),
                    },
                },
                Some("perform") => crate::orchestration::ArgumentDestinationSnapshot::Perform {
                    action: serde_json::from_value(required(value, "action")?.clone())
                        .map_err(|error| error.to_string())?,
                    type_args: required_u32_array(value, "type_args")?
                        .into_iter()
                        .map(HirTypeId)
                        .collect(),
                    source_args: args_from_snapshot(required(value, "args")?)?.into(),
                },
                _ => return Err("default arguments have no invocation destination".into()),
            };
            ContinuationSnapshot::DefaultArguments(Box::new(
                crate::orchestration::DefaultArgumentsSnapshot {
                    tool: value
                        .get("tool")
                        .filter(|value| !value.is_null())
                        .map(|value| {
                            value
                                .as_u64()
                                .and_then(|value| u32::try_from(value).ok())
                                .map(etas_hir::HirItemId)
                                .ok_or("tool binding owner must be a HIR item")
                        })
                        .transpose()?,
                    expr: HirExprId(required_u32(value, "expr")?),
                    parameter_count: required_usize(value, "parameter_count")?,
                    slots: required_u32_array(value, "slots")?,
                    values: required_values(limits, value, "values")?,
                    defaults: serde_json::from_value(required(value, "defaults")?.clone())
                        .map_err(|error| error.to_string())?,
                    next_default: required_usize(value, "next_default")?,
                    destination,
                    span: span_from_snapshot(required(value, "span")?)?,
                    frame: locals_from_snapshot(limits, required(value, "frame")?)?,
                },
            ))
        }
        "agent_controller_step" | "agent_controller_tool" => {
            let decode = |key| {
                crate::api::codec::value::snapshot_from_json_with_limits(
                    limits,
                    required(value, key)?,
                )
                .map_err(|error| error.to_string())
            };
            let state = Box::new(crate::orchestration::AgentControllerSnapshot {
                inference: HirExprId(required_u32(value, "inference")?),
                conversation: decode("conversation")?,
                calls: decode("calls")?,
                next_call: required_usize(value, "next_call")?,
                results: required_values(limits, value, "results")?,
                round: required_usize(value, "round")?,
                repairs: required_usize(value, "repairs")?,
                max_tool_rounds: required_usize(value, "max_tool_rounds")?,
                span: span_from_snapshot(required(value, "span")?)?,
            });
            if kind == "agent_controller_step" {
                ContinuationSnapshot::AgentControllerStep(state)
            } else {
                ContinuationSnapshot::AgentControllerTool(state)
            }
        }
        "tool_invocation_start" | "tool_invocation_result" => {
            use crate::orchestration::ToolInvocationOriginSnapshot as Origin;
            let invocation = Box::new(crate::orchestration::ToolInvocationSnapshot {
                call: match required_str(value, "origin_kind")? {
                    "standard" => Origin::Standard(call_target_snapshot_from_json(
                        limits,
                        required(value, "call")?,
                    )?),
                    "controller" => Origin::Controller {
                        inference: HirExprId(required_u32(required(value, "call")?, "inference")?),
                    },
                    "source" => Origin::Source(
                        crate::api::codec::checkpoint::suspension::decode_evidence(
                            limits,
                            required(value, "call")?,
                        )
                        .map_err(|error| error.to_string())?,
                    ),
                    _ => return Err("invalid tool invocation origin".into()),
                },
                input: crate::api::codec::value::snapshot_from_json_with_limits(
                    limits,
                    required(value, "input")?,
                )
                .map_err(|error| error.to_string())?,
                context: super::super::agent_context::request_from_json(required(
                    value, "context",
                )?)?
                .ok_or("native tool invocation has no checked context")?,
                request: etas_host::HostRequestId(required_u32(value, "request")?),
                span: span_from_snapshot(required(value, "span")?)?,
            });
            if kind == "tool_invocation_start" {
                ContinuationSnapshot::ToolInvocationStart(invocation)
            } else {
                ContinuationSnapshot::ToolInvocationResult(invocation)
            }
        }
        "agent_execution_state" => ContinuationSnapshot::AgentExecutionState(Box::new(
            super::super::agent_context::state_from_json(required(value, "state")?)?,
        )),
        "pack_existential" => ContinuationSnapshot::PackExistential {
            expr: HirExprId(required_u32(value, "expr")?),
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "directory_list_reduction" => ContinuationSnapshot::DirectoryListReduction {
            call: call_target_snapshot_from_json(limits, required(value, "call")?)?,
            args: required_values(limits, value, "args")?,
            max_entries: required_usize(value, "max_entries")?,
            max_bytes: required_usize(value, "max_bytes")?,
            span: span_from_snapshot(required(value, "span")?)?,
        },
        "file_read_reduction" => ContinuationSnapshot::FileReadReduction {
            call: call_target_snapshot_from_json(limits, required(value, "call")?)?,
            args: required_values(limits, value, "args")?,
            limit: required_usize(value, "limit")?,
            span: span_from_snapshot(required(value, "span")?)?,
        },
        "task_resume" => ContinuationSnapshot::TaskResume {
            id: required_u32(value, "id")?,
        },
        "program_resume" => ContinuationSnapshot::ProgramResume {
            id: required_u32(value, "id")?,
        },
        "residual_scope" => ContinuationSnapshot::ResidualScope {
            scope: required_u32(value, "scope")?,
        },
        "residual_outcome" => ContinuationSnapshot::ResidualOutcome {
            attempt: required_u32(value, "attempt")?,
        },
        "stream_read_reduction" => ContinuationSnapshot::StreamReadReduction {
            call: call_target_snapshot_from_json(limits, required(value, "call")?)?,
            args: required_values(limits, value, "args")?,
            limit: required_usize(value, "limit")?,
            deadline_unix_ms: match required(value, "deadline_unix_ms")? {
                Value::Null => None,
                deadline => Some(
                    deadline
                        .as_u64()
                        .ok_or("stream reducer deadline must be u64 or null")?,
                ),
            },
            body: crate::api::codec::value::snapshot_from_json_with_limits(
                limits,
                required(value, "body")?,
            )
            .map_err(|error| error.to_string())?,
            span: span_from_snapshot(required(value, "span")?)?,
        },
        "scope_exit" => ContinuationSnapshot::ScopeExit {
            block: HirBlockId(required_u32(value, "block")?),
            keep: required_u32_array(value, "keep")?
                .into_iter()
                .map(SymbolId)
                .collect(),
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "continue_block" => ContinuationSnapshot::ContinueBlock {
            block: HirBlockId(required_u32(value, "block")?),
            next_stmt_index: required_usize(value, "next_stmt_index")?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "bind" => ContinuationSnapshot::Bind {
            block: HirBlockId(required_u32(value, "block")?),
            next_stmt_index: required_usize(value, "next_stmt_index")?,
            pat: HirPatId(required_u32(value, "pat")?),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "assign" => ContinuationSnapshot::Assign {
            block: HirBlockId(required_u32(value, "block")?),
            next_stmt_index: required_usize(value, "next_stmt_index")?,
            target: HirExprId(required_u32(value, "target")?),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "assign_target_index" => ContinuationSnapshot::AssignTargetIndex {
            block: HirBlockId(required_u32(value, "block")?),
            next_stmt_index: required_usize(value, "next_stmt_index")?,
            root_symbol: SymbolId(required_u32(value, "root_symbol")?),
            segments: local_place_segments_from_snapshot(limits, required(value, "segments")?)?,
            components: local_place_components_from_snapshot(required(value, "components")?)?,
            next_component_index: required_usize(value, "next_component_index")?,
            new_value: crate::api::codec::value::snapshot_from_json_with_limits(
                limits,
                required(value, "new_value")?,
            )
            .map_err(|error| error.to_string())?,
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "field_receiver" => ContinuationSnapshot::FieldReceiver {
            expr: HirExprId(required_u32(value, "expr")?),
            field: required_str(value, "field")?.to_owned(),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "unary" => ContinuationSnapshot::Unary {
            op: unary_op_from_name(required_str(value, "op")?)?,
            span: span_from_snapshot(required(value, "span")?)?,
        },
        "binary_left" => ContinuationSnapshot::BinaryLeft {
            op: binary_op_from_name(required_str(value, "op")?)?,
            rhs: HirExprId(required_u32(value, "rhs")?),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "binary_right" => ContinuationSnapshot::BinaryRight {
            op: binary_op_from_name(required_str(value, "op")?)?,
            left: crate::api::codec::value::snapshot_from_json_with_limits(
                limits,
                required(value, "left")?,
            )
            .map_err(|error| error.to_string())?,
            span: span_from_snapshot(required(value, "span")?)?,
        },
        "aggregate_element" => ContinuationSnapshot::AggregateElement {
            expr: HirExprId(required_u32(value, "expr")?),
            next_index: required_usize(value, "next_index")?,
            values: required_values(limits, value, "values")?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "list_cons_head" => ContinuationSnapshot::ListConsHead {
            tail: HirExprId(required_u32(value, "tail")?),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "list_cons_tail" => ContinuationSnapshot::ListConsTail {
            head: crate::api::codec::value::snapshot_from_json_with_limits(
                limits,
                required(value, "head")?,
            )
            .map_err(|error| error.to_string())?,
            span: span_from_snapshot(required(value, "span")?)?,
        },
        "range_start" => ContinuationSnapshot::RangeStart {
            end: HirExprId(required_u32(value, "end")?),
            bounds: range_bounds_from_name(required_str(value, "bounds")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "range_end" => ContinuationSnapshot::RangeEnd {
            start: crate::api::codec::value::snapshot_from_json_with_limits(
                limits,
                required(value, "start")?,
            )
            .map_err(|error| error.to_string())?,
            bounds: range_bounds_from_name(required_str(value, "bounds")?)?,
        },
        "record_field" => ContinuationSnapshot::RecordField {
            expr: HirExprId(required_u32(value, "expr")?),
            nominal_type: optional_u32(value, "nominal_type")?.map(etas_types::TypeId),
            variant_symbol: optional_u32(value, "variant_symbol")?.map(etas_hir::SymbolId),
            next_index: required_usize(value, "next_index")?,
            values: record_values_from_snapshot(limits, required(value, "values")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "map_key" => ContinuationSnapshot::MapKey {
            expr: HirExprId(required_u32(value, "expr")?),
            index: required_usize(value, "index")?,
            values: map_values_from_snapshot(limits, required(value, "values")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "map_value" => ContinuationSnapshot::MapValue {
            expr: HirExprId(required_u32(value, "expr")?),
            index: required_usize(value, "index")?,
            key: crate::api::codec::value::snapshot_from_json_with_limits(
                limits,
                required(value, "key")?,
            )
            .map_err(|error| error.to_string())?,
            values: map_values_from_snapshot(limits, required(value, "values")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "index_base" => ContinuationSnapshot::IndexBase {
            expr: HirExprId(required_u32(value, "expr")?),
            index: HirExprId(required_u32(value, "index")?),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "index_value" => ContinuationSnapshot::IndexValue {
            expr: HirExprId(required_u32(value, "expr")?),
            base: crate::api::codec::value::snapshot_from_json_with_limits(
                limits,
                required(value, "base")?,
            )
            .map_err(|error| error.to_string())?,
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "slice_base" => ContinuationSnapshot::SliceBase {
            eval: slice_eval_from_snapshot(required(value, "eval")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "slice_start" => ContinuationSnapshot::SliceStart {
            eval: slice_eval_from_snapshot(required(value, "eval")?)?,
            base: crate::api::codec::value::snapshot_from_json_with_limits(
                limits,
                required(value, "base")?,
            )
            .map_err(|error| error.to_string())?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "slice_end" => ContinuationSnapshot::SliceEnd {
            eval: slice_eval_from_snapshot(required(value, "eval")?)?,
            base: crate::api::codec::value::snapshot_from_json_with_limits(
                limits,
                required(value, "base")?,
            )
            .map_err(|error| error.to_string())?,
            start: crate::api::codec::value::snapshot_from_json_with_limits(
                limits,
                required(value, "start")?,
            )
            .map_err(|error| error.to_string())?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "method_receiver" => ContinuationSnapshot::MethodReceiver {
            expr: HirExprId(required_u32(value, "expr")?),
            method: required_str(value, "method")?.to_owned(),
            type_args: required_u32_array(value, "type_args")?
                .into_iter()
                .map(HirTypeId)
                .collect(),
            args: args_from_snapshot(required(value, "args")?)?.into(),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "prompt_value_method_arg" => ContinuationSnapshot::PromptValueMethodArg {
            messages: prompt_messages_from_snapshot(required(value, "messages")?)?,
            method: required_str(value, "method")?.to_owned(),
            role: prompt_role_from_name(required_str(value, "role")?)?,
            allow_plain_system_content: required_bool(value, "allow_plain_system_content")?,
            span: span_from_snapshot(required(value, "span")?)?,
        },
        "callee_eval" => ContinuationSnapshot::CalleeEval {
            call: HirExprId(required_u32(value, "call")?),
            args: args_from_snapshot(required(value, "args")?)?.into(),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "pipeline_stage_target" => ContinuationSnapshot::PipelineStageTarget {
            expr: HirExprId(required_u32(value, "expr")?),
            next_stage_index: required_usize(value, "next_stage_index")?,
            targets: call_target_snapshots_from_json(limits, required(value, "targets")?)?,
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "call_args" => ContinuationSnapshot::CallArgs {
            call: HirExprId(required_u32(value, "call")?),
            target: match required(value, "target")? {
                v if v.is_null() => None,
                v => Some(call_target_snapshot_from_json(limits, v)?),
            },
            args: args_from_snapshot(required(value, "args")?)?.into(),
            next_arg_index: required_usize(value, "next_arg_index")?,
            evaluated_args: required_values(limits, value, "evaluated_args")?,
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "variant_args" => ContinuationSnapshot::VariantArgs {
            variant_symbol: SymbolId(required_u32(value, "variant_symbol")?),
            args: args_from_snapshot(required(value, "args")?)?,
            next_arg_index: required_usize(value, "next_arg_index")?,
            evaluated_args: required_values(limits, value, "evaluated_args")?,
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "perform_args" => {
            let expr = HirExprId(required_u32(value, "expr")?);
            let Some(etas_hir::HirExpr::Perform {
                action, args, span, ..
            }) = checked.hir.exprs.get(expr)
            else {
                return Err(format!(
                    "machine perform continuation expression {} is not a perform node",
                    expr.0
                ));
            };
            ContinuationSnapshot::PerformArgs {
                expr,
                action: action.as_ref().clone(),
                type_args: required_u32_array(value, "type_args")?
                    .into_iter()
                    .map(HirTypeId)
                    .collect(),
                args: std::sync::Arc::from(args.as_slice()),
                next_arg_index: required_usize(value, "next_arg_index")?,
                evaluated_args: required_values(limits, value, "evaluated_args")?,
                span: *span,
                frame: locals_from_snapshot(limits, required(value, "frame")?)?,
            }
        }
        "if_expr" => ContinuationSnapshot::IfExpr {
            then_block: HirBlockId(required_u32(value, "then_block")?),
            else_branch: optional_else_branch(value, "else_branch")?,
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "if_stmt" => ContinuationSnapshot::IfStmt {
            block: HirBlockId(required_u32(value, "block")?),
            next_stmt_index: required_usize(value, "next_stmt_index")?,
            then_block: HirBlockId(required_u32(value, "then_block")?),
            else_branch: optional_else_branch(value, "else_branch")?,
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "match_expr" => ContinuationSnapshot::MatchExpr {
            arms: match_arms_from_snapshot(required(value, "arms")?)?,
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "match_stmt" => ContinuationSnapshot::MatchStmt {
            block: HirBlockId(required_u32(value, "block")?),
            next_stmt_index: required_usize(value, "next_stmt_index")?,
            arms: match_arms_from_snapshot(required(value, "arms")?)?,
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "handle_handler" => ContinuationSnapshot::HandleHandler {
            handle_expr: HirExprId(required_u32(value, "handle_expr")?),
            body: HirExprId(required_u32(value, "body")?),
            handler: HirExprId(required_u32(value, "handler")?),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "pipeline_input" => ContinuationSnapshot::PipelineInput {
            expr: HirExprId(required_u32(value, "expr")?),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "pipeline_target" => ContinuationSnapshot::PipelineTarget {
            expr: HirExprId(required_u32(value, "expr")?),
            input: crate::api::codec::value::snapshot_from_json_with_limits(
                limits,
                required(value, "input")?,
            )
            .map_err(|error| error.to_string())?,
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "composed_call" => ContinuationSnapshot::ComposedCall {
            site: {
                let value = required(value, "site")?;
                if value.is_null() {
                    None
                } else {
                    Some(super::super::call_site_from_json(limits, value)?)
                }
            },
            remaining: call_target_snapshots_from_json(limits, required(value, "remaining")?)?,
            span: span_from_snapshot(required(value, "span")?)?,
        },
        "try_expr" => ContinuationSnapshot::TryExpr {
            expr: HirExprId(required_u32(value, "expr")?),
            result_type: etas_types::TypeId(required_u32(value, "result_type")?),
            span: span_from_snapshot(required(value, "span")?)?,
        },
        "memory_clear_delete_all" => ContinuationSnapshot::MemoryClearDeleteAll {
            region_stable_id: required_str(value, "region_stable_id")?.to_owned(),
            path: required_string_array(value, "path")?,
            span: span_from_snapshot(required(value, "span")?)?,
        },
        "memory_clear_delete_next" => ContinuationSnapshot::MemoryClearDeleteNext {
            region_stable_id: required_str(value, "region_stable_id")?.to_owned(),
            path: required_string_array(value, "path")?,
            remaining_keys: required_values(limits, value, "remaining_keys")?,
            next_index: required_usize(value, "next_index")?,
            span: span_from_snapshot(required(value, "span")?)?,
        },
        "for_loop" => ContinuationSnapshot::ForLoop {
            max_iterations: serde_json::from_value(required(value, "max_iterations")?.clone())
                .map_err(|error| error.to_string())?,
            pat: HirPatId(required_u32(value, "pat")?),
            source: optional_value(limits, value, "source")?,
            text_cursor: match required(value, "text_cursor")? {
                Value::Null => None,
                cursor => Some(
                    crate::api::codec::value::text_cursor_from_json(cursor)
                        .map_err(|error| error.to_string())?,
                ),
            },
            next_index: required_usize(value, "next_index")?,
            body: HirBlockId(required_u32(value, "body")?),
            loop_scope: required_u32_array(value, "loop_scope")?
                .into_iter()
                .map(SymbolId)
                .collect(),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "source_for_loop" => ContinuationSnapshot::SourceForLoop {
            max_iterations: serde_json::from_value(required(value, "max_iterations")?.clone())
                .map_err(|error| error.to_string())?,
            iter: HirExprId(required_u32(value, "iter")?),
            pat: HirPatId(required_u32(value, "pat")?),
            source: optional_value(limits, value, "source")?,
            awaiting_step: required_bool(value, "awaiting_step")?,
            next_index: required_usize(value, "next_index")?,
            body: HirBlockId(required_u32(value, "body")?),
            loop_scope: required_u32_array(value, "loop_scope")?
                .into_iter()
                .map(SymbolId)
                .collect(),
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "while_loop" => ContinuationSnapshot::WhileLoop {
            iteration_budget: serde_json::from_value(required(value, "iteration_budget")?.clone())
                .map_err(|error| error.to_string())?,
            cond: HirExprId(required_u32(value, "cond")?),
            body: HirBlockId(required_u32(value, "body")?),
            resume_after_body: required_bool(value, "resume_after_body")?,
            span: span_from_snapshot(required(value, "span")?)?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "retry_attempt" => ContinuationSnapshot::RetryAttempt {
            max_attempts: serde_json::from_value(required(value, "max_attempts")?.clone())
                .map_err(|error| error.to_string())?,
            retry: RetryAttemptRecord {
                id: RetryAttemptId(required_u32(value, "retry_id")?),
                ordinal: required_u32(value, "retry_ordinal")?,
            },
            body: HirBlockId(required_u32(value, "body")?),
            next_attempt: required_usize(value, "next_attempt")?,
            block: HirBlockId(required_u32(value, "block")?),
            next_stmt_index: required_usize(value, "next_stmt_index")?,
            frame: locals_from_snapshot(limits, required(value, "frame")?)?,
        },
        "agent_inference" => ContinuationSnapshot::AgentInference {
            expr: HirExprId(required_u32(value, "expr")?),
            span: span_from_snapshot(required(value, "span")?)?,
            model_policy: Box::new(
                optional_model_policy(value, "model_policy")?
                    .ok_or("inference continuation requires scoped model policy")?,
            ),
        },
        "restore_model_policy"
        | "handle_boundary"
        | "handler_dispatch"
        | "reenter_handler"
        | "scoped_model_policy"
        | "call_boundary"
        | "chain" => {
            return Err("continuation decoder expected a leaf, not an owned edge".into());
        }
        "return" => ContinuationSnapshot::Return,
        "resume" => ContinuationSnapshot::Resume,
        "finish" => ContinuationSnapshot::Finish,
        "restore_handler_arms" => ContinuationSnapshot::RestoreHandlerArms {
            scope_id: crate::orchestration::HandlerScopeId(required_u32(value, "scope_id")?),
            handlers: required(value, "handlers")?
                .as_array()
                .ok_or("expected handler arms")?
                .iter()
                .map(handler_arm_from_snapshot)
                .collect::<Result<_, _>>()?,
        },
        "block_value" => ContinuationSnapshot::BlockValue,
        other => return Err(format!("unknown machine continuation `{other}`")),
    })
}
