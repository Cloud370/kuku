pub(crate) mod common;
mod edit_file;
pub(crate) use edit_file::line_change_counts;
mod fetch_url;
mod file_change;
mod find_files;
pub(crate) mod list_models;
pub(crate) mod query_session;
mod read_file;
mod remove_file;
pub(crate) mod run_command;
mod search_text;
mod stat_file;
mod view_image;
mod write_file;

#[cfg(test)]
pub(crate) mod test_helpers;

pub(crate) use edit_file::{edit_file, edit_file_for_executor};
pub(crate) use fetch_url::{FetchRetention, fetch_url};
pub(crate) use find_files::find_files;
pub(crate) use query_session::query_session;
pub(crate) use read_file::{read_file, read_file_for_executor};
pub(crate) use remove_file::{remove_file, remove_file_for_executor};
pub(crate) use run_command::CommandEvent;
pub(crate) use search_text::{search_text, search_text_for_executor};
pub(crate) use stat_file::stat_file;
pub(crate) use view_image::{ImageView, read_image, view_image_definition};
pub(crate) use write_file::{write_file, write_file_for_executor};

pub(crate) fn use_skill_definition() -> crate::tool::ToolDefinition {
    crate::tool::ToolDefinition {
        name: "use_skill".to_string(),
        description: "Load a Skill's full instructions, or confirm that this revision is already in your context.".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "skill_name": {
                    "type": "string",
                    "minLength": 1, "maxLength": 64,
                    "description": "Exact name from the Skill catalog."
                }
            },
            "required": ["skill_name"]
        }),
        read_only: true,
        risk: "read".to_string(),
    }
}

pub(crate) fn list_skills_definition() -> crate::tool::ToolDefinition {
    crate::tool::ToolDefinition {
        name: "list_skills".to_string(),
        description: "Browse Skill names and descriptions. When has_more is true, continue with offset=next_offset.".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "offset": {
                    "type": "integer",
                    "minimum": 0, "default": 0,
                    "description": "Number of skills to skip."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1, "maximum": crate::skill::search::LIST_MAX,
                    "default": crate::skill::search::LIST_DEFAULT,
                    "description": "Maximum skills to return."
                }
            }
        }),
        read_only: true,
        risk: "read".to_string(),
    }
}

pub(crate) fn search_skills_definition() -> crate::tool::ToolDefinition {
    crate::tool::ToolDefinition {
        name: "search_skills".to_string(),
        description: "Search Skills by name, description, title, headings and text. When has_more is true, repeat the query with offset=next_offset.".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "query": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Keywords describing the workflow you need."
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0, "default": 0,
                    "description": "Number of matches to skip."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1, "maximum": crate::skill::search::SEARCH_MAX,
                    "default": crate::skill::search::SEARCH_DEFAULT,
                    "description": "Maximum matches to return."
                }
            },
            "required": ["query"]
        }),
        read_only: true,
        risk: "read".to_string(),
    }
}
