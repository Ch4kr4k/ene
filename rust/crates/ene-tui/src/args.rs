//! What the binary's command-line parser needs of this library: the
//! [`CliAction`] it makes and the checks and defaults it shares with the
//! REPL.

pub use crate::action::CliAction;
pub use crate::command_reports::normalize_permission_mode;
pub use crate::help::render_help_topic;
pub use crate::{
    classify_error_kind, current_tool_registry, default_permission_mode, levenshtein_distance,
    merge_prompt_with_stdin, omc_compatibility_note_for_unknown_slash_command,
    permission_mode_from_label, permission_mode_provenance_for_current_dir, push_duplicate_flag,
    ranked_suggestions, read_piped_stdin, render_suggestion_line,
    set_current_output_format_selection, suggest_slash_commands, validate_model_syntax,
    CliOutputFormat, LocalHelpTopic, OutputFormatSelection, OutputFormatSource,
    PermissionModeProvenance, PermissionModeSource, DEFAULT_DATE, DEFAULT_MODEL,
    LATEST_SESSION_REFERENCE,
};
