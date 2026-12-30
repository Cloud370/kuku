use std::path::Path;

use sha2::{Digest, Sha256};

use crate::context::{CanonicalMessage, MessageBlock};
use crate::error::{Error, Result};
use crate::event::history::{hidden_history, hidden_range};
use crate::event::store::{MAX_RECORD_BYTES, SKILL_CATALOG_CHUNK};
use crate::event::{EventPayload, EventStore, StoredEvent};

use super::registry::SkillRegistry;

/// Discover standalone Skills, enabled packages and bundled help without resolving a model.
pub fn build_registry_snapshot_for_host(
    kuku_home: &Path,
    workspace: &Path,
    discovery: &crate::config::DiscoveryConfig,
    plugin: &crate::config::PluginConfig,
) -> crate::error::Result<SkillRegistry> {
    let mut builder =
        SkillRegistry::builder().build_with_discovery(kuku_home, workspace, discovery);
    if plugin.enabled {
        for dir in super::package::discover(kuku_home, workspace)? {
            builder = builder.load_from_dir(&dir.path, dir.scope.into())?;
        }
    }
    Ok(builder.with_docs().build())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnSkillSnapshot {
    pub registry: SkillRegistry,
    pub catalog_id: String,
}

/// Render the exact material admitted by both explicit selection and use_skill.
pub(crate) fn admission_body(registry: &SkillRegistry, name: &str) -> Option<String> {
    let def = registry.get(name)?;
    let location = def
        .source_path
        .clone()
        .unwrap_or_else(|| format!("{}:{}", def.source.as_str(), def.name));
    let bundle = (def.source == super::definition::SkillSource::Builtin)
        .then(|| registry.docs_bundle())
        .flatten()
        .unwrap_or("");
    Some(format!(
        "<!-- loaded: {location} -->\n<!-- skill-revision: {} {} {bundle} -->\n\n{}",
        def.source.as_str(),
        def.hash,
        def.instructions
    ))
}

/// A portable Session can extract a built-in elsewhere. Keep its complete
/// revision, bundle ID and instructions, and every other Skill's location.
pub(crate) fn admission_key(text: &str) -> Option<&str> {
    let loaded = text.strip_prefix("<!-- loaded: ")?;
    if let Some((location, revision)) = loaded.split_once('\n')
        && location.ends_with(" -->")
        && revision.starts_with("<!-- skill-revision: builtin ")
    {
        return Some(revision);
    }
    Some(text)
}

// Replay can strip tool metadata. Only the complete visible body counts.
pub(crate) fn admitted_body(block: &MessageBlock) -> Option<&str> {
    admission_key(match block {
        MessageBlock::Text(text) => text,
        MessageBlock::ToolResult(result) if result.status == "ok" && !result.truncated => {
            &result.model_content
        }
        _ => return None,
    })
}

pub(crate) fn has_admission(message: &CanonicalMessage, body: &str) -> bool {
    admission_key(body).is_some_and(|expected| {
        message
            .blocks
            .iter()
            .filter_map(admitted_body)
            .any(|key| key == expected)
    })
}

pub(crate) fn catalog_id(data: &str) -> String {
    format!("{:x}", Sha256::digest(data))
}

pub(crate) fn catalog_chunks(mut data: &str) -> Vec<EventPayload> {
    // Compact JSON contains no raw control characters. Escaping it as a JSON
    // string can at most double its length. Leave room for the record envelope.
    const CHUNK_BYTES: usize = (MAX_RECORD_BYTES - 512) / 2;
    let mut chunks = Vec::new();
    while !data.is_empty() {
        let (chunk, rest) = data.split_at(data.floor_char_boundary(CHUNK_BYTES));
        chunks.push(EventPayload::Unknown(serde_json::json!({
            "kind": SKILL_CATALOG_CHUNK,
            "part": chunks.len(),
            "data": chunk,
        })));
        data = rest;
    }
    chunks
}

pub(crate) fn read_catalog_id(events_path: &Path, digest: &str) -> Result<SkillRegistry> {
    let data = EventStore::read_skill_catalog(events_path, digest)?;
    if catalog_id(&data) != digest {
        return Err(Error::InvalidEventStream(
            "Skill catalog failed integrity check".into(),
        ));
    }
    Ok(serde_json::from_str(&data)?)
}

pub(crate) fn restore_turn_snapshot(
    events_path: &Path,
    events: &[StoredEvent],
    conversation: &str,
    turn: u64,
) -> Result<Option<TurnSkillSnapshot>> {
    let hidden = hidden_history(events.iter(), conversation);
    for event in events.iter().rev() {
        if let EventPayload::ContextSkills {
            conversation: agent,
            turn: candidate,
            catalog_id,
            ..
        } = &event.payload
            && agent == conversation
            && *candidate == turn
            && hidden_range(&hidden, event.id).is_none()
        {
            return Ok(Some(TurnSkillSnapshot {
                registry: read_catalog_id(events_path, catalog_id)?,
                catalog_id: catalog_id.clone(),
            }));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::skill::definition::{SkillDefinition, SkillSource};

    fn definition(name: &str) -> SkillDefinition {
        let mut definition = SkillDefinition {
            name: name.to_string(),
            description: format!("{name} description"),
            instructions: format!("{name} instructions"),
            source: SkillSource::Project,
            hash: String::new(),
            source_path: Some(format!("/skills/{name}")),
            license: None,
            compatibility: None,
            metadata: serde_json::Value::Null,
        };
        definition.hash = definition.compute_hash();
        definition
    }

    fn skill_registry(names: &[&str]) -> SkillRegistry {
        names
            .iter()
            .fold(SkillRegistry::builder(), |builder, name| {
                builder.with_definition(definition(name))
            })
            .build()
    }

    fn snapshot_facts(registry: &SkillRegistry, turn: u64) -> Vec<EventPayload> {
        let data = serde_json::to_string(registry).unwrap();
        let mut facts = catalog_chunks(&data);
        facts.push(EventPayload::ContextSkills {
            conversation: "main".into(),
            turn,
            ts: format!("t{turn}"),
            catalog_id: catalog_id(&data),
        });
        facts
    }

    #[test]
    fn only_a_complete_committed_catalog_can_be_reused() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("events.jsonl");
        let mut skill = definition("alpha");
        skill.instructions = "用户目录\"".repeat(140_000);
        skill.hash = skill.compute_hash();
        let registry = SkillRegistry::builder().with_definition(skill).build();
        let data = serde_json::to_string(&registry).unwrap();
        assert!(data.len() > MAX_RECORD_BYTES);
        let digest = catalog_id(&data);
        let mut store = EventStore::open(&path).unwrap();
        store.fail_next_write_for_test();
        assert!(
            store
                .append_batch(|_| Ok(snapshot_facts(&registry, 1)))
                .is_err()
        );
        assert!(!store.has_skill_catalog(&digest));
        assert_eq!(0, store.last_id());
        drop(store);

        // The OS may have persisted only a prefix. Even a matching reference
        // after a gap cannot publish it. A new complete sequence can.
        let mut store = EventStore::open(&path).unwrap();
        let mut facts = snapshot_facts(&registry, 1);
        let reference = facts.pop().unwrap();
        assert!(facts.len() > 2);
        facts.remove(1);
        store.append_batch(|_| Ok(facts)).unwrap();
        drop(store);
        let mut store = EventStore::open(&path).unwrap();
        store.append(reference).unwrap();
        assert!(!store.has_skill_catalog(&digest));
        assert!(read_catalog_id(&path, &digest).is_err());
        store
            .append_batch(|_| Ok(snapshot_facts(&registry, 2)))
            .unwrap();
        assert!(store.has_skill_catalog(&digest));
        assert_eq!(read_catalog_id(&path, &digest).unwrap(), registry);
    }

    #[test]
    fn restores_only_the_visible_catalog_for_the_selected_agent_and_turn() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("events.jsonl");
        let alpha = skill_registry(&["alpha"]);
        let beta = skill_registry(&["beta"]);
        let mut store = EventStore::open(&path).unwrap();
        store
            .append_batch(|_| Ok(snapshot_facts(&alpha, 1)))
            .unwrap();
        store
            .append_batch(|_| Ok(snapshot_facts(&beta, 2)))
            .unwrap();
        let mut events = EventStore::replay(&path).unwrap();
        assert_eq!(
            restore_turn_snapshot(&path, &events, "main", 2)
                .unwrap()
                .unwrap()
                .registry,
            beta
        );
        assert!(
            restore_turn_snapshot(&path, &events, "review", 2)
                .unwrap()
                .is_none()
        );
        assert!(
            restore_turn_snapshot(&path, &events, "main", 3)
                .unwrap()
                .is_none()
        );

        let target = store.last_id();
        events.push(store.append(EventPayload::Unknown(json!({
            "kind": "runtime.operation",
            "record": {"operation": "message_rewind", "address": "main", "target_event_id": target}
        }))).unwrap());
        drop(store);
        assert!(
            restore_turn_snapshot(&path, &events, "main", 2)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            restore_turn_snapshot(&path, &events, "main", 1)
                .unwrap()
                .unwrap()
                .registry,
            alpha
        );
    }

    #[test]
    fn only_the_extraction_path_can_change_for_admitted_builtin_instructions() {
        let registry = SkillRegistry::builder().with_docs().build();
        let body = admission_body(&registry, crate::skill::bundle::NAME).unwrap();
        let admitted = CanonicalMessage::user_text(&body);
        let moved = body.replacen("builtin:kuku-docs", "/new/cache/kuku-docs", 1);
        assert_ne!(moved, body);
        assert!(has_admission(&admitted, &moved));
        assert!(!has_admission(&admitted, &format!("{moved} changed")));
        assert!(!has_admission(
            &admitted,
            &moved.replace(registry.docs_bundle().unwrap(), "changed")
        ));
        let local = admission_body(&skill_registry(&["alpha"]), "alpha").unwrap();
        assert!(!has_admission(
            &CanonicalMessage::user_text(&local),
            &local.replace("/skills/", "/other/")
        ));
    }

    #[test]
    fn skill_admission_requires_exact_input_or_a_complete_successful_tool_result() {
        let body = admission_body(&skill_registry(&["alpha"]), "alpha").unwrap();
        assert!(has_admission(&CanonicalMessage::user_text(&body), &body));
        assert!(!has_admission(
            &CanonicalMessage::user_text(format!("quoted {body}")),
            &body
        ));
        for (status, truncated, expected) in [
            ("ok", false, true),
            ("ok", true, false),
            ("blocked", false, false),
            ("error", false, false),
            ("cancelled", false, false),
        ] {
            let message = CanonicalMessage::user(vec![MessageBlock::ToolResult(
                crate::context::ToolResult {
                    tool_call_id: "load".into(),
                    status: status.into(),
                    summary: String::new(),
                    model_content: body.clone(),
                    structured: None,
                    truncated,
                },
            )]);
            assert_eq!(expected, has_admission(&message, &body));
            assert!(!has_admission(&message, "other revision"));
        }
    }
}
