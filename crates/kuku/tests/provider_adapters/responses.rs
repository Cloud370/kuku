use serde_json::json;

use super::{
    assembly_with_multiblock_current_user, assembly_with_tool_history, assembly_with_tool_schema,
    render_responses_body, sample_assembly, test_catalog, test_request,
};

#[test]
fn render_responses_body_includes_prior_assistant_function_call() {
    let catalog = test_catalog();
    let body = render_responses_body(&test_request(
        &assembly_with_tool_history(),
        &catalog,
        "gpt-5.4",
        None,
    ));

    let input = body["input"].as_array().unwrap();

    assert!(input.iter().any(|item| {
        item["type"] == "function_call"
            && item["call_id"] == "toolu_01"
            && item["name"] == "find_files"
            && item["arguments"] == json!("{\"path\":\".\"}")
    }));
    assert!(input.iter().any(|item| {
        item["type"] == "function_call_output"
            && item["call_id"] == "toolu_01"
            && item["output"] == "README.md"
    }));
}

#[test]
fn render_responses_body_maps_current_user_blocks_to_content_parts() {
    let catalog = test_catalog();
    let body = render_responses_body(&test_request(
        &assembly_with_multiblock_current_user(),
        &catalog,
        "gpt-5.4",
        None,
    ));

    let input = body["input"].as_array().unwrap();
    let current = input.last().unwrap();
    let content = current["content"].as_array().unwrap();

    assert_eq!(current["type"], "message");
    assert_eq!(current["role"], "user");
    assert_eq!(
        content[0],
        json!({"type": "input_text", "text": "<kuku_system_notice>notice</kuku_system_notice>"})
    );
    assert_eq!(
        content[1],
        json!({"type": "input_text", "text": "Skill instructions"})
    );
    assert_eq!(
        content[2],
        json!({"type": "input_text", "text": "raw user input"})
    );
}

#[test]
fn render_responses_body_basic_text() {
    let catalog = test_catalog();
    let assembly = sample_assembly();
    let request = test_request(&assembly, &catalog, "gpt-5.4", Some(100));

    let body = render_responses_body(&request);

    assert_eq!("gpt-5.4", body["model"].as_str().unwrap());
    assert_eq!("developer", body["input"][0]["role"]);
    assert_eq!(
        "You are the agent running inside kuku, a file-native software engineering runtime.",
        body["input"][0]["content"][0]["text"].as_str().unwrap()
    );
    assert_eq!(100, body["max_output_tokens"].as_u64().unwrap());
    assert!(body["input"].is_array());
    assert!(body.get("stream").is_none());
    assert!(body.get("reasoning").is_none());
}

#[test]
fn render_responses_body_with_tools() {
    let catalog = test_catalog();
    let assembly = assembly_with_tool_schema();
    let request = test_request(&assembly, &catalog, "gpt-5.4", None);

    let body = render_responses_body(&request);
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(1, tools.len());
    let tool = &tools[0];
    assert_eq!("function", tool["type"].as_str().unwrap());
    assert_eq!("find_files", tool["name"].as_str().unwrap());
    assert!(tool["strict"].is_null());
    assert!(tool["parameters"].is_object());
}

#[test]
fn prepared_responses_request_uses_configured_reasoning_effort() {
    use super::provider::types::{ProviderKind, ResolvedProvider};
    let catalog = test_catalog();
    let assembly = sample_assembly();
    let request = test_request(&assembly, &catalog, "gpt-5.4", None);

    let mut config = ResolvedProvider {
        kind: ProviderKind::OpenAiResponses,
        model: request.model.into(),
        base_url: "https://api.openai.com/v1".into(),
        ..Default::default()
    };
    config.capabilities.profile = kuku::config::ProviderProfile::OpenAi;
    config.settings.reasoning_effort = Some("xhigh".into());
    let prepared = super::provider::prepare_provider_request(
        &config,
        &request,
        &super::test_correlation(&config),
    )
    .unwrap();
    let body = prepared.body.as_json();
    assert_eq!(body["stream"], true);
    assert_eq!(body["reasoning"]["effort"], "xhigh");
    assert_eq!(body["reasoning"]["summary"], "auto");
}
