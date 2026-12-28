use serde_json::{Value, json};

use super::definition::SkillDefinition;
use super::registry::SkillRegistry;

pub(crate) const LIST_DEFAULT: usize = 20;
pub(crate) const LIST_MAX: usize = 50;
pub(crate) const SEARCH_DEFAULT: usize = 10;
pub(crate) const SEARCH_MAX: usize = 25;
pub(crate) const PAGE_BYTES: usize = 20_000;
// Reserve the compact JSON envelope, including all counters at usize::MAX.
const ROWS_BYTES: usize = PAGE_BYTES - 256;

pub(crate) fn list_skills_result(
    registry: &SkillRegistry,
    args: &Value,
    is_loaded: impl Fn(&str) -> bool,
) -> Result<Value, String> {
    let (offset, limit) = pagination(args, &["offset", "limit"], LIST_DEFAULT, LIST_MAX)?;
    let names = registry.listing_names();
    skill_page(
        names
            .iter()
            .skip(offset)
            .filter_map(|name| registry.get(name)),
        names.len(),
        offset,
        limit,
        is_loaded,
    )
}

pub(crate) fn search_skills_result(
    registry: &SkillRegistry,
    args: &Value,
    is_loaded: impl Fn(&str) -> bool,
) -> Result<Value, String> {
    let (offset, limit) = pagination(
        args,
        &["query", "offset", "limit"],
        SEARCH_DEFAULT,
        SEARCH_MAX,
    )?;
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .ok_or("query must be a non-empty string")?;

    let mut matches = registry
        .definitions()
        .into_iter()
        .filter_map(|definition| {
            let score = skill_search_score(definition, query)?;
            Some((score, definition))
        })
        .collect::<Vec<_>>();
    matches.sort_by(|(left_score, left_def), (right_score, right_def)| {
        right_score
            .cmp(left_score)
            .then_with(|| left_def.name.cmp(&right_def.name))
    });

    skill_page(
        matches
            .iter()
            .skip(offset)
            .map(|(_, definition)| *definition),
        matches.len(),
        offset,
        limit,
        is_loaded,
    )
}

fn pagination(
    args: &Value,
    allowed: &[&str],
    default: usize,
    max: usize,
) -> Result<(usize, usize), String> {
    let fields = args.as_object().ok_or("expected a JSON object")?;
    if fields.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(format!(
            "expected only these arguments: {}",
            allowed.join(", ")
        ));
    }
    let number = |key: &str, default| match fields.get(key) {
        None => Some(default),
        Some(value) => value.as_u64().and_then(|n| usize::try_from(n).ok()),
    };
    let offset =
        number("offset", 0).ok_or("offset must be a non-negative integer (records to skip)")?;
    let limit = number("limit", default)
        .filter(|limit| (1..=max).contains(limit))
        .ok_or_else(|| format!("limit must be an integer from 1 to {max}"))?;
    Ok((offset, limit))
}

fn skill_page<'a>(
    definitions: impl Iterator<Item = &'a SkillDefinition>,
    total: usize,
    offset: usize,
    limit: usize,
    is_loaded: impl Fn(&str) -> bool,
) -> Result<Value, String> {
    let mut remaining = ROWS_BYTES;
    let mut skills = Vec::new();
    for definition in definitions.take(limit) {
        let (item, bytes) = skill_item(definition, is_loaded(&definition.name));
        let Some(rest) = remaining.checked_sub(bytes + usize::from(!skills.is_empty())) else {
            if skills.is_empty() {
                return Err(
                    "Skill metadata exceeds the page size. Shorten its name or directory.".into(),
                );
            }
            break;
        };
        remaining = rest;
        skills.push(item);
    }
    let next = offset.saturating_add(skills.len());
    let mut page = json!({
        "offset": offset,
        "limit": limit,
        "total": total,
        "count": skills.len(),
        "has_more": next < total,
    });
    if next < total {
        page["next_offset"] = json!(next);
    }
    page["skills"] = Value::Array(skills);
    Ok(page)
}

// A row must fit on an otherwise empty page. Keep the exact name and revision
// status even when JSON escaping makes a description larger than the page.
pub(crate) fn skill_item(definition: &SkillDefinition, loaded: bool) -> (Value, usize) {
    let description = &definition.description;
    let mut item = json!({
        "name": definition.name,
        "source": definition.source.as_str(),
        "skill_directory": definition.source_path,
        "loaded": loaded,
    });
    let mut end = description.floor_char_boundary(ROWS_BYTES);
    loop {
        item["description"] = json!(&description[..end]);
        if end < description.len() {
            item["description_truncated"] = json!(true);
        }
        let bytes = item.to_string().len();
        if bytes <= ROWS_BYTES || end == 0 {
            return (item, bytes);
        }
        end = description.floor_char_boundary(end / 2);
    }
}

fn skill_search_score(
    definition: &SkillDefinition,
    query: &str,
) -> Option<(u32, u32, u32, u32, u32)> {
    let normalized_query = normalize(query);
    if normalized_query.is_empty() {
        return None;
    }
    let terms = normalized_query
        .split_whitespace()
        .filter(|term| !term.is_empty())
        .collect::<Vec<_>>();
    if terms.is_empty() {
        return None;
    }

    let title = skill_title(definition);
    let headings = skill_headings(definition);
    let body = skill_body(definition);

    let name_score = field_score(&normalize(&definition.name), &normalized_query, &terms);
    let description_score = field_score(
        &normalize(&definition.description),
        &normalized_query,
        &terms,
    );
    let title_score = field_score(&normalize(&title), &normalized_query, &terms);
    let heading_score = field_score(&normalize(&headings), &normalized_query, &terms);
    let body_score = field_score(&normalize(&body), &normalized_query, &terms);

    let total =
        name_score * 32 + description_score * 16 + title_score * 8 + heading_score * 4 + body_score;
    (total > 0).then_some((
        total,
        name_score,
        description_score + title_score,
        heading_score,
        body_score,
    ))
}

fn field_score(field: &str, query: &str, terms: &[&str]) -> u32 {
    if field.is_empty() {
        return 0;
    }
    let mut score = 0;
    if field.contains(query) {
        score += 8;
    }
    for term in terms {
        if field.contains(term) {
            score += 1;
        }
    }
    score
}

fn skill_title(definition: &SkillDefinition) -> String {
    if let Some(title) = definition.metadata.get("title").and_then(Value::as_str) {
        return title.to_string();
    }
    definition
        .instructions
        .lines()
        .find_map(|line| line.strip_prefix("# ").map(str::trim))
        .unwrap_or_default()
        .to_string()
}

fn skill_headings(definition: &SkillDefinition) -> String {
    definition
        .instructions
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            trimmed
                .strip_prefix('#')
                .map(|rest| rest.trim_start_matches('#').trim())
                .filter(|heading| !heading.is_empty())
                .map(str::to_string)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn skill_body(definition: &SkillDefinition) -> String {
    definition
        .instructions
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
}

fn normalize(value: &str) -> String {
    value.chars().flat_map(|ch| ch.to_lowercase()).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::skill::definition::{SkillDefinition, SkillSource};
    use crate::skill::registry::SkillRegistry;

    fn skill(
        name: &str,
        description: &str,
        instructions: &str,
        metadata: serde_json::Value,
    ) -> SkillDefinition {
        let mut definition = SkillDefinition {
            name: name.to_string(),
            description: description.to_string(),
            instructions: instructions.to_string(),
            source: SkillSource::Project,
            hash: String::new(),
            source_path: Some(format!("/skills/{name}")),
            license: None,
            compatibility: None,
            metadata,
        };
        definition.hash = definition.compute_hash();
        definition
    }

    fn registry() -> SkillRegistry {
        SkillRegistry::builder()
            .with_definition(skill(
                "alpha",
                "Alpha workflow",
                "# Alpha\n\nGeneral setup.",
                json!({"title": "Alpha Title"}),
            ))
            .with_definition(skill(
                "beta-review",
                "Ranking review pull requests",
                "# Beta\n\n## Ranking\nFocus on ranking results.",
                json!({"title": "Beta Review"}),
            ))
            .with_definition(skill(
                "gamma",
                "General helper",
                "# Search Wizard\n\n## Ranking\nbody mentions ranking twice. ranking",
                json!({}),
            ))
            .build()
    }

    #[test]
    fn list_skills_pages_snapshot_and_marks_loaded() {
        let result =
            super::list_skills_result(&registry(), &json!({ "offset": 1, "limit": 1 }), |name| {
                name == "beta-review"
            })
            .unwrap();

        assert_eq!(result["offset"], 1);
        assert_eq!(result["limit"], 1);
        assert_eq!(result["total"], 3);
        assert_eq!(result["count"], 1);
        assert_eq!(result["has_more"], true);
        assert_eq!(result["next_offset"], 2);
        assert_eq!(result["skills"].as_array().unwrap().len(), 1);
        assert_eq!(result["skills"][0]["name"], "beta-review");
        assert_eq!(result["skills"][0]["loaded"], true);
        assert_eq!(result["skills"][0]["source"], "project");
    }

    #[test]
    fn search_skills_ranks_name_then_description_then_body() {
        let result = super::search_skills_result(
            &registry(),
            &json!({ "query": "ranking", "limit": 3 }),
            |name| name == "beta-review",
        )
        .unwrap();
        let items = result["skills"].as_array().unwrap();

        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["name"], "beta-review");
        assert_eq!(items[0]["loaded"], true);
        assert_eq!(items[1]["name"], "gamma");
    }

    #[test]
    fn search_skills_is_case_insensitive_and_matches_metadata_title() {
        let result = super::search_skills_result(
            &registry(),
            &json!({ "query": "alpha title", "limit": 10 }),
            |name| name == "beta-review",
        )
        .unwrap();
        let items = result["skills"].as_array().unwrap();

        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["name"], "alpha");
    }

    #[test]
    fn pages_apply_defaults_and_validate_limits() {
        let registry = registry();
        let list = |args| super::list_skills_result(&registry, &args, |_| false);
        let search = |args| super::search_skills_result(&registry, &args, |_| false);
        assert_eq!(list(json!({})).unwrap()["limit"], 20);
        assert_eq!(search(json!({"query":"ranking"})).unwrap()["limit"], 10);
        assert_eq!(list(json!({"limit":50})).unwrap()["limit"], 50);
        assert_eq!(
            search(json!({"query":"ranking","limit":25})).unwrap()["limit"],
            25
        );
        assert!(list(json!({"limit":51})).unwrap_err().contains("50"));
        assert!(
            search(json!({"query":"ranking","limit":26}))
                .unwrap_err()
                .contains("25")
        );
        for value in [json!(-1), json!(0.5), json!(null), json!("2")] {
            assert!(
                list(json!({"offset":value}))
                    .unwrap_err()
                    .contains("offset")
            );
            assert!(
                search(json!({"query":"a","limit":value}))
                    .unwrap_err()
                    .contains("limit")
            );
        }
        assert!(list(json!({"limit":0})).unwrap_err().contains("limit"));
        assert!(list(json!({"page":1})).is_err());
        for args in [json!({}), json!({"query":"  "}), json!({"query":true})] {
            assert!(search(args).unwrap_err().contains("query"));
        }
    }

    #[test]
    fn search_offset_skips_ranked_matches_and_stops_at_the_end() {
        let registry = registry();
        let search = |offset| {
            super::search_skills_result(
                &registry,
                &json!({"query":"ranking","offset":offset,"limit":1}),
                |_| false,
            )
            .unwrap()
        };
        let first = search(0usize);
        assert_eq!(first["total"], 2);
        assert_eq!(first["skills"][0]["name"], "beta-review");
        assert_eq!(first["next_offset"], 1);
        let last = search(1);
        assert_eq!(last["skills"][0]["name"], "gamma");
        assert_eq!(last["has_more"], false);
        assert!(last.get("next_offset").is_none());
        let empty = search(usize::MAX);
        assert_eq!(empty["skills"], json!([]));
        assert_eq!(empty["has_more"], false);
        assert!(empty.get("next_offset").is_none());
    }
}
