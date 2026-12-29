const HINT_LIST_SKILLS: &str = "Use list_skills to browse available skills.";
const HINT_SEARCH_SKILLS: &str = "Use search_skills to find skills by task or workflow.";

pub(crate) fn render_skill_discovery_hint(tools: &[crate::context::ToolSchema]) -> Option<String> {
    let mut lines = Vec::new();
    for (name, hint) in [
        ("list_skills", HINT_LIST_SKILLS),
        ("search_skills", HINT_SEARCH_SKILLS),
        (
            "use_skill",
            "Use use_skill to load a Skill's instructions when needed.",
        ),
    ] {
        if tools.iter().any(|tool| tool.name == name) {
            lines.push(hint);
        }
    }
    (!lines.is_empty()).then(|| format!("<kuku_skills>\n{}\n</kuku_skills>", lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::render_skill_discovery_hint;
    use crate::context::ToolSchema;

    #[test]
    fn only_advertise_available_skill_operations() {
        assert!(render_skill_discovery_hint(&[]).is_none());
        let hint = render_skill_discovery_hint(&[ToolSchema {
            name: "use_skill".into(),
            description: String::new(),
            input_schema: serde_json::json!({}),
        }])
        .unwrap();
        assert!(hint.contains("use_skill"));
        assert!(!hint.contains("list_skills"));
        assert!(!hint.contains("search_skills"));
    }
}
