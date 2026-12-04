use etas_frontend::CheckedProject;

use crate::value::InterpValue;

pub fn default_entry_args(checked: &CheckedProject) -> Vec<InterpValue> {
    entry_args_from_strings(checked, Vec::new())
}

pub fn entry_args_from_strings(checked: &CheckedProject, args: Vec<String>) -> Vec<InterpValue> {
    let Some(entry) = checked.entry else {
        return Vec::new();
    };
    if checked.entry_accepts_string_array(entry) {
        vec![InterpValue::Array(
            args.into_iter()
                .map(|value| InterpValue::String(value.into()))
                .collect::<Vec<_>>()
                .into(),
        )]
    } else {
        Vec::new()
    }
}

pub fn entry_requires_console(checked: &CheckedProject) -> bool {
    checked
        .entry
        .is_some_and(|item| checked.entry_uses_console(item))
}
