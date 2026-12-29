use serde_json::json;

use crate::config::{Config, ModelCapabilityDeclaration, parse_config_text};

use super::list_models;
use super::{MAX_DEFAULT_BYTES, MAX_PURPOSE_BYTES, MAX_STRUCTURED_ROWS_BYTES, MAX_TEXT_BYTES};

const CONFIG: &str = r#"
default_model = { connection = "gateway", model = "fixture" }

[provider.gateway]
format = "openai-chat"
base_url = "http://127.0.0.1:9"
api_key = "test-credential-never-in-catalog"
profile = "compatible"

[model.gateway.fixture]
max_output_tokens = 1024
"#;

#[test]
fn catalog_exposes_configured_modalities_separately_from_runtime_support() {
    let mut raw = parse_config_text(CONFIG).unwrap();
    raw.provider
        .get_mut("gateway")
        .unwrap()
        .options
        .model_capabilities
        .entry("fixture".into())
        .or_default()
        .manual = Some(ModelCapabilityDeclaration {
        input_modalities: Some(vec!["text".into(), "image".into()]),
        output_modalities: Some(vec!["text".into(), "image".into()]),
        ..Default::default()
    });
    let config = raw.resolve().unwrap();
    let result = list_models(&json!({}), &config, true, None);
    assert_eq!(result.status, "ok");
    assert!(!result.truncated);
    assert!(
        result
            .model_content
            .contains("Default for new Sessions: \"gateway\" \"fixture\"")
    );
    assert!(
        result
            .model_content
            .contains("[\"text\",\"image\"] → [\"text\",\"image\"]")
    );
    assert!(result.model_content.contains(" | supported | \"text\""));
    assert!(!result.model_content.contains("test-credential"));
    let payload = result.structured.unwrap();
    assert_eq!(payload["models"][0]["image_input"], "supported");
    assert_eq!(
        payload["models"][0]["input_modalities"],
        json!(["text", "image"])
    );
    assert_eq!(
        payload["models"][0]["output_modalities"],
        json!(["text", "image"])
    );
    assert_eq!(payload["models"][0]["output"], "text");
    assert_eq!(payload["omitted_routes"], 0);
    assert_eq!(payload["has_more"], false);
    assert!(payload["next_offset"].is_null());
    let custom_adapter = list_models(&json!({}), &config, false, None);
    assert!(
        custom_adapter
            .model_content
            .contains("unsupported on this route | \"text\"")
    );
    let custom_payload = custom_adapter.structured.unwrap();
    assert_eq!(
        custom_payload["models"][0]["input_modalities"],
        json!(["text", "image"])
    );
    assert_eq!(
        custom_payload["models"][0]["image_input"],
        "unsupported_on_route"
    );
    for invalid in [
        json!({"query":"fixture"}),
        json!({"offset":-1}),
        json!({"limit":0}),
    ] {
        assert_eq!(list_models(&invalid, &config, true, None).status, "error");
    }
}

#[test]
fn model_pages_advance_past_a_route_too_large_to_show() {
    let mut raw = parse_config_text(CONFIG).unwrap();
    let routes = raw.model.get_mut("gateway").unwrap();
    let route = routes["fixture"].clone();
    routes.insert("g".repeat(MAX_TEXT_BYTES + 1), route.clone());
    routes.insert("last".into(), route);
    let config = raw.resolve().unwrap();
    let mut args = json!({"offset":0, "limit":1});
    let first = list_models(&args, &config, true, None);
    assert!(first.model_content.contains("offset=1"));
    let first = first.structured.unwrap();
    assert_eq!(first["models"][0]["model"], "fixture");
    assert_eq!(first["next_offset"], 1);
    args["offset"] = first["next_offset"].clone();
    let skipped = list_models(&args, &config, true, None);
    assert!(skipped.model_content.contains("too large"));
    assert!(skipped.model_content.contains("offset=2"));
    let skipped = skipped.structured.unwrap();
    assert_eq!(skipped["models"], json!([]));
    assert_eq!(skipped["has_more"], true);
    assert_eq!(skipped["next_offset"], 2);
    args["offset"] = skipped["next_offset"].clone();
    let last = list_models(&args, &config, true, None);
    assert!(
        last.model_content
            .ends_with("<kuku_page>End of model list.</kuku_page>")
    );
    let last = last.structured.unwrap();
    assert_eq!(last["models"][0]["model"], "last");
    assert_eq!(last["has_more"], false);
    assert!(last["next_offset"].is_null());
    let beyond = list_models(&json!({"offset":99}), &config, true, None);
    assert!(!beyond.model_content.contains("No models are configured"));
    assert_eq!(beyond.structured.unwrap()["models"], json!([]));
}

#[test]
fn model_catalog_bounds_both_representations_without_cutting_model_ids() {
    let mut raw = parse_config_text(CONFIG).unwrap();
    let routes = raw.model.get_mut("gateway").unwrap();
    let route = routes["fixture"].clone();
    let enormous = "long".repeat(163_840);
    let mut described = route.clone();
    described.purpose = Some("🦀".repeat(150_000));
    routes.insert("fixture".into(), described.clone());
    routes.insert(enormous.clone(), route);
    for n in 0..512 {
        let mut described = described.clone();
        described.purpose = Some("auditor ".repeat(32));
        routes.insert(format!("extra-{n:03}"), described);
    }
    let config: Config = raw.resolve().unwrap();
    let result = list_models(&json!({}), &config, true, None);
    assert_eq!(result.status, "ok");
    assert!(result.truncated);
    assert!(result.model_content.len() <= MAX_TEXT_BYTES);
    assert!(result.model_content.contains("routes omitted"));
    let payload = result.structured.unwrap();
    let rows = payload["models"].as_array().unwrap();
    assert!(payload.to_string().len() <= MAX_STRUCTURED_ROWS_BYTES + MAX_DEFAULT_BYTES + 512);
    assert_eq!(
        rows.len() + payload["omitted_routes"].as_u64().unwrap() as usize,
        514
    );
    assert!(rows.iter().all(|row| row["model"] != enormous));
    assert_eq!(payload["next_offset"], rows.len());
    let next = list_models(
        &json!({"offset":payload["next_offset"]}),
        &config,
        true,
        None,
    );
    let next = next.structured.unwrap();
    assert_eq!(
        next["models"][0]["model"],
        format!("extra-{:03}", rows.len())
    );
}

#[test]
fn long_optional_purpose_keeps_the_exact_route_usable_in_a_small_catalog() {
    let mut raw = parse_config_text(CONFIG).unwrap();
    raw.model
        .get_mut("gateway")
        .unwrap()
        .get_mut("fixture")
        .unwrap()
        .purpose = Some("🦀".repeat(800));
    let result = list_models(&json!({}), &raw.resolve().unwrap(), true, None);
    assert!(result.truncated);
    assert!(result.model_content.contains("Some metadata was shortened"));
    let payload = result.structured.unwrap();
    assert_eq!(payload["omitted_routes"], 0);
    assert_eq!(payload["models"][0]["model"], "fixture");
    let purpose = payload["models"][0]["purpose"].as_str().unwrap();
    assert!(purpose.len() <= MAX_PURPOSE_BYTES + '…'.len_utf8());
    assert!(purpose.ends_with('…'));
}
