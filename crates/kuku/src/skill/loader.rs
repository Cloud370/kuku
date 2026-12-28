use std::io;
use std::path::Path;

use crate::error::{Error, Result};
use crate::util::yaml::split_yaml_frontmatter;

use super::definition::{SkillDefinition, SkillSource};

pub(crate) fn load_from_dir(dir: &Path, source: SkillSource) -> Result<Vec<SkillDefinition>> {
    Ok(skill_entries(dir, source)?.collect::<io::Result<_>>()?)
}

pub(super) fn skill_entries(
    dir: &Path,
    source: SkillSource,
) -> io::Result<impl Iterator<Item = io::Result<SkillDefinition>>> {
    // Relative extra paths are interpreted by discovery in the host's directory.
    // Return an absolute location that also works from an Agent's workspace.
    let entries = std::fs::read_dir(dir.canonicalize()?)?;
    Ok(entries.filter_map(move |entry| {
        entry
            .map(|entry| read_skill(&entry.path(), &source))
            .transpose()
    }))
}

fn read_skill(skill_dir: &Path, source: &SkillSource) -> Option<SkillDefinition> {
    let skill_md = skill_dir.join("SKILL.md");
    if !skill_dir.is_dir() || !skill_md.exists() {
        return None;
    }
    std::fs::read_to_string(skill_md)
        .map_err(Error::from)
        .and_then(|content| parse_skill(&content, skill_dir, source))
        .inspect_err(|error| {
            eprintln!(
                "warning: skipping skill at {}: {error}",
                skill_dir.display()
            )
        })
        .ok()
}

pub(super) fn parse_skill(
    content: &str,
    skill_dir: &Path,
    source: &SkillSource,
) -> Result<SkillDefinition> {
    let (frontmatter, body) = split_yaml_frontmatter(content);
    let mapping = frontmatter.ok_or_else(|| {
        Error::InvalidArgument(format!(
            "missing YAML frontmatter in {}",
            skill_dir.join("SKILL.md").display()
        ))
    })?;
    let value = serde_yaml::Value::Mapping(mapping);

    let dir_name = skill_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unnamed");

    let name = value["name"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| dir_name.to_string());

    let description = value["description"].as_str().unwrap_or("").to_string();

    if name.is_empty() || !is_valid_skill_name(&name) {
        return Err(Error::InvalidArgument(format!(
            "skill in {} has invalid name '{name}' (must be 1-64 chars, lowercase alphanumeric with single hyphens, matching directory name)",
            skill_dir.display()
        )));
    }
    if name != dir_name {
        return Err(Error::InvalidArgument(format!(
            "skill name '{name}' does not match directory name '{dir_name}' in {}",
            skill_dir.display()
        )));
    }
    if description.is_empty() {
        return Err(Error::InvalidArgument(format!(
            "skill '{name}' in {} has no description",
            skill_dir.display()
        )));
    }

    let license = value["license"].as_str().map(String::from);
    let compatibility = value["compatibility"].as_str().map(String::from);

    let metadata = collect_metadata(&value);

    let mut def = SkillDefinition {
        name,
        description,
        instructions: body.trim().to_string(),
        source: *source,
        hash: String::new(),
        source_path: Some(skill_dir.display().to_string()),
        license,
        compatibility,
        metadata,
    };
    def.hash = def.compute_hash();
    Ok(def)
}

pub(crate) fn is_valid_skill_name(name: &str) -> bool {
    if name.len() > 64 || name.is_empty() {
        return false;
    }
    let mut prev_hyphen = false;
    for ch in name.chars() {
        if ch == '-' {
            if prev_hyphen || name.starts_with('-') || name.ends_with('-') {
                return false;
            }
            prev_hyphen = true;
        } else if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            prev_hyphen = false;
        } else {
            return false;
        }
    }
    true
}

fn collect_metadata(value: &serde_yaml::Value) -> serde_json::Value {
    let mut fields = serde_json::Map::new();
    if let Some(mapping) = value.as_mapping() {
        for (key, value) in mapping {
            let Some(key) = key.as_str() else {
                continue;
            };
            if !matches!(
                key,
                "name" | "description" | "license" | "compatibility" | "metadata"
            ) && let Ok(value) = serde_json::to_value(value)
            {
                fields.insert(key.to_owned(), value);
            }
        }
    }
    if let Some(metadata) = value
        .get("metadata")
        .and_then(|v| serde_json::to_value(v).ok())
    {
        if fields.is_empty() {
            return metadata;
        }
        // Keep descriptive extensions alongside explicit metadata, which takes precedence.
        match metadata {
            serde_json::Value::Object(explicit) => fields.extend(explicit),
            other => {
                fields.insert("metadata".into(), other);
            }
        }
    }
    if fields.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::Value::Object(fields)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_skill(dir: &Path, name: &str, body: &str) {
        let skill_dir = dir.join(name);
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test skill\n---\n\n{body}\n"),
        )
        .unwrap();
    }

    #[test]
    fn load_from_dir_finds_skills() {
        let dir = tempfile::tempdir().unwrap();
        create_skill(dir.path(), "tdd", "Write tests first.");
        create_skill(dir.path(), "review", "Review carefully.");

        let defs = load_from_dir(dir.path(), SkillSource::Project).unwrap();
        assert_eq!(defs.len(), 2);
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains(&"tdd"));
        assert!(names.contains(&"review"));
    }

    #[test]
    fn a_relative_discovery_root_produces_an_absolute_skill_directory() {
        let relative = Path::new("skills");
        let loaded = load_from_dir(relative, SkillSource::Project).unwrap();
        let docs = loaded
            .iter()
            .find(|skill| skill.name == "kuku-docs")
            .unwrap();
        assert_eq!(
            docs.source_path.as_deref().map(Path::new),
            Some(relative.canonicalize().unwrap().join("kuku-docs").as_path())
        );
    }

    #[test]
    fn load_from_dir_keeps_other_skills_when_a_skill_file_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        create_skill(dir.path(), "real", "Read these instructions.");
        let malformed = dir.path().join("malformed");
        std::fs::create_dir(&malformed).unwrap();
        std::fs::write(malformed.join("SKILL.md"), [0xff]).unwrap();

        let defs = load_from_dir(dir.path(), SkillSource::Project).unwrap();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name, "real");
    }

    #[test]
    fn load_from_dir_skips_non_directories() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("not-a-dir.md"), "ignored").unwrap();
        create_skill(dir.path(), "real", "Real skill.");

        let defs = load_from_dir(dir.path(), SkillSource::Project).unwrap();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name, "real");
    }

    #[test]
    fn load_from_dir_skips_missing_skill_md() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("empty");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("README.md"), "no SKILL.md here").unwrap();

        let defs = load_from_dir(dir.path(), SkillSource::Project).unwrap();
        assert!(defs.is_empty());
    }

    #[test]
    fn parse_skill_keeps_descriptive_fields_only_in_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("custom");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: custom\ndescription: Custom skill\nallowed-tools:\n  - read_file\n  - search_text\ndisallowed-tools:\n  - run_command\nmax-turns: 10\nmodel: strong\nmetadata: { title: Example }\nlicense: MIT\ncompatibility: linux/macos\n---\n\nInstructions here.\n",
        ).unwrap();

        let defs = load_from_dir(dir.path(), SkillSource::User).unwrap();
        assert_eq!(defs.len(), 1);
        let def = &defs[0];
        assert_eq!(def.name, "custom");
        assert_eq!(
            def.metadata,
            serde_json::json!({
                "title": "Example",
                "allowed-tools": ["read_file", "search_text"],
                "disallowed-tools": ["run_command"],
                "max-turns": 10,
                "model": "strong",
            })
        );
        assert_eq!(def.license.as_deref(), Some("MIT"));
        assert_eq!(def.compatibility.as_deref(), Some("linux/macos"));
        assert_eq!(def.instructions, "Instructions here.");
    }

    #[test]
    fn parse_skill_name_defaults_to_dir_name() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("my-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\ndescription: A skill\n---\n\nBody.\n",
        )
        .unwrap();

        let defs = load_from_dir(dir.path(), SkillSource::Project).unwrap();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name, "my-skill");
    }

    #[test]
    fn parse_skill_rejects_missing_description() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("bad");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"), "---\nname: bad\n---\n\nBody.\n").unwrap();

        let defs = load_from_dir(dir.path(), SkillSource::Project).unwrap();
        assert!(defs.is_empty(), "should skip skill with empty description");
    }

    #[test]
    fn parse_skill_rejects_missing_frontmatter() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("no-fm");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"), "Just plain text.\n").unwrap();

        let defs = load_from_dir(dir.path(), SkillSource::Project).unwrap();
        assert!(defs.is_empty());
    }

    #[test]
    fn parse_skill_rejects_invalid_name_uppercase() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("Bad-Name");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: Bad-Name\ndescription: Test\n---\n\nBody.\n",
        )
        .unwrap();

        let defs = load_from_dir(dir.path(), SkillSource::Project).unwrap();
        assert!(defs.is_empty(), "should reject uppercase name");
    }

    #[test]
    fn parse_skill_rejects_name_not_matching_directory() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("dir-name");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: other-name\ndescription: Test\n---\n\nBody.\n",
        )
        .unwrap();

        let defs = load_from_dir(dir.path(), SkillSource::Project).unwrap();
        assert!(defs.is_empty(), "should reject name not matching directory");
    }

    #[test]
    fn parse_skill_rejects_name_too_long() {
        let dir = tempfile::tempdir().unwrap();
        let long_name = "a".repeat(65);
        let skill_dir = dir.path().join(&long_name);
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {long_name}\ndescription: Test\n---\n\nBody.\n"),
        )
        .unwrap();

        let defs = load_from_dir(dir.path(), SkillSource::Project).unwrap();
        assert!(defs.is_empty(), "should reject name > 64 chars");
    }

    #[test]
    fn parse_skill_collects_unknown_frontmatter_into_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("meta");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: meta\ndescription: Test\nauthor: someone\nversion: 2\n---\n\nBody.\n",
        )
        .unwrap();

        let defs = load_from_dir(dir.path(), SkillSource::Project).unwrap();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].metadata["author"], "someone");
        assert_eq!(defs[0].metadata["version"], 2);
    }
}
