use std::env;
use std::path::PathBuf;

use kuku::config::parse_config_text;
use serde_json::json;

use super::*;

fn options(root: &Path) -> SessionOptions {
    let config = parse_config_text(
        r#"
default_model = { connection = "test", model = "fixture" }
[provider.test]
format = "openai-chat"
base_url = "https://provider.invalid/v1"
api_key = "fixture-only"
"#,
    )
    .unwrap()
    .resolve()
    .unwrap();
    SessionOptions::new(root, root.join("data"), config)
}

fn python() -> PathBuf {
    let exe = if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    };
    env::split_paths(&env::var_os("PATH").unwrap())
        .map(|dir| dir.join(exe))
        .find(|path| path.is_absolute() && path.is_file())
        .expect("Python is required by the SDK stdio fixture")
}

fn server() -> Value {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../kuku/tests/mcp_stdio/server.py"
    );
    json!({
        "name":"t3_code", "command":python(),
        "args":["-I", "-u", script, "normal", "private argv"],
        "env":[
            {"name":"MCP_FIXTURE","value":"test-env-secret"},
            {"name":"ACCOUNT","value":"private account"},
        ]
    })
}

#[tokio::test]
async fn reconnect_binds_the_effective_environment_without_exposing_launch_details() {
    let root = tempfile::tempdir().unwrap();
    let mut entry = server();
    let mut original = options(root.path());
    install(&mut original, std::slice::from_ref(&entry))
        .await
        .unwrap();
    assert_eq!(original.mcp_servers.len(), 1);
    let tools = original.mcp_servers[0].tools();
    assert_eq!(tools.len(), 2);
    let spec = &tools[1];
    assert_eq!(spec.name, "mcp__t3_code__Second.echo");
    assert!(spec.binding.is_some());
    let exposed = format!(
        "{:?} {}",
        original.mcp_servers,
        serde_json::to_string(&spec).unwrap()
    );
    for secret in [
        "private argv",
        "test-env-secret",
        "private account",
        "server.py",
    ] {
        assert!(!exposed.contains(secret));
    }
    drop(original);

    entry["env"].as_array_mut().unwrap().reverse();
    for (account, same) in [("private account", true), ("other account", false)] {
        entry["env"][0]["value"] = json!(account);
        let mut reopened = options(root.path());
        install(&mut reopened, std::slice::from_ref(&entry))
            .await
            .unwrap();
        let current = &reopened.mcp_servers[0].tools()[1];
        assert_eq!(spec.input_schema, current.input_schema);
        assert_eq!(spec.binding == current.binding, same);
    }
}

#[tokio::test]
async fn every_entry_is_checked_before_the_first_process_starts() {
    let root = tempfile::tempdir().unwrap();
    let mut options = options(root.path());
    install(&mut options, &[]).await.unwrap();
    let marker = json!({
        "name":"t3-code","command":python(),"env":[],
        "args":["-I", "-c", "from pathlib import Path; Path('started').touch()"]
    });
    for (field, value) in [
        ("type", json!("http")),
        ("type", json!("sse")),
        ("url", json!("https://private.invalid")),
        ("name", json!("t3-code")),
        ("name", json!("a__b")),
        ("name", json!("a_")),
        ("name", json!("a.b")),
        ("command", json!("relative")),
        ("command", json!(format!("{}\0", python().display()))),
        ("args", json!([1])),
        ("args", json!(["bad\0arg"])),
        ("args", json!(vec![""; MAX_ARGS + 1])),
        ("env", json!({"TOKEN":"private"})),
        ("env", json!([["TOKEN", "private"]])),
        ("env", json!([{"name":"a=b","value":"private"}])),
        ("env", json!([{"name":"a","value":"private\0"}])),
        (
            "env",
            json!([{"name":"a","value":"1"},{"name":"a","value":"2"}]),
        ),
        (
            "env",
            json!(vec![json!({"name":"a","value":"1"}); MAX_ENV + 1]),
        ),
    ] {
        let mut invalid = server();
        invalid[field] = value;
        let error = install(&mut options, &[marker.clone(), invalid])
            .await
            .unwrap_err();
        assert!(error.starts_with("mcpServers[1]"), "{field}: {error}");
        if field == "type" {
            assert!(error.contains("HTTP") && error.contains("SSE"));
        }
        assert!(!error.contains("private"));
    }
    assert!(!root.path().join("started").exists());
    assert!(options.mcp_servers.is_empty());
}

#[tokio::test]
async fn oversized_or_failed_discovery_publishes_no_partial_catalog() {
    let root = tempfile::tempdir().unwrap();
    let mut options = options(root.path());
    let error = install(&mut options, &vec![Value::Null; MAX_SERVERS + 1])
        .await
        .unwrap_err();
    assert!(error.contains("servers"));
    let mut large = server();
    large["_meta"] = json!({"opaque":"x".repeat(MAX_CONFIG_BYTES)});
    let error = install(&mut options, &[large]).await.unwrap_err();
    assert!(error.contains("bytes"));

    let mut missing = server();
    missing["name"] = json!("missing");
    missing["command"] = json!(root.path().join("private-command"));
    let error = install(&mut options, &[server(), missing])
        .await
        .unwrap_err();
    assert_eq!(error, "mcpServers[1]: MCP stdio discovery failed");
    assert!(options.mcp_servers.is_empty());
}
