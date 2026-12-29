use std::path::Path;

use sha2::{Digest, Sha256};

use crate::execution::{
    ImageMarker, ImageMime, InputImage, MAX_INPUT_IMAGES, MAX_MODEL_IMAGE_BYTES, ModelImage,
    OutputReference,
};
use crate::tool::builtin::run_command::output::{
    MAX_FRAME_BYTES, OutputLimits, OutputWriter, framed_bytes, read_complete_stdout_bytes,
};
use crate::{Error, Result};

use super::record::Record;
use super::recovery::read_state;
use super::retention::{OutputStore, open_retained_output, output_dir};
use super::{OutputStream, Session, ensure_open};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct RetainedModelImage {
    pub(super) agent: String,
    pub(super) turn: Option<u64>,
    pub(super) digest: String,
    pub(super) image: ModelImage,
    #[serde(default)]
    pub(super) referenced: bool,
    #[serde(default)]
    pub(super) staged: bool,
}

impl super::AgentSnapshot {
    /// Resolve a draft's source only when steering and a new Turn agree on its workspace.
    pub fn draft_image_source<'a>(
        &self,
        workspace: &Path,
        image: &'a InputImage,
    ) -> Option<&'a str> {
        let requested = self.config.workspace.as_deref().unwrap_or(workspace);
        if let Some(active) = &self.active_config
            && active.workspace.as_deref().unwrap_or(workspace) != requested
        {
            return None;
        }
        image.source_dir_in(requested)
    }
}

impl Session {
    /// Save an encoded image for a later input to this Agent.
    pub async fn save_input_image(&self, agent: &str, bytes: &[u8]) -> Result<InputImage> {
        let image = InputImage::from_bytes(bytes)?;
        self.retain_image(agent, None, image.key(agent), image.mime, bytes)
            .await?;
        Ok(image)
    }

    pub(super) fn prepare_input_images(
        &self,
        state: &super::record::State,
        input: &mut super::Input,
        config: &super::AgentConfig,
    ) -> Result<()> {
        if input.images.is_empty() {
            return Ok(());
        }
        if input.images.len() > MAX_INPUT_IMAGES {
            return Err(Error::InvalidArgument(format!(
                "attach up to {MAX_INPUT_IMAGES} images"
            )));
        }
        self.validate_image_route(config)?;
        ImageMarker::validate_all(
            &input.text,
            input.images.iter().filter_map(InputImage::marker),
        )?;
        // Steering can join the active Turn, whose workspace is frozen even
        // when the requested configuration changes at the next Step.
        let source_config = match input.timing {
            super::InputTiming::NextStep => state
                .agent(&input.target)?
                .snapshot
                .active_config
                .as_ref()
                .unwrap_or(config),
            super::InputTiming::NextTurn => config,
        };
        let workspace = self.workspace_for(source_config);
        for image in &mut input.images {
            input_image_output(state, &input.target, image)?;
            image.bind_source(workspace);
        }
        Ok(())
    }

    pub(super) fn validate_image_route(&self, config: &super::AgentConfig) -> Result<()> {
        require_image_input(
            &self.resolve_model(config)?,
            self.inner.options.model_adapter.is_none(),
        )
    }

    pub(super) fn validate_queued_image_route(
        &self,
        agent: &super::record::AgentState,
        config: &super::AgentConfig,
    ) -> Result<()> {
        if agent
            .inbox
            .iter()
            .any(|entry| entry.accepted_turn.is_none() && !entry.input.images.is_empty())
            && self.validate_image_route(config).is_err()
        {
            return Err(Error::InvalidArgument(
                "Withdraw queued images before switching to a model that cannot receive them."
                    .into(),
            ));
        }
        Ok(())
    }

    /// Read an image previously saved for this agent.
    pub fn read_input_image(&self, agent: &str, image: &InputImage) -> Result<Vec<u8>> {
        let output = input_image_output(&self.inner.state.lock().unwrap(), agent, image)?;
        let bytes = self.read_model_image(agent, &output)?;
        if image.transparency.is_none() {
            crate::execution::validate_image(&bytes, image.mime)?;
        }
        Ok(bytes)
    }

    /// Read stored images and their workspace-checked draft directories from
    /// the same snapshot without opening a runtime writer.
    pub fn read_saved_input_images(
        events_path: &Path,
        workspace: &Path,
        agent: &str,
        images: &[InputImage],
    ) -> Result<Vec<(Vec<u8>, Option<String>)>> {
        let dir = output_dir(events_path)?;
        let (state, _, _) = read_state(
            events_path,
            super::record::State {
                outputs: OutputStore::read_index(&dir)?,
                ..Default::default()
            },
        )?;
        let snapshot = &state.agent(agent)?.snapshot;
        images
            .iter()
            .map(|image| {
                let output = input_image_output(&state, agent, image)?;
                let file = open_retained_output(&dir, &output.output.id)?;
                let bytes = read_complete_stdout_bytes(file, image.byte_len())?;
                if InputImage::digest(&bytes) != image.digest
                    || ImageMime::detect(&bytes) != Some(image.mime)
                {
                    return Err(Error::InvalidEventStream(
                        "input image content changed".into(),
                    ));
                }
                Ok((
                    bytes,
                    snapshot
                        .draft_image_source(workspace, image)
                        .map(str::to_owned),
                ))
            })
            .collect()
    }

    pub(crate) async fn retain_model_image(
        &self,
        agent: &str,
        turn: u64,
        view: &crate::tool::builtin::ImageView,
    ) -> Result<ModelImage> {
        let (mime, bytes) = view.encoded();
        self.retain_image(agent, Some(turn), image_digest(agent, bytes), mime, bytes)
            .await
    }

    async fn retain_image(
        &self,
        agent: &str,
        turn: Option<u64>,
        digest: String,
        mime: ImageMime,
        bytes: &[u8],
    ) -> Result<ModelImage> {
        if bytes.len() > MAX_MODEL_IMAGE_BYTES || ImageMime::detect(bytes) != Some(mime) {
            return Err(Error::InvalidArgument("invalid or oversized image".into()));
        }
        let _write = self.inner.value_writes.lock().await;
        {
            let mut state = self.inner.state.lock().unwrap();
            ensure_open(&state)?;
            if let Some(id) = state.model_image_ids.get(&digest) {
                if state.outputs.owned_by(agent, id) {
                    let retained = &state.model_images[id];
                    let image = retained.image.clone();
                    if retained.turn != turn {
                        self.commit(
                            &mut state,
                            Record::ModelImageSaved {
                                agent: agent.into(),
                                turn,
                                digest,
                                image: image.clone(),
                            },
                        )?;
                    }
                    if turn.is_none() && !state.model_images[&image.output.id].referenced {
                        self.commit(
                            &mut state,
                            Record::InputImageRestaged {
                                id: image.output.id.clone(),
                                at: std::time::SystemTime::now(),
                            },
                        )?;
                    }
                    return Ok(image);
                }
            }
        }
        let size = framed_bytes(bytes.len() as u64);
        let mut reservation = self.reserve_retained_output(agent, size..=size, None)?;
        let mut writer = OutputWriter::create(
            &output_dir(self.events_path())?,
            reservation.id(),
            OutputLimits {
                max_output_bytes: reservation.max_bytes(),
                max_preview_bytes: 0,
            },
        )
        .await?;
        for chunk in bytes.chunks(MAX_FRAME_BYTES) {
            writer.write(OutputStream::Stdout, chunk).await?;
        }
        writer.finish(false).await?;

        let image = ModelImage {
            mime,
            output: OutputReference {
                id: reservation.id().into(),
                offset: 0,
                bytes: bytes.len() as u64,
            },
        };
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        self.commit(
            &mut state,
            Record::ModelImageSaved {
                agent: agent.into(),
                turn,
                digest,
                image: image.clone(),
            },
        )?;
        reservation.keep();
        Ok(image)
    }

    pub(crate) fn read_model_image(&self, agent: &str, image: &ModelImage) -> Result<Vec<u8>> {
        let reference = &image.output;
        let (digest, input) = {
            let state = self.inner.state.lock().unwrap();
            let retained = state
                .model_images
                .get(&reference.id)
                .filter(|retained| retained.image == *image)
                .filter(|_| state.outputs.owned_by(agent, &reference.id))
                .ok_or_else(|| Error::OutputUnavailable(reference.id.clone()))?;
            (retained.digest.clone(), retained.turn.is_none())
        };
        if reference.offset != 0 || reference.bytes > MAX_MODEL_IMAGE_BYTES as u64 {
            return Err(Error::InvalidEventStream(
                "invalid model image extent".into(),
            ));
        }
        let file = open_retained_output(&output_dir(self.events_path())?, &reference.id)?;
        let bytes = read_complete_stdout_bytes(file, reference.bytes as usize)?;
        let actual = if input {
            format!("input:{agent}:{}", InputImage::digest(&bytes))
        } else {
            image_digest(agent, &bytes)
        };
        if ImageMime::detect(&bytes) != Some(image.mime) || actual != digest {
            return Err(Error::InvalidEventStream(
                "model image content changed".into(),
            ));
        }
        Ok(bytes)
    }
}

pub(super) fn require_image_input(
    resolved: &crate::provider::types::ResolvedProvider,
    builtin_adapter: bool,
) -> Result<()> {
    if resolved.capabilities.image_input_support(builtin_adapter)
        != crate::config::ImageInputSupport::Supported
    {
        return Err(Error::InvalidArgument(
            "The selected model cannot receive images. Switch to a model with image input or remove the attachments.".into(),
        ));
    }
    Ok(())
}

fn input_image_output(
    state: &super::record::State,
    agent: &str,
    image: &InputImage,
) -> Result<ModelImage> {
    let key = image.key(agent);
    let output = state
        .model_image_ids
        .get(&key)
        .filter(|id| state.outputs.owned_by(agent, id))
        .and_then(|id| state.model_images.get(id))
        .filter(|retained| {
            retained.image.mime == image.mime && retained.image.output.bytes == image.bytes as u64
        })
        .ok_or_else(|| Error::InvalidArgument("image is not saved for the recipient".into()))?;
    Ok(output.image.clone())
}

fn image_digest(agent: &str, bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(agent.as_bytes());
    hash.update([0]);
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

#[cfg(test)]
#[tokio::test]
async fn steering_and_next_turn_images_bind_to_their_respective_workspaces() {
    use super::{Activation, AgentConfig, Input, InputTiming, SessionOptions};
    use crate::config::ModelCapabilityDeclaration;

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    let next = workspace.join("next");
    std::fs::create_dir(&next).unwrap();
    let mut config = crate::config::test_config();
    config
        .providers
        .get_mut("test")
        .unwrap()
        .options
        .model_capabilities
        .entry("fixture".into())
        .or_default()
        .manual = Some(ModelCapabilityDeclaration {
        input_modalities: Some(vec!["text".into(), "image".into()]),
        ..Default::default()
    });
    let session = Session::open(SessionOptions::new(
        &workspace,
        workspace.join("data"),
        config,
    ))
    .await
    .unwrap();
    session.begin_test_turn("main");
    session
        .configure_agent(
            "switch",
            "main",
            AgentConfig {
                workspace: Some(next.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let image = session
        .save_input_image("main", bytes.get_ref())
        .await
        .unwrap()
        .with_source_dir("pics")
        .unwrap();
    for (id, timing, expected) in [
        ("steer", InputTiming::NextStep, &workspace),
        ("later", InputTiming::NextTurn, &next),
    ] {
        let mut input = Input::new(id, "main", "Look");
        input.activation = Activation::Enqueue;
        input.timing = timing;
        input.images.push(image.clone());
        session.send(input).unwrap();
        let saved = session.pending_inputs("main").unwrap().pop().unwrap().input;
        assert_eq!(saved.images[0].source_dir_in(expected), Some("pics"));
        assert_eq!(
            session
                .agent("main")
                .unwrap()
                .draft_image_source(&workspace, &saved.images[0]),
            None
        );
    }
}
