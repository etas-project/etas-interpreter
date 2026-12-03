use super::support::*;
use super::*;
use crate::api::codec::snapshot::{Node, Pending, write_object};
use crate::orchestration::ContinuationSnapshot as Continuation;

macro_rules! object {
    ($slot:ident, $pending:ident; $($key:literal: $value:expr),* $(,)?) => {
        write_object([$(($key, ($value).into())),*], $slot, $pending)
    };
}
pub(in crate::api::codec) fn write_continuation<'a>(
    continuation: &'a Continuation,
    slot: &'a mut Value,
    pending: &mut Pending<'a>,
    budget: &mut crate::api::codec::snapshot::EncodingBudget,
) -> Result<(), crate::api::codec::InterpreterCodecError> {
    match continuation {
        Continuation::CompleteRecordConstruction { id, task, owner } => {
            *slot = json!({ "kind": "complete_record_construction", "id": id, "task": task, "owner": owner });
        }
        Continuation::DefaultArguments(state) => {
            let (operation, target, action, type_args, args) = match &state.destination {
                crate::orchestration::ArgumentDestinationSnapshot::Call { target } => {
                    ("call", target.as_ref(), None, &[][..], &[][..])
                }
                crate::orchestration::ArgumentDestinationSnapshot::Perform {
                    action,
                    type_args,
                    source_args,
                } => (
                    "perform",
                    None,
                    Some(action),
                    type_args.as_slice(),
                    source_args.as_ref(),
                ),
            };
            object! { slot, pending;
                "kind": json!("default_arguments"), "tool": json!(state.tool.map(|item| item.0)), "operation": json!(operation), "expr": json!(state.expr.0),
                "parameter_count": json!(state.parameter_count), "slots": json!(state.slots), "values": Node::Values(&state.values),
                "defaults": json!(state.defaults), "next_default": json!(state.next_default),
                "target": target.map(Node::CallTarget), "action": json!(action),
                "type_args": json!(type_args.iter().map(|ty| ty.0).collect::<Vec<_>>()),
                "args": json!(args.iter().map(arg_snapshot).collect::<Vec<_>>()),
                "span": json!(span_snapshot(state.span)), "frame": Node::Frame(&state.frame),
            }
        }
        Continuation::AgentControllerStep(state) | Continuation::AgentControllerTool(state) => {
            object! { slot, pending;
                "kind": json!(if matches!(continuation, Continuation::AgentControllerStep(_)) { "agent_controller_step" } else { "agent_controller_tool" }),
                "inference": json!(state.inference.0), "conversation": Node::Value(&state.conversation),
                "calls": Node::Value(&state.calls), "next_call": json!(state.next_call), "results": Node::Values(&state.results),
                "round": json!(state.round), "repairs": json!(state.repairs), "max_tool_rounds": json!(state.max_tool_rounds), "span": json!(span_snapshot(state.span)),
            }
        }
        Continuation::ToolInvocationStart(invocation)
        | Continuation::ToolInvocationResult(invocation) => {
            use crate::orchestration::ToolInvocationOriginSnapshot as Origin;
            let (kind, call): (&str, crate::api::codec::snapshot::Field<'a>) = match &invocation
                .call
            {
                Origin::Standard(call) => ("standard", Node::CallTarget(call).into()),
                Origin::Controller { inference } => {
                    ("controller", json!({"inference":inference.0}).into())
                }
                Origin::Source(evidence) => (
                    "source",
                    crate::api::codec::checkpoint::suspension::encode_evidence(evidence, budget)?
                        .into(),
                ),
            };
            object! { slot, pending;
            "kind": json!(if matches!(continuation, Continuation::ToolInvocationStart(_)) { "tool_invocation_start" } else { "tool_invocation_result" }),
            "origin_kind": json!(kind), "call": call, "input": Node::Value(&invocation.input),
            "context": json!(super::super::agent_context::request_json(Some(&invocation.context))),
            "request": json!(invocation.request.0), "span": json!(span_snapshot(invocation.span)),
            }
        }
        Continuation::AgentExecutionState(state) => {
            *slot = json!({ "kind": "agent_execution_state", "state": super::super::agent_context::state_json(state) });
        }
        Continuation::AgentExecutionScope { state, inner } => object! { slot, pending;
            "kind": json!("agent_execution_scope"),
            "state": json!(super::super::agent_context::state_json(state)),
            "inner": Node::Continuation(inner),
        },
        Continuation::PackExistential { expr, frame } => object! { slot, pending;
            "kind": json!("pack_existential"), "expr": json!(expr.0), "frame": Node::Frame(frame),
        },
        Continuation::DirectoryListReduction {
            call,
            args,
            max_entries,
            max_bytes,
            span,
        } => object! { slot, pending;
            "kind": json!("directory_list_reduction"), "call": Node::CallTarget(call), "args": Node::Values(args),
            "max_entries": json!(max_entries), "max_bytes": json!(max_bytes), "span": json!(span_snapshot(*span)),
        },
        Continuation::FileReadReduction {
            call,
            args,
            limit,
            span,
        } => object! { slot, pending;
            "kind": json!("file_read_reduction"), "call": Node::CallTarget(call),
            "args": Node::Values(args), "limit": json!(limit), "span": json!(span_snapshot(*span)),
        },
        Continuation::ModelTextNext { frame, tail } => {
            *slot = json!({"kind":"model_text_next","frame":crate::api::codec::checkpoint::model_request_frame_json(frame,budget)?,
                "tail":crate::api::codec::checkpoint::input::model_tail_json(tail,budget)?});
        }
        Continuation::TaskResume { id } => object! { slot, pending;
            "kind": json!("task_resume"), "id": json!(id)
        },
        Continuation::ProgramResume { id } => object! { slot, pending;
            "kind": json!("program_resume"), "id": json!(id),
        },
        Continuation::ResidualScope { scope } => object! { slot, pending;
            "kind": json!("residual_scope"), "scope": json!(scope),
        },
        Continuation::ResidualOutcome { attempt } => object! { slot, pending;
            "kind": json!("residual_outcome"), "attempt": json!(attempt),
        },
        Continuation::StreamReadReduction {
            call,
            args,
            limit,
            deadline_unix_ms,
            body,
            span,
        } => object! { slot, pending;
            "kind": json!("stream_read_reduction"),
            "call": Node::CallTarget(call),
            "args": Node::Values(args),
            "limit": json!(limit),
            "deadline_unix_ms": json!(deadline_unix_ms),
            "body": Node::Value(body),
            "span": json!(span_snapshot(*span)),
        },
        Continuation::ScopeExit { block, keep, frame } => object! { slot, pending;
            "kind": json!("scope_exit"), "block": json!(block.0),
            "keep": json!(keep.iter().map(|symbol| symbol.0).collect::<Vec<_>>()),
            "frame": Node::Frame(frame),
        },
        Continuation::ContinueBlock {
            block,
            next_stmt_index,
            frame,
        } => object! { slot, pending;
            "kind": json!("continue_block"),
            "block": json!(block.0),
            "next_stmt_index": json!(next_stmt_index),
            "frame": Node::Frame(frame),
        },
        Continuation::Bind {
            block,
            next_stmt_index,
            pat,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("bind"),
            "block": json!(block.0),
            "next_stmt_index": json!(next_stmt_index),
            "pat": json!(pat.0),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::Assign {
            block,
            next_stmt_index,
            target,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("assign"),
            "block": json!(block.0),
            "next_stmt_index": json!(next_stmt_index),
            "target": json!(target.0),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::AssignTargetIndex {
            block,
            next_stmt_index,
            root_symbol,
            segments,
            components,
            next_component_index,
            new_value,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("assign_target_index"),
            "block": json!(block.0),
            "next_stmt_index": json!(next_stmt_index),
            "root_symbol": json!(root_symbol.0),
            "segments": Node::LocalSegments(segments),
            "components": json!(components.iter().map(local_place_component_snapshot).collect::<Vec<_>>()),
            "next_component_index": json!(next_component_index),
            "new_value": Node::Value(new_value),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::FieldReceiver {
            expr,
            field,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("field_receiver"),
            "expr": json!(expr.0),
            "field": json!(field),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::Unary { op, span } => {
            object! { slot, pending;
            "kind": json!("unary"),
                "op": json!(unary_op_name(*op)),
                "span": json!(span_snapshot(*span)),
            }
        }
        Continuation::BinaryLeft {
            op,
            rhs,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("binary_left"),
            "op": json!(binary_op_name(*op)),
            "rhs": json!(rhs.0),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::BinaryRight { op, left, span } => {
            object! { slot, pending;
            "kind": json!("binary_right"),
                "op": json!(binary_op_name(*op)),
                "left": Node::Value(left),
                "span": json!(span_snapshot(*span)),
            }
        }
        Continuation::AggregateElement {
            expr,
            next_index,
            values,
            frame,
        } => object! { slot, pending;
            "kind": json!("aggregate_element"),
            "expr": json!(expr.0),
            "next_index": json!(next_index),
            "values": Node::Values(values),
            "frame": Node::Frame(frame),
        },
        Continuation::ListConsHead { tail, span, frame } => {
            object! { slot, pending;
            "kind": json!("list_cons_head"),
                "tail": json!(tail.0),
                "span": json!(span_snapshot(*span)),
                "frame": Node::Frame(frame),
            }
        }
        Continuation::ListConsTail { head, span } => {
            object! { slot, pending;
            "kind": json!("list_cons_tail"),
                "head": Node::Value(head),
                "span": json!(span_snapshot(*span)),
            }
        }
        Continuation::RangeStart { end, bounds, frame } => {
            object! { slot, pending;
            "kind": json!("range_start"),
                "end": json!(end.0),
                "bounds": json!(range_bounds_name(*bounds)),
                "frame": Node::Frame(frame),
            }
        }
        Continuation::RangeEnd { start, bounds } => {
            object! { slot, pending;
            "kind": json!("range_end"),
                "start": Node::Value(start),
                "bounds": json!(range_bounds_name(*bounds)),
            }
        }
        Continuation::RecordField {
            expr,
            nominal_type,
            variant_symbol,
            next_index,
            values,
            frame,
        } => object! { slot, pending;
            "kind": json!("record_field"),
            "expr": json!(expr.0),
            "nominal_type": json!(nominal_type.map(|ty| ty.0)),
            "variant_symbol": json!(variant_symbol.map(|symbol| symbol.0)),
            "next_index": json!(next_index),
            "values": Node::NamedValues(values),
            "frame": Node::Frame(frame),
        },
        Continuation::MapKey {
            expr,
            index,
            values,
            frame,
        } => object! { slot, pending;
            "kind": json!("map_key"),
            "expr": json!(expr.0),
            "index": json!(index),
            "values": Node::Pairs(values),
            "frame": Node::Frame(frame),
        },
        Continuation::MapValue {
            expr,
            index,
            key,
            values,
            frame,
        } => object! { slot, pending;
            "kind": json!("map_value"),
            "expr": json!(expr.0),
            "index": json!(index),
            "key": Node::Value(key),
            "values": Node::Pairs(values),
            "frame": Node::Frame(frame),
        },
        Continuation::IndexBase {
            expr,
            index,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("index_base"),
            "expr": json!(expr.0),
            "index": json!(index.0),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::IndexValue {
            expr,
            base,
            span,
            frame,
        } => {
            object! { slot, pending;
            "kind": json!("index_value"),
                "expr": json!(expr.0),
                "base": Node::Value(base),
                "span": json!(span_snapshot(*span)),
                "frame": Node::Frame(frame),
            }
        }
        Continuation::SliceBase { eval, frame } => {
            object! { slot, pending;
            "kind": json!("slice_base"),
                "eval": json!(slice_eval_snapshot(eval)),
                "frame": Node::Frame(frame),
            }
        }
        Continuation::SliceStart { eval, base, frame } => {
            object! { slot, pending;
            "kind": json!("slice_start"),
                "eval": json!(slice_eval_snapshot(eval)),
                "base": Node::Value(base),
                "frame": Node::Frame(frame),
            }
        }
        Continuation::SliceEnd {
            eval,
            base,
            start,
            frame,
        } => {
            object! { slot, pending;
            "kind": json!("slice_end"),
                "eval": json!(slice_eval_snapshot(eval)),
                "base": Node::Value(base),
                "start": Node::Value(start),
                "frame": Node::Frame(frame),
            }
        }
        Continuation::MethodReceiver {
            expr,
            method,
            type_args,
            args,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("method_receiver"),
            "expr": json!(expr.0),
            "method": json!(method),
            "type_args": json!(type_args.iter().map(|ty| ty.0).collect::<Vec<_>>()),
            "args": json!(args.iter().map(arg_snapshot).collect::<Vec<_>>()),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::PromptValueMethodArg {
            messages,
            method,
            role,
            allow_plain_system_content,
            span,
        } => object! { slot, pending;
            "kind": json!("prompt_value_method_arg"),
            "messages": json!(messages.iter().map(prompt_message_snapshot).collect::<Vec<_>>()),
            "method": json!(method),
            "role": json!(prompt_role_name(*role)),
            "allow_plain_system_content": json!(allow_plain_system_content),
            "span": json!(span_snapshot(*span)),
        },
        Continuation::CalleeEval {
            call,
            args,
            span,
            frame,
        } => {
            object! { slot, pending;
            "kind": json!("callee_eval"),
                "call": json!(call.0),
                "args": json!(args.iter().map(arg_snapshot).collect::<Vec<_>>()),
                "span": json!(span_snapshot(*span)),
                "frame": Node::Frame(frame),
            }
        }
        Continuation::PipelineStageTarget {
            expr,
            next_stage_index,
            targets,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("pipeline_stage_target"),
            "expr": json!(expr.0),
            "next_stage_index": json!(next_stage_index),
            "targets": Node::CallTargets(targets),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::CallArgs {
            call,
            target,
            args,
            next_arg_index,
            evaluated_args,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("call_args"),
            "call": json!(call.0),
            "target": target.as_ref().map(Node::CallTarget),
            "args": json!(args.iter().map(arg_snapshot).collect::<Vec<_>>()),
            "next_arg_index": json!(next_arg_index),
            "evaluated_args": Node::Values(evaluated_args),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::VariantArgs {
            variant_symbol,
            args,
            next_arg_index,
            evaluated_args,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("variant_args"),
            "variant_symbol": json!(variant_symbol.0),
            "args": json!(args.iter().map(arg_snapshot).collect::<Vec<_>>()),
            "next_arg_index": json!(next_arg_index),
            "evaluated_args": Node::Values(evaluated_args),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::PerformArgs {
            expr,
            type_args,
            next_arg_index,
            evaluated_args,
            frame,
            ..
        } => object! { slot, pending;
            "kind": json!("perform_args"),
            "expr": json!(expr.0),
            "type_args": json!(type_args.iter().map(|ty| ty.0).collect::<Vec<_>>()),
            "next_arg_index": json!(next_arg_index),
            "evaluated_args": Node::Values(evaluated_args),
            "frame": Node::Frame(frame),
        },
        Continuation::IfExpr {
            then_block,
            else_branch,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("if_expr"),
            "then_block": json!(then_block.0),
            "else_branch": json!(else_branch.as_ref().map(else_branch_snapshot)),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::IfStmt {
            block,
            next_stmt_index,
            then_block,
            else_branch,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("if_stmt"),
            "block": json!(block.0),
            "next_stmt_index": json!(next_stmt_index),
            "then_block": json!(then_block.0),
            "else_branch": json!(else_branch.as_ref().map(else_branch_snapshot)),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::MatchExpr { arms, span, frame } => {
            object! { slot, pending;
            "kind": json!("match_expr"),
                "arms": json!(arms.iter().map(match_arm_snapshot).collect::<Vec<_>>()),
                "span": json!(span_snapshot(*span)),
                "frame": Node::Frame(frame),
            }
        }
        Continuation::MatchStmt {
            block,
            next_stmt_index,
            arms,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("match_stmt"),
            "block": json!(block.0),
            "next_stmt_index": json!(next_stmt_index),
            "arms": json!(arms.iter().map(match_arm_snapshot).collect::<Vec<_>>()),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::HandleHandler {
            handle_expr,
            body,
            handler,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("handle_handler"),
            "handle_expr": json!(handle_expr.0),
            "body": json!(body.0),
            "handler": json!(handler.0),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::PipelineInput { expr, span, frame } => object! { slot, pending;
            "kind": json!("pipeline_input"),
            "expr": json!(expr.0),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::PipelineTarget {
            expr,
            input,
            span,
            frame,
        } => {
            object! { slot, pending;
            "kind": json!("pipeline_target"),
                "expr": json!(expr.0),
                "input": Node::Value(input),
                "span": json!(span_snapshot(*span)),
                "frame": Node::Frame(frame),
            }
        }
        Continuation::ComposedCall {
            remaining,
            span,
            site,
        } => {
            object! { slot, pending;
            "kind": json!("composed_call"),
                "remaining": Node::CallTargets(remaining),
                "site": Node::CallSite(site.as_ref()),
                "span": json!(span_snapshot(*span)),
            }
        }
        Continuation::RestoreModelPolicy { previous, inner } => {
            object! { slot, pending;
            "kind": json!("restore_model_policy"),
                "previous": json!(model_policy_snapshot(previous)),
                "inner": Node::Continuation(inner),
            }
        }
        Continuation::TryExpr {
            expr,
            result_type,
            span,
        } => {
            object! { slot, pending;
            "kind": json!("try_expr"),
                "expr": json!(expr.0),
                "result_type": json!(result_type.0),
                "span": json!(span_snapshot(*span)),
            }
        }
        Continuation::MemoryClearDeleteAll {
            region_stable_id,
            path,
            span,
        } => object! { slot, pending;
            "kind": json!("memory_clear_delete_all"),
            "region_stable_id": json!(region_stable_id),
            "path": json!(path),
            "span": json!(span_snapshot(*span)),
        },
        Continuation::MemoryClearDeleteNext {
            region_stable_id,
            path,
            remaining_keys,
            next_index,
            span,
        } => object! { slot, pending;
            "kind": json!("memory_clear_delete_next"),
            "region_stable_id": json!(region_stable_id),
            "path": json!(path),
            "remaining_keys": Node::Values(remaining_keys),
            "next_index": json!(next_index),
            "span": json!(span_snapshot(*span)),
        },
        Continuation::ForLoop {
            max_iterations,
            pat,
            source,
            text_cursor,
            next_index,
            body,
            loop_scope,
            span,
            frame,
        } => {
            let mut scope = loop_scope.iter().map(|symbol| symbol.0).collect::<Vec<_>>();
            scope.sort_unstable();
            object! { slot, pending;
            "kind": json!("for_loop"),
                "max_iterations": json!(max_iterations),
                "pat": json!(pat.0),
                "source": source.as_ref().map(Node::Value),
                "text_cursor": json!(text_cursor.as_ref().map(crate::api::codec::value::text_cursor_json)),
                "next_index": json!(next_index),
                "body": json!(body.0),
                "loop_scope": json!(scope),
                "span": json!(span_snapshot(*span)),
                "frame": Node::Frame(frame),
            }
        }
        Continuation::SourceForLoop {
            max_iterations,
            iter,
            pat,
            source,
            awaiting_step,
            next_index,
            body,
            loop_scope,
            span,
            frame,
        } => {
            let mut scope = loop_scope.iter().map(|symbol| symbol.0).collect::<Vec<_>>();
            scope.sort_unstable();
            object! { slot, pending;
                "kind": json!("source_for_loop"),
                "max_iterations": json!(max_iterations),
                "iter": json!(iter.0),
                "pat": json!(pat.0),
                "source": source.as_ref().map(Node::Value),
                "awaiting_step": json!(awaiting_step),
                "next_index": json!(next_index),
                "body": json!(body.0),
                "loop_scope": json!(scope),
                "span": json!(span_snapshot(*span)),
                "frame": Node::Frame(frame),
            }
        }
        Continuation::WhileLoop {
            iteration_budget,
            cond,
            body,
            resume_after_body,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("while_loop"),
            "iteration_budget": json!(iteration_budget),
            "cond": json!(cond.0),
            "body": json!(body.0),
            "resume_after_body": json!(resume_after_body),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::RetryAttempt {
            max_attempts,
            retry,
            body,
            next_attempt,
            block,
            next_stmt_index,
            frame,
        } => object! { slot, pending;
            "kind": json!("retry_attempt"),
            "max_attempts": json!(max_attempts),
            "retry_id": json!(retry.id.0),
            "retry_ordinal": json!(retry.ordinal),
            "body": json!(body.0),
            "next_attempt": json!(next_attempt),
            "block": json!(block.0),
            "next_stmt_index": json!(next_stmt_index),
            "frame": Node::Frame(frame),
        },
        Continuation::HandleBoundary {
            scope_id,
            inner,
            handlers,
            span,
            frame,
        } => object! { slot, pending;
            "kind": json!("handle_boundary"),
            "scope_id": json!(scope_id.0),
            "inner": Node::Continuation(inner),
            "handlers": json!(handlers.iter().map(handler_arm_snapshot).collect::<Vec<_>>()),
            "span": json!(span_snapshot(*span)),
            "frame": Node::Frame(frame),
        },
        Continuation::RestoreHandlerArms { scope_id, handlers } => object! { slot, pending;
            "kind": json!("restore_handler_arms"),
            "scope_id": json!(scope_id.0),
            "handlers": json!(handlers.iter().map(handler_arm_snapshot).collect::<Vec<_>>()),
        },
        Continuation::ReenterHandler { boundary } => object! { slot, pending;
            "kind": json!("reenter_handler"),
            "boundary": Node::Continuation(boundary),
        },
        Continuation::HandlerDispatch { outer, deferred } => {
            object! { slot, pending;
            "kind": json!("handler_dispatch"),
                "outer": Node::Continuation(outer),
                "deferred": json!(deferred),
            }
        }
        Continuation::AgentInference {
            expr,
            span,
            model_policy,
        } => object! { slot, pending;
            "kind": json!("agent_inference"),
            "expr": json!(expr.0),
            "span": json!(span_snapshot(*span)),
            "model_policy": json!(model_policy_snapshot(model_policy)),
        },
        Continuation::ScopedModelPolicy { policy, inner } => {
            object! { slot, pending;
            "kind": json!("scoped_model_policy"),
                "policy": json!(model_policy_snapshot(policy)),
                "inner": Node::Continuation(inner),
            }
        }
        Continuation::CallBoundary {
            caller,
            span,
            outer,
        } => {
            object! { slot, pending;
            "kind": json!("call_boundary"),
                "caller": json!(caller),
                "span": json!(span_snapshot(*span)),
                "outer": Node::Continuation(outer),
            }
        }
        Continuation::Chain { inner, outer } => {
            object! { slot, pending;
            "kind": json!("chain"),
                "inner": Node::Continuation(inner),
                "outer": Node::Continuation(outer),
            }
        }
        Continuation::Return => object! { slot, pending;
            "kind": json!("return"),
        },
        Continuation::Resume => object! { slot, pending;
            "kind": json!("resume"),
        },
        Continuation::Finish => object! { slot, pending;
            "kind": json!("finish"),
        },
        Continuation::BlockValue => {
            object! { slot, pending;
            "kind": json!("block_value"),
            }
        }
    }
    Ok(())
}
