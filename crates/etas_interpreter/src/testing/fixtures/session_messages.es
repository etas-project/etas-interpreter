module app.main;

import std.agent.session.{
    ContextPolicy, Conversation, RetentionPolicy, SessionConfig, SessionId, append, history_page,
};
import std.json.JsonValue;
import std.runtime.checkpoint;

flow main(ticket: string) -> unit {
    let config = SessionConfig {
        id = SessionId(ticket),
        context = ContextPolicy::SummaryPlusRecent(1),
        retention = RetentionPolicy::Days(90),
    };
    let message = Message::new(JsonValue::String("hello"));
    checkpoint("before");
    let stored = append(config, message);
    if stored.id != message.id || stored.session != Some(config.id) { abort("wrong session receipt"); }
    if stored.created_at.unix_millis != message.created_at.unix_millis { abort("wrong timestamp"); }
    checkpoint("after");
}

flow replay_message(ticket: string, input: string, before_message: bool) -> string {
    if before_message { checkpoint("before-session"); }
    let message = Message::new(JsonValue::String(input));
    if !before_message { checkpoint("before-session"); }
    let session = SessionConfig::continue_or_new(ticket);
    let scoped = append(session, message);
    if scoped.session != Some(session.id) { abort("wrong session on replay"); }
    checkpoint("after-session");
    return match scoped.content {
        JsonValue::String(text) => text,
        _ => abort("wrong message content on replay"),
    };
}

flow read_conversation(ticket: string) -> usize ![Error<std.memory.StorageError>] {
    let session = SessionConfig::continue_or_new(ticket);
    append(session, Message::new(JsonValue::String("hello")));
    append(session, Message::new(JsonValue::String("again")));
    return Conversation::load(session).messages.len();
}

flow read_retained_conversation(ticket: string) -> usize ![Error<std.memory.StorageError>] {
    let session = SessionConfig {
        id = SessionId(ticket),
        context = ContextPolicy::SummaryPlusRecent(4),
        retention = RetentionPolicy::Days(1),
    };
    append(session, Message::new(JsonValue::String("hello")));
    return Conversation::load(session).messages.len();
}

flow read_conversation_pages(ticket: string) -> usize ![Error<std.memory.StorageError>] {
    let session = SessionConfig::continue_or_new(ticket);
    var index: usize = 0;
    while index < 101 {
        append(session, Message::new(JsonValue::String(std.text.from_usize(index))));
        index = index + 1;
    }
    let first = history_page(session, None, 100);
    let second = history_page(session, first.cursor, 100);
    return first.messages.length + second.messages.length;
}
