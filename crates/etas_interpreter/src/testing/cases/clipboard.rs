use super::super::*;
use etas_host::ClipboardError;

#[tokio::test(flavor = "current_thread")]
async fn clipboard_source_call_preserves_text_and_checked_result_variants() {
    let root = etas_std::library::source_checkout_manifest()
        .parent()
        .unwrap()
        .to_owned();
    let mut input = etas_frontend::ProjectSourceLoader::default()
        .load(etas_frontend::ProjectSourceLoadOptions {
            project_root: root.clone(),
            roots: vec![root.join("library")],
            entry: etas_frontend::ProjectEntry {
                module: Some(ModulePath {
                    segments: vec!["app".into(), "main".into()],
                }),
                flow: "main".into(),
            },
            scope: etas_frontend::ProjectSourceLoadScope::FullSourceTree,
            source_kind: None,
            import_search_roots: vec![],
            external_module_roots: vec![],
        })
        .unwrap()
        .input;
    let mut source = etas_frontend::SourceInput::anonymous(
        r#"
module app.main;
import std.host.clipboard.{write_text, ClipboardError};
flow main() -> i32 {
    return match write_text("clipboard-private-77\ttext\nUnicode: e\u{301} 中文\n") {
        Ok(_) => 0,
        Err(ClipboardError::Unavailable) => 1,
        Err(ClipboardError::Denied) => 2,
        Err(ClipboardError::WriteFailed) => 3,
        Err(ClipboardError::ReadFailed) => 4,
        Err(ClipboardError::InvalidData) => 5,
        Err(ClipboardError::LimitExceeded) => 6,
    };
}
"#,
    );
    source.id = SourceId(
        input
            .sources
            .iter()
            .map(|source| source.id.0)
            .max()
            .unwrap()
            + 1,
    );
    source.path = Some(root.join("library/app/main.es"));
    input.sources.push(source);
    input.environment.local_source_package =
        Some(etas_code::PackageKey::from_name_and_version("std", "0.5.0").unwrap());
    let output = etas_frontend::Frontend.check_standard_library_source(input);
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let checked = output.checked.unwrap();
    for (response, expected) in [
        (Ok(etas_host::ClipboardValue::Written), 0),
        (Err(ClipboardError::Unavailable), 1),
        (Err(ClipboardError::Denied), 2),
        (Err(ClipboardError::WriteFailed), 3),
        (Err(ClipboardError::ReadFailed), 4),
        (Err(ClipboardError::InvalidData), 5),
        (Err(ClipboardError::LimitExceeded), 6),
    ] {
        let host = FakeHost::new(HostServiceAvailability::default());
        host.seed_clipboard_response(response);
        let result = Interpreter
            .run_checked(
                &checked,
                EntryPoint {
                    item: checked.entry.unwrap(),
                },
                vec![],
                &host,
                RunOptions {
                    host_context: api::HostExecutionContext {
                        authority: AuthorityContext {
                            grants: vec![HostActionGrant::allow("Clipboard", "write_text")],
                            ..AuthorityContext::deny_all()
                        },
                        ..api::HostExecutionContext::default()
                    },
                    ..RunOptions::default()
                },
            )
            .await
            .unwrap();
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        assert_eq!(result.value(), Some(&value::InterpValue::i32(expected)));
        let requests = host.clipboard_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].operation,
            etas_host::ClipboardOperation::WriteText(
                "clipboard-private-77\ttext\nUnicode: e\u{301} 中文\n".into()
            )
        );
        assert!(!format!("{:?}", result.events).contains("clipboard-private-77"));
    }
}
