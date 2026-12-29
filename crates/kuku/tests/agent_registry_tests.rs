use kuku::agent::definition::{AgentDefinition, DefinitionSource};
use kuku::agent::registry::AgentRegistry;
use kuku::config::DiscoveryConfig;
use kuku::prompt::builtin_prompt_catalog;

fn builtins() -> AgentRegistry {
    AgentRegistry::builder()
        .builtins(&builtin_prompt_catalog())
        .unwrap()
        .build()
}

#[test]
fn builtins_only_offer_delegable_presets_with_exact_tools() {
    let registry = builtins();
    assert_eq!(registry.names(), ["explore", "review"]);
    for name in registry.names() {
        let preset = registry.get(name).unwrap();
        assert_eq!(
            (preset.connection.as_deref(), preset.model.as_deref()),
            (None, None)
        );
        assert_eq!(
            preset.tools,
            [
                "find_files",
                "read_file",
                "search_text",
                "fetch_url",
                "read_output"
            ]
        );
    }
}

#[test]
fn presets_use_exact_lists_including_empty_and_preserve_descriptive_fields() {
    let dir = tempfile::tempdir().unwrap();
    for (name, fields) in [
        (
            "writer",
            "tools: [write_file]\nmax_turns: 2\nauthor: someone",
        ),
        ("disabled", "tools: []"),
        ("custom", "tools: [host.lookup]"),
        ("unspecified", "description: No tool list"),
    ] {
        std::fs::write(
            dir.path().join(format!("{name}.md")),
            format!("---\n{fields}\n---\nInstructions."),
        )
        .unwrap();
    }
    std::fs::write(dir.path().join("plain.md"), "Just instructions.").unwrap();
    let registry = AgentRegistry::builder()
        .load_from_dir(dir.path(), DefinitionSource::Project)
        .unwrap()
        .build();
    let writer = registry.get("writer").unwrap();
    assert_eq!(writer.tools, ["write_file"]);
    assert_eq!(writer.metadata["max_turns"], 2);
    assert_eq!(writer.metadata["author"], "someone");
    assert_eq!(registry.get("custom").unwrap().tools, ["host.lookup"]);
    assert!(registry.get("disabled").unwrap().tools.is_empty());
    for name in ["unspecified", "plain"] {
        assert_eq!(
            registry.get(name).unwrap().tools,
            [
                "run_js",
                "list_jobs",
                "list_models",
                "wait_job",
                "cancel_job",
                "stat_file",
                "find_files",
                "read_file",
                "read_output",
                "list_values",
                "search_text",
                "fetch_url",
            ]
        );
    }
}

#[test]
fn invalid_or_removed_tool_restrictions_never_fall_back_to_default_tools() {
    let dir = tempfile::tempdir().unwrap();
    for (fields, expected) in [
        ("tool_profile: none", "tool_profile"),
        ("allowedTools: []", "allowedTools"),
        ("tools: read_file", "tools"),
        ("tools: null", "tools"),
        ("tools: [read_file, 7]", "tools"),
        ("tools: [", "frontmatter"),
    ] {
        std::fs::write(
            dir.path().join("limited.md"),
            format!("---\n{fields}\n---\nTask"),
        )
        .unwrap();
        let error = AgentRegistry::builder()
            .load_from_dir(dir.path(), DefinitionSource::User)
            .map(|builder| builder.build())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("limited.md") && error.contains(expected),
            "{error}"
        );
    }

    let mut catalog = builtin_prompt_catalog();
    catalog.agents.get_mut("review").unwrap().text = "---\ntool_profile: none\n---\nTask".into();
    let error = AgentRegistry::builder()
        .builtins(&catalog)
        .map(|builder| builder.build())
        .unwrap_err();
    assert!(error.to_string().contains("tool_profile"));
}

#[test]
fn registry_hash_is_stable() {
    let r1 = builtins();
    let r2 = builtins();
    assert_eq!(r1.hash(), r2.hash());
    assert_eq!(r1.names(), r2.names());
}

#[test]
fn discovery_resolves_valid_presets_by_layer_then_by_path() {
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path();
    let data = workspace.join("data");
    let project = workspace.join(".kuku");
    let first = workspace.join("first");
    let last = workspace.join("last");
    for root in [&data, &project, &first, &last] {
        fs::create_dir_all(root.join("agents")).unwrap();
    }
    let extra = last.join("agents");
    fs::write(first.join("agents/reader.md"), "first").unwrap();
    for (file, text) in [
        ("z.md", "---\nname: reader\ntools: []\n---\nlast"),
        ("a.md", "---\nname: reader\n---\nother"),
        (
            "zz.md",
            "---\nname: reader\ntools: [\"\"]\n---\ninvalid override",
        ),
        ("review.md", "external"),
        ("broken.md", "---\ntools: [\n---\nBad YAML"),
        ("invalid.md", "---\ntools: Read, Grep\n---\nBad tools"),
        (
            "half.md",
            "---\nmodel: missing-connection\n---\nIncomplete model selection",
        ),
        ("AGENTS.md", "Project rules"),
        ("AGENTS.override.md", "Project override"),
        ("CLAUDE.md", "Companion rules"),
        ("GEMINI.md", "Other companion rules"),
    ] {
        fs::write(extra.join(file), text).unwrap();
    }
    fs::write(extra.join("binary.md"), [0xff]).unwrap();
    let config = DiscoveryConfig {
        auto_discover: false,
        extra_user_paths: vec![first],
        extra_project_paths: vec![last],
    };
    let discover = || {
        AgentRegistry::builder()
            .builtins(&builtin_prompt_catalog())?
            .build_with_discovery(&data, workspace, &config)
            .map(|builder| builder.build())
    };
    let registry = discover().unwrap();
    assert_eq!(registry.names(), ["explore", "reader", "review"]);
    let reader = registry.get("reader").unwrap();
    assert_eq!(reader.instructions, "last");
    assert!(reader.tools.is_empty());
    assert_eq!(
        registry.get("review").unwrap().source,
        DefinitionSource::Builtin
    );

    fs::write(data.join("agents/review.md"), "personal").unwrap();
    assert_eq!(
        discover().unwrap().get("review").unwrap().instructions,
        "personal"
    );
    let native = project.join("agents/review.md");
    fs::write(&native, "project").unwrap();
    assert_eq!(
        discover().unwrap().get("review").unwrap().instructions,
        "project"
    );
    fs::write(&native, "---\ntools: invalid\n---\nBroken restrictions").unwrap();
    assert!(discover().unwrap_err().to_string().contains("review.md"));
}

#[test]
fn definition_hash_changes_when_instructions_change() {
    let base = sample_definition();
    let mut changed = base.clone();
    changed.instructions.push_str(" Extra guidance.");
    assert_ne!(base.compute_hash(), changed.compute_hash());
}

#[test]
fn definition_hash_changes_when_model_identity_changes() {
    let base = sample_definition();
    let mut changed = base.clone();
    changed.connection = Some("secondary".into());
    assert_ne!(base.compute_hash(), changed.compute_hash());
}

#[test]
fn definition_hash_changes_when_tools_change() {
    let base = sample_definition();
    let mut changed = base.clone();
    changed.tools.push("read_file".into());
    assert_ne!(base.compute_hash(), changed.compute_hash());
}

fn sample_definition() -> AgentDefinition {
    AgentDefinition {
        name: "review".into(),
        description: "Review code".into(),
        instructions: "Review carefully.".into(),
        connection: Some("primary".into()),
        model: Some("fixture-model".into()),
        tools: vec!["find_files".into()],
        source: DefinitionSource::Builtin,
        hash: String::new(),
        source_path: None,
        metadata: serde_json::Value::Null,
    }
}
