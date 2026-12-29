pub mod catalog;
pub(crate) mod render;

pub use catalog::{PromptAsset, PromptCatalog, builtin_prompt_catalog};
pub(crate) use render::render_runtime_date;

pub(crate) const INSTRUCTION_OVERRIDE: &str = "AGENTS.override.md";
pub(crate) const PROJECT_INSTRUCTIONS: [(&str, &str); 4] = [
    (INSTRUCTION_OVERRIDE, "agents"),
    ("AGENTS.md", "agents"),
    ("CLAUDE.md", "claude"),
    ("GEMINI.md", "gemini"),
];

/// A directory's own instructions are never delegable presets.
pub(crate) fn is_project_instruction(path: &std::path::Path) -> bool {
    let Some(file) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    PROJECT_INSTRUCTIONS.iter().any(|&(name, _)| {
        // A lowercase preset such as claude.md can be a distinct file on Linux.
        if file == name {
            return true;
        }
        file.eq_ignore_ascii_case(name)
            && path
                .with_file_name(name)
                .canonicalize()
                .is_ok_and(|rule| path.canonicalize().is_ok_and(|target| target == rule))
    })
}
