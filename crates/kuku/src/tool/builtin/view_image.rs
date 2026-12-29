use std::io::{Cursor, Read};
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat};
use serde::Serialize;
use serde_json::{Value, json};

use crate::execution::{
    ImageMime, MAX_MODEL_IMAGE_BYTES, ModelImage, decode_image, has_transparency,
};
use crate::tool::{ToolDefinition, ToolResultEnvelope};

use super::common::{
    FileCancellation, IoLimit, LimitedReader, StableFile, ensure_active, file_read_error,
    required_path, resolve_path,
};

const MAX_SOURCE_BYTES: u64 = 32 * 1024 * 1024;
const PREVIEW_EDGE: u32 = 2048;

pub(crate) fn view_image_definition() -> ToolDefinition {
    ToolDefinition {
        name: "view_image".into(),
        description: "Inspect a workspace PNG or JPEG. Large images are previewed automatically."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {"path": {"type": "string", "description": "Image path in the workspace."}},
            "required": ["path"],
            "additionalProperties": false,
        }),
        read_only: true,
        risk: "read".into(),
    }
}

pub(crate) fn read_image(
    args: &Value,
    workspace: &Path,
    cancelled: &FileCancellation<'_>,
) -> Result<ImageView, ToolResultEnvelope> {
    let path = required_path("view_image", args)?;
    let resolved = super::common::FileScope::Prepared(workspace).resolve(path, resolve_path)?;
    let mut file = StableFile::open(&resolved.path, cancelled)
        .map_err(|error| file_read_error(&resolved.path, error))?;
    let limit = IoLimit("image source exceeds 32 MiB");
    let mut bytes_left = MAX_SOURCE_BYTES;
    file.check_size(bytes_left, limit)
        .map_err(|error| file_read_error(&resolved.path, error))?;
    let mut bytes = Vec::with_capacity(file.size_bytes() as usize);
    LimitedReader::new(&mut file, &mut bytes_left, limit)
        .read_to_end(&mut bytes)
        .and_then(|_| file.verify(&resolved.path))
        .map_err(|error| file_read_error(&resolved.path, error))?;
    let mime = ImageMime::detect(&bytes).ok_or_else(|| {
        ToolResultEnvelope::error("unsupported image", "view_image accepts PNG and JPEG files")
    })?;
    let (mut pixels, orientation) = decode_image(&bytes, mime)
        .map_err(|error| ToolResultEnvelope::error("invalid image", error.to_string()))?;
    let source = ImageInfo::new(&pixels, mime, bytes.len());
    if bytes.len() <= MAX_MODEL_IMAGE_BYTES {
        return Ok(ImageView {
            canonical_path: resolved.path,
            bytes,
            source,
            view: source,
        });
    }
    drop(bytes);
    let check = || ensure_active(cancelled).map_err(|error| file_read_error(&resolved.path, error));
    check()?;
    // Reduce first so rotation cannot duplicate a full-size RGBA16 image.
    if pixels.width().max(pixels.height()) > PREVIEW_EDGE {
        pixels = pixels.thumbnail(PREVIEW_EDGE, PREVIEW_EDGE);
    }
    check()?;
    pixels.apply_orientation(orientation);
    let mime = if has_transparency(&pixels) {
        ImageMime::Png
    } else {
        ImageMime::Jpeg
    };
    loop {
        check()?;
        let mut bytes = Vec::new();
        match mime {
            ImageMime::Png => pixels.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png),
            ImageMime::Jpeg => JpegEncoder::new_with_quality(&mut bytes, 85).encode_image(&pixels),
        }
        .map_err(|error| ToolResultEnvelope::error("image preview failed", error.to_string()))?;
        if bytes.len() <= MAX_MODEL_IMAGE_BYTES {
            check()?;
            let view = ImageInfo::new(&pixels, mime, bytes.len());
            return Ok(ImageView {
                canonical_path: resolved.path,
                bytes,
                source,
                view,
            });
        }
        let edge = (pixels.width().max(pixels.height()) * 3 / 4).max(1);
        pixels = pixels.thumbnail(edge, edge);
    }
}

#[derive(Clone, Copy, Serialize)]
struct ImageInfo {
    width: u32,
    height: u32,
    mime: ImageMime,
    bytes: usize,
}

impl ImageInfo {
    fn new(pixels: &DynamicImage, mime: ImageMime, bytes: usize) -> Self {
        Self {
            width: pixels.width(),
            height: pixels.height(),
            mime,
            bytes,
        }
    }
}

/// Only the verified original or its bounded preview can enter retained storage.
pub(crate) struct ImageView {
    canonical_path: std::path::PathBuf,
    bytes: Vec<u8>,
    source: ImageInfo,
    view: ImageInfo,
}

impl ImageView {
    pub(crate) fn encoded(&self) -> (ImageMime, &[u8]) {
        (self.view.mime, &self.bytes)
    }

    pub(crate) fn result(&self, path: &str, image: ModelImage) -> ToolResultEnvelope {
        let preview = self.source.bytes > MAX_MODEL_IMAGE_BYTES;
        let mut summary = format!(
            "Image {path} ({}x{}, {} bytes, {})",
            self.source.width,
            self.source.height,
            self.source.bytes,
            self.source.mime.as_str()
        );
        if preview {
            summary.push_str(&format!(
                ", preview {}x{} ({} bytes, {})",
                self.view.width,
                self.view.height,
                self.view.bytes,
                self.view.mime.as_str()
            ));
        }
        let text = format!("{summary}. If no image is attached, use a smaller copy.");
        let mut facts = image.model_facts();
        facts["canonical_path"] = json!(self.canonical_path.to_str());
        facts["preview"] = json!(preview);
        facts["source"] = json!(self.source);
        facts["view"] = json!(self.view);
        ToolResultEnvelope::ok(summary, text, facts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImageView, ImageEncoder};

    #[test]
    fn original_boundary_preserves_jpeg_metadata_and_preview_applies_rotation() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path().canonicalize().unwrap();
        let path = workspace.join("oriented.jpg");
        let mut jpeg = Vec::new();
        let mut encoder = JpegEncoder::new(&mut jpeg);
        // Little-endian EXIF directory with orientation 6 (rotate 90 degrees).
        encoder
            .set_exif_metadata(
                b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec(),
            )
            .unwrap();
        encoder
            .encode_image(&DynamicImage::new_rgb8(17, 9))
            .unwrap();
        jpeg.resize(MAX_MODEL_IMAGE_BYTES, 0);
        let args = json!({"path":"oriented.jpg"});
        std::fs::write(&path, &jpeg).unwrap();
        let original = read_image(&args, &workspace, &|| false).unwrap();
        assert!(original.bytes == jpeg);

        jpeg.push(0);
        std::fs::write(&path, &jpeg).unwrap();
        let preview = read_image(&args, &workspace, &|| false).unwrap();
        assert_eq!(preview.view.mime, ImageMime::Jpeg);
        assert_eq!((preview.source.width, preview.source.height), (17, 9));
        assert_eq!(
            image::load_from_memory(&preview.bytes)
                .unwrap()
                .dimensions(),
            (9, 17)
        );
        assert!(preview.bytes.len() <= MAX_MODEL_IMAGE_BYTES);
    }

    #[test]
    fn wide_image_fits_the_encoder_without_losing_the_short_dimension() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path().canonicalize().unwrap();
        let mut png = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(100_000, 2)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let mut bytes = png.into_inner();
        bytes.resize(MAX_MODEL_IMAGE_BYTES + 1, 0);
        std::fs::write(workspace.join("wide.png"), bytes).unwrap();
        let view = read_image(&json!({"path":"wide.png"}), &workspace, &|| false).unwrap();
        assert_eq!((view.view.width, view.view.height), (PREVIEW_EDGE, 1));
    }
}
