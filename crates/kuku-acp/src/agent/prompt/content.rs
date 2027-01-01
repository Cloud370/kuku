//! Translate ACP content into one bounded SDK input, keeping attachment order.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use kuku::adapter::inspect_model;
use kuku::config::{Config, ImageInputSupport};
use kuku::execution::{ImageMarker, InputImage, MAX_INPUT_IMAGES, MAX_MODEL_IMAGE_BYTES};
use kuku::{AgentConfig, Input, RuntimeLimits, Session};
use serde_json::{Value, json};

use crate::agent::{Fault, INVALID, MAIN, field};

const IMAGE_SIZE: Fault = Fault(
    -32602,
    "Each prompt image must be at most 1 MiB before base64 encoding",
);
const INVALID_IMAGE: Fault = Fault(
    -32602,
    "Expected a valid PNG or JPEG matching the image mimeType",
);

pub(in crate::agent) fn capabilities(config: &Config) -> Value {
    // initialize precedes model selection. The client can switch routes
    // between prompts, so recheck the actual Session before saving images.
    let mut caps = json!({"embeddedContext": true});
    if config.models.keys().any(|route| {
        let agent = AgentConfig {
            connection: Some(route.connection.clone()),
            model: Some(route.model.clone()),
            ..Default::default()
        };
        inspect_model(config, &agent).is_ok_and(|selected| {
            selected.capabilities.image_input_support(true) == ImageInputSupport::Supported
        })
    }) {
        caps["image"] = Value::Bool(true);
    }
    caps
}

pub(in crate::agent) struct Content {
    text: String,
    images: Vec<Image>,
}

struct Image {
    marker: ImageMarker,
    mime: String,
    data: String,
}

pub(in crate::agent) fn parse(params: &Value) -> Result<Content, Fault> {
    let mut text = String::new();
    let mut images = Vec::new();
    let limit = RuntimeLimits::default().max_input_bytes;
    let mut append = |part: &str| {
        if !text.is_empty() {
            text.push('\n');
        }
        let offset = text.len();
        if offset + part.len() > limit {
            return Err(Fault(-32602, "Prompt exceeds the input byte limit"));
        }
        text.push_str(part);
        Ok(offset)
    };
    for block in params["prompt"].as_array().ok_or(INVALID)? {
        match field(block, "type")? {
            "text" => {
                append(block["text"].as_str().ok_or(INVALID)?)?;
            }
            // URIs are supplied by the user. Never open one or infer a trusted
            // workspace directory from an image or resource reference.
            "resource_link" => {
                append(field(block, "uri")?)?;
            }
            "resource" => {
                let resource = &block["resource"];
                let (Some(body), None) = (resource["text"].as_str(), resource.get("blob")) else {
                    return Err(Fault(-32602, "Only embedded text resources are supported"));
                };
                if !resource["mimeType"].is_null() && !resource["mimeType"].is_string() {
                    return Err(INVALID);
                }
                append(field(resource, "uri")?)?;
                append(body)?;
            }
            "image" => {
                if images.len() >= MAX_INPUT_IMAGES {
                    return Err(Fault(-32602, "Attach up to 4 images per prompt"));
                }
                let mime = field(block, "mimeType")?;
                if !matches!(mime, "image/png" | "image/jpeg") {
                    return Err(INVALID_IMAGE);
                }
                if !block["uri"].is_null() && !block["uri"].is_string() {
                    return Err(INVALID);
                }
                let data = field(block, "data")?;
                if data.len() > MAX_MODEL_IMAGE_BYTES.div_ceil(3) * 4 {
                    return Err(IMAGE_SIZE);
                }
                let label = format!("[Image #{}]", images.len() + 1);
                let offset = append(&label)?;
                images.push(Image {
                    marker: ImageMarker { offset, label },
                    mime: mime.to_owned(),
                    data: data.to_owned(),
                });
            }
            _ => return Err(Fault(-32602, "Unsupported prompt content type")),
        }
    }
    if text.trim().is_empty() {
        return Err(Fault(-32602, "Prompt is empty"));
    }
    Ok(Content { text, images })
}

impl Image {
    fn decode(self) -> Result<(ImageMarker, Vec<u8>), Fault> {
        let bytes = STANDARD
            .decode(self.data)
            .map_err(|_| Fault(-32602, "Invalid base64 image data"))?;
        if bytes.len() > MAX_MODEL_IMAGE_BYTES {
            return Err(IMAGE_SIZE);
        }
        let image = InputImage::from_bytes(&bytes).map_err(|_| INVALID_IMAGE)?;
        if image.media_type() != self.mime {
            return Err(INVALID_IMAGE);
        }
        Ok((self.marker, bytes))
    }
}

impl Content {
    pub(in crate::agent) async fn into_input(
        self,
        session: &Session,
        key: &str,
    ) -> Result<Input, Fault> {
        let mut input = Input::new(key, MAIN, self.text);
        if self.images.is_empty() {
            return Ok(input);
        }
        let selected = session.selection_for_config(MAIN, session.agent(MAIN)?.config)?;
        if selected.image_input != ImageInputSupport::Supported {
            return Err(Fault(
                -32602,
                "Select a model with image input or remove the images",
            ));
        }
        // Check the entire batch before staging any bytes in the Session.
        let images = tokio::task::spawn_blocking(move || {
            self.images
                .into_iter()
                .map(Image::decode)
                .collect::<Result<Vec<_>, _>>()
        })
        .await
        .map_err(|_| Fault(-32603, "Image validation failed"))??;
        for (marker, bytes) in images {
            let image = session
                .save_input_image(MAIN, &bytes)
                .await
                .map_err(input_error)?;
            input.images.push(image.with_marker(marker));
        }
        Ok(input)
    }
}

pub(in crate::agent) fn input_error(error: kuku::Error) -> Fault {
    match error {
        kuku::Error::InvalidArgument(_) => Fault(
            -32602,
            "Prompt exceeds the Session limits or is unsupported by the selected model",
        ),
        kuku::Error::OutputQuotaExceeded { .. } => Fault(
            -32603,
            "Session storage limit reached while saving an image",
        ),
        error => error.into(),
    }
}

/// The caller can keep the textual marker when retained bytes are unavailable.
pub(crate) fn replay_image(session: &Session, image: &InputImage) -> Option<Value> {
    let bytes = session.read_input_image(MAIN, image).ok()?;
    let mut block = json!({"type":"image", "mimeType":image.media_type()});
    block["data"] = Value::String(STANDARD.encode(bytes));
    Some(block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kuku::{Activation, SessionOptions};

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==";

    fn image() -> Value {
        json!({"type":"image","mimeType":"image/png","data":PNG})
    }

    fn config() -> Config {
        kuku::config::parse_config_text(
            r#"
default_model = { connection = "local", model = "text" }
[model.local.text]
[model.local.vision]
[provider.local]
format = "openai-chat"
base_url = "https://example.invalid/v1"
api_key = "fixture"
[provider.local.model_capabilities.vision.manual]
input_modalities = ["text", "image"]
[discovery]
auto_discover = false
"#,
        )
        .unwrap()
        .resolve()
        .unwrap()
    }

    #[test]
    fn only_advertises_modalities_available_on_a_registered_route() {
        let mut config = config();
        assert_eq!(
            capabilities(&config),
            json!({"embeddedContext":true, "image":true})
        );
        // A model declaration alone cannot enable an unsupported SDK adapter.
        config.providers.get_mut("local").unwrap().format =
            kuku::config::ProviderFormat::OpenAiResponses;
        assert_eq!(capabilities(&config), json!({"embeddedContext":true}));
        config.providers.get_mut("local").unwrap().format =
            kuku::config::ProviderFormat::OpenAiChat;
        config.models.retain(|route, _| route.model == "text");
        assert_eq!(capabilities(&config), json!({"embeddedContext":true}));
    }

    #[tokio::test]
    async fn session_storage_exhaustion_is_distinct_from_an_invalid_image() {
        let root = tempfile::tempdir().unwrap();
        let mut options = SessionOptions::new(root.path(), root.path().join("data"), config());
        // Only the retained output header fits.
        options.limits.max_retained_output_bytes = 4096;
        let session = Session::open(options).await.unwrap();
        session
            .create_agent(
                "create",
                MAIN,
                AgentConfig {
                    connection: Some("local".into()),
                    model: Some("vision".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let content = parse(&json!({"prompt":[image()]})).unwrap();
        let Fault(code, message) = content.into_input(&session, "quota").await.unwrap_err();
        assert_eq!(code, -32603);
        assert!(message.contains("storage limit"));
        assert!(session.pending_inputs(MAIN).unwrap().is_empty());
        session.close().await.unwrap();
    }

    #[test]
    fn links_stay_literal_and_embedded_text_keeps_the_uri_and_byte_order() {
        let content = parse(&json!({"prompt":[
            {"type":"text","text":"前"},
            {"type":"resource_link","uri":"https://example.invalid/file","name":"ignored"},
            {"type":"resource","resource":{"uri":"file:///missing","text":"a\nb\n","mimeType":"text/plain"}},
            {"type":"text","text":"後"}
        ]})).unwrap();
        assert_eq!(
            content.text,
            "前\nhttps://example.invalid/file\nfile:///missing\na\nb\n\n後"
        );
        assert!(content.images.is_empty());
    }

    #[test]
    fn rejects_incomplete_or_unsupported_blocks_without_partial_submission() {
        for block in [
            json!({"type":"resource_link"}),
            json!({"type":"resource","resource":{"text":"missing URI"}}),
            json!({"type":"resource","resource":{"uri":"u","blob":"YWJj"}}),
            json!({"type":"resource","resource":{"uri":"u","blob":"YWJj","text":"x"}}),
            json!({"type":"image","mimeType":"image/gif","data":PNG}),
            json!({"type":"image","mimeType":"image/png","uri":"file:///missing"}),
            json!({"type":"audio","mimeType":"audio/wav","data":"AAAA"}),
        ] {
            assert!(matches!(
                parse(&json!({"prompt":[{"type":"text","text":"ok"},block]})),
                Err(Fault(-32602, _))
            ));
        }
        assert!(parse(&json!({"prompt":[{"type":"text","text":"  "}]})).is_err());
    }

    #[test]
    fn accounts_for_separators_uris_markers_and_base64_padding() {
        let limit = RuntimeLimits::default().max_input_bytes;
        let mut params = json!({"prompt":[
            {"type":"resource","resource":{"uri":"u","text":"x".repeat(limit - "u\n\n[Image #1]".len())}},
            image()
        ]});
        assert_eq!(parse(&params).unwrap().text.len(), limit);
        params["prompt"][0]["resource"]["uri"] = json!("界");
        assert!(matches!(parse(&params), Err(Fault(-32602, _))));
        assert!(parse(&json!({"prompt":vec![image(); MAX_INPUT_IMAGES]})).is_ok());
        assert!(matches!(
            parse(&json!({"prompt":vec![image(); MAX_INPUT_IMAGES+1]})),
            Err(Fault(-32602, _))
        ));
        // One extra decoded byte fits the same number of base64 quartets.
        let data = STANDARD.encode(vec![0; MAX_MODEL_IMAGE_BYTES + 1]);
        let mut block = image();
        block["data"] = Value::String(data);
        let mut content = parse(&json!({"prompt":[block]})).unwrap();
        assert_eq!(
            content.images.pop().unwrap().decode().unwrap_err().1,
            IMAGE_SIZE.1
        );
        block["data"] = Value::String("A".repeat(MAX_MODEL_IMAGE_BYTES.div_ceil(3) * 4 + 1));
        assert!(matches!(
            parse(&json!({"prompt":[block]})),
            Err(Fault(-32602, _))
        ));
    }

    #[tokio::test]
    async fn validates_route_and_batch_before_saving_then_replays_queued_images_after_reopen() {
        let root = tempfile::tempdir().unwrap();
        let mut options = SessionOptions::new(root.path(), root.path().join("data"), config());
        let session = Session::open(options.clone()).await.unwrap();
        session
            .create_agent("create", MAIN, AgentConfig::default())
            .unwrap();
        let cursor = || session.agent_with_cursor(MAIN).unwrap().1;
        let before = cursor();
        let content = parse(&json!({"prompt":[image()]})).unwrap();
        assert!(matches!(
            content.into_input(&session, "unsupported").await,
            Err(Fault(-32602, _))
        ));
        assert_eq!(cursor(), before);
        session
            .configure_agent(
                "switch",
                MAIN,
                AgentConfig {
                    connection: Some("local".into()),
                    model: Some("vision".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let before = cursor();
        for (mime, data) in [
            ("image/jpeg", PNG),
            ("image/png", "!"),
            ("image/png", "YQ=="),
        ] {
            let bad = json!({"type":"image","mimeType":mime,"data":data});
            let content = parse(&json!({"prompt":[image(),bad]})).unwrap();
            assert!(matches!(
                content.into_input(&session, "bad").await,
                Err(Fault(-32602, _))
            ));
            assert_eq!(cursor(), before);
        }
        let mut first = image();
        first["uri"] = json!("file:///private/unused.png");
        let content =
            parse(&json!({"prompt":[{"type":"text","text":"看"},first,image()]})).unwrap();
        let mut input = content.into_input(&session, "queued").await.unwrap();
        input.activation = Activation::Enqueue;
        session.send(input).unwrap();
        options.session_id = Some(session.id().to_owned());
        session.close().await.unwrap();
        let reopened = Session::open(options).await.unwrap();
        let input = reopened.pending_inputs(MAIN).unwrap().pop().unwrap().input;
        assert_eq!(input.text, "看\n[Image #1]\n[Image #2]");
        assert_eq!(input.images.len(), 2);
        for (i, stored) in input.images.iter().enumerate() {
            assert!(stored.source_dir().is_none());
            let marker = stored.marker().unwrap();
            assert_eq!(
                marker.offset,
                input.text.find(&format!("[Image #{}]", i + 1)).unwrap()
            );
            assert_eq!(replay_image(&reopened, stored).unwrap(), image());
        }
        reopened.close().await.unwrap();
    }
}
