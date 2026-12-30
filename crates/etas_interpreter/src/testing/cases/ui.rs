use super::super::*;

#[tokio::test(flavor = "current_thread")]
async fn ui_uses_source_handlers_and_checked_platform_values() {
    let checked = super::super::project::checked_sdk_project(
        r#"
module app.main;
import std.ui as ui;
import std.ui.App;
import std.collections.{Map, Set};
import std.codec.text.utf8_encode;
import std.effects.{Notification, Ui};
import std.fs.{Region, root};
type Project;
impl Project ~ Region;

flow main() -> i32 {
    var closes = 0;
    let done = handle ui.run((app: App) => {
        app.notify(ui.NotificationOptions { title= "Etas", body= "finish" });
        return false;
    }) with {
        Notification::show(_, _) => { finish true; },
        Ui::close_app(_) => { closes = closes + 1; resume (); },
    };
    if !done || closes != 1 { return 2; }
    return handle ui.run((app: App) => {
        let window = app.open_window(ui.WindowOptions {
            title= "Etas", width= 240.0, height= 180.0,
            min= None, max= None, fullscreen= false,
        });
        let empty: Set<string> = Set::new();
        let node = ui.AccessibleNode {
            id= 1, role= "button", label= "Close", value= None,
            bounds= ui.Rect::new(5.0, 10.0, 6.0, 22.0),
            children= [], actions= empty.insert("click"),
        };
        window.update_accessibility(ui.AccessibilityUpdate {
            root= 1, focus= Some(1), changed= [node], removed= [],
        });
        let item: Map<string, bytes> = Map::new();
        window.start_drag(item.insert("text/plain", utf8_encode("private-drag-text")));
        let options = ui.FileDialog { title= "Open", extensions= [], suggested_name= None };
        let selected = app.open_file_dialog(root<Project>(), options);
        app.notify(ui.NotificationOptions { title= "Etas", body= "private-alarm-text" });
        window.close();
        return if selected.is_none() {0} else {1};
    }) with {
        Notification::show(app, options) => { resume (); },
    };
}
"#,
    );
    let host = FakeHost::new(HostServiceAvailability::default());
    let grants = [
        "open_app",
        "open_window",
        "update_accessibility",
        "start_drag",
        "open_file_dialog",
        "close_window",
        "close_app",
    ]
    .into_iter()
    .map(|action| HostActionGrant::allow("Ui", action))
    .collect();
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
                        grants,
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
    assert_eq!(result.value(), Some(&value::InterpValue::i32(0)));
    let events = format!("{:?}", result.events);
    assert!(!events.contains("private-alarm-text"));
    assert!(!events.contains("private-drag-text"));
}
