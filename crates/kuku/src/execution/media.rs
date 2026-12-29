use std::io::Cursor;
use std::path::{Component, Path};

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::OutputReference;

/// Maximum size of one encoded PNG or JPEG.
pub const MAX_MODEL_IMAGE_BYTES: usize = 1024 * 1024;
/// Maximum number of user images in one input.
pub const MAX_INPUT_IMAGES: usize = 4;

/// Identity of a user image saved in the recipient's Session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputImage {
    pub(crate) mime: ImageMime,
    pub(crate) digest: String,
    pub(crate) bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) marker: Option<ImageMarker>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_source_dir"
    )]
    pub(crate) source_dir: Option<String>,
    // The Session binds this after checking the caller's idempotency key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_workspace_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) transparency: Option<bool>,
}

/// Exact byte position and text of an image marker in its input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageMarker {
    /// Byte offset in the original UTF-8 input.
    pub offset: usize,
    /// Nonempty, single-line display label.
    pub label: String,
}

impl ImageMarker {
    /// Return the marker's range if it matches the supplied input.
    pub fn range_in(&self, text: &str) -> Option<std::ops::Range<usize>> {
        let range = self.offset..self.offset.checked_add(self.label.len())?;
        (!self.label.is_empty()
            && !self.label.contains(['\n', '\r'])
            && text.get(range.clone()) == Some(&self.label))
        .then_some(range)
    }

    /// Validate nonoverlapping positions and distinct labels within one input.
    pub fn validate_all<'a>(
        text: &str,
        markers: impl IntoIterator<Item = &'a Self>,
    ) -> crate::Result<()> {
        let mut ranges = Vec::new();
        let mut labels = std::collections::HashSet::new();
        for marker in markers {
            let range = marker.range_in(text).ok_or_else(|| {
                crate::Error::InvalidArgument(
                    "image marker must match the input at its byte offset".into(),
                )
            })?;
            if !labels.insert(&marker.label)
                || ranges.iter().any(|other: &std::ops::Range<usize>| {
                    range.start < other.end && other.start < range.end
                })
            {
                return Err(crate::Error::InvalidArgument(
                    "image markers must be distinct".into(),
                ));
            }
            ranges.push(range);
        }
        Ok(())
    }
}

impl InputImage {
    /// Identify a bounded, encoded PNG or JPEG before saving it with the Session.
    pub fn from_bytes(bytes: &[u8]) -> crate::Result<Self> {
        let mime = ImageMime::detect(bytes)
            .filter(|_| bytes.len() <= MAX_MODEL_IMAGE_BYTES)
            .ok_or_else(|| {
                crate::Error::InvalidArgument("image must be PNG or JPEG and at most 1 MiB".into())
            })?;
        let transparency = validate_image(bytes, mime)?;
        Ok(Self {
            mime,
            digest: Self::digest(bytes),
            bytes: bytes.len(),
            marker: None,
            source_dir: None,
            source_workspace_hash: None,
            transparency: Some(transparency),
        })
    }

    /// Media type of the encoded image.
    pub fn media_type(&self) -> &'static str {
        self.mime.as_str()
    }

    /// Number of encoded bytes before base64 wrapping.
    pub fn byte_len(&self) -> usize {
        self.bytes
    }

    /// Associate the stored image with a marker in its input.
    pub fn with_marker(mut self, marker: ImageMarker) -> Self {
        self.marker = Some(marker);
        self
    }

    /// Return the optional marker carried by this input image.
    pub fn marker(&self) -> Option<&ImageMarker> {
        self.marker.as_ref()
    }

    /// Record the workspace-relative directory for project instruction lookup.
    /// Use slash-separated names. Omit the filename and leave root images untagged.
    /// The image itself is always read from the Session's retained bytes.
    pub fn with_source_dir(mut self, directory: impl Into<String>) -> crate::Result<Self> {
        let directory = directory.into();
        validate_source_dir(&directory)?;
        self.source_dir = Some(directory);
        self.source_workspace_hash = None;
        Ok(self)
    }

    /// Workspace-relative source directory supplied by the host, if known.
    pub fn source_dir(&self) -> Option<&str> {
        self.source_dir.as_deref()
    }

    // Keep lookup metadata on the input event, out of model messages and summaries.
    pub(crate) fn for_model(&self) -> Self {
        Self {
            mime: self.mime,
            digest: self.digest.clone(),
            bytes: self.bytes,
            marker: self.marker.clone(),
            source_dir: None,
            source_workspace_hash: None,
            transparency: self.transparency,
        }
    }

    /// Whether the validated image contains visibly transparent pixels.
    pub fn is_transparent(&self) -> bool {
        self.transparency.unwrap_or(false)
    }

    pub(crate) fn digest(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    pub(crate) fn key(&self, agent: &str) -> String {
        format!("input:{agent}:{}", self.digest)
    }
}

fn validate_source_dir(directory: &str) -> crate::Result<()> {
    // Components alone collapse repeated separators and interior dots.
    if directory.len() > 4096
        || directory.contains(['\\', ':'])
        || directory.chars().any(char::is_control)
        || !Path::new(directory).components().eq(directory
            .split('/')
            .map(|name| Component::Normal(name.as_ref())))
    {
        return Err(crate::Error::InvalidArgument(
            "image source_dir must be a normalized workspace-relative directory of at most 4096 bytes".into(),
        ));
    }
    Ok(())
}

fn deserialize_source_dir<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let directory = Option::<String>::deserialize(deserializer)?;
    if let Some(directory) = &directory {
        validate_source_dir(directory).map_err(serde::de::Error::custom)?;
    }
    Ok(directory)
}

pub(crate) fn validate_image(bytes: &[u8], mime: ImageMime) -> crate::Result<bool> {
    let (pixels, _) = decode_image(bytes, mime)?;
    Ok(has_transparency(&pixels))
}

pub(crate) fn decode_image(
    bytes: &[u8],
    mime: ImageMime,
) -> crate::Result<(DynamicImage, image::metadata::Orientation)> {
    let invalid = |error: image::ImageError| {
        crate::Error::InvalidArgument(format!("cannot decode image: {error}"))
    };
    let format = match mime {
        ImageMime::Png => ImageFormat::Png,
        ImageMime::Jpeg => ImageFormat::Jpeg,
    };
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(invalid)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > 32 * 1024 * 1024 {
        return Err(crate::Error::InvalidArgument(
            "image exceeds the pixel limit".into(),
        ));
    }
    // Only a re-encoded preview loses its original orientation metadata.
    let orientation = if bytes.len() > MAX_MODEL_IMAGE_BYTES {
        decoder.orientation().map_err(invalid)?
    } else {
        image::metadata::Orientation::NoTransforms
    };
    Ok((
        DynamicImage::from_decoder(decoder).map_err(invalid)?,
        orientation,
    ))
}

pub(crate) fn has_transparency(decoded: &DynamicImage) -> bool {
    match decoded {
        DynamicImage::ImageLumaA8(image) => image.pixels().any(|pixel| pixel[1] != u8::MAX),
        DynamicImage::ImageLumaA16(image) => image.pixels().any(|pixel| pixel[1] != u16::MAX),
        DynamicImage::ImageRgba8(image) => image.pixels().any(|pixel| pixel[3] != u8::MAX),
        DynamicImage::ImageRgba16(image) => image.pixels().any(|pixel| pixel[3] != u16::MAX),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ImageMime {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
}

impl ImageMime {
    pub(crate) fn detect(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(b"\xff\xd8\xff") {
            Some(Self::Jpeg)
        } else {
            None
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ModelImage {
    pub(crate) mime: ImageMime,
    pub(crate) output: OutputReference,
}

impl ModelImage {
    pub(crate) fn from_tool_result(value: &serde_json::Value) -> Option<Self> {
        if value.get("kind")?.as_str()? != "image_view" {
            return None;
        }
        serde_json::from_value(value.get("image")?.clone()).ok()
    }

    pub(crate) fn model_facts(&self) -> serde_json::Value {
        serde_json::json!({"kind": "image_view", "image": self})
    }
}

#[cfg(test)]
mod tests {
    use super::InputImage;
    use serde_json::json;

    #[test]
    fn image_source_directories_are_validated_on_creation_and_replay() {
        let mut record = json!({"mime":"image/png", "digest":"fixture", "bytes":1});
        let image: InputImage = serde_json::from_value(record.clone()).unwrap();
        assert_eq!(image.source_dir(), None);
        assert_eq!(serde_json::to_value(&image).unwrap(), record);
        let limit = "图".repeat(1365) + "s";
        for directory in ["pics", "设计/screens", &limit] {
            let tagged = image.clone().with_source_dir(directory).unwrap();
            assert_eq!(tagged.key("main"), image.key("main"));
            assert_eq!(tagged.source_dir(), Some(directory));
            let saved = serde_json::to_value(&tagged).unwrap();
            assert_eq!(serde_json::from_value::<InputImage>(saved).unwrap(), tagged);
        }
        for directory in [
            "",
            ".",
            "./pics",
            "../pics",
            "pics/..",
            "pics/./sub",
            "pics//sub",
            "pics/",
            "/private",
            "C:/private",
            r"C:\private",
            r"\\host\share",
            r"pics\sub",
            "pics\nsub",
            "pics\0sub",
            "pics\u{85}sub",
            &(limit + "s"),
        ] {
            assert!(
                image.clone().with_source_dir(directory).is_err(),
                "{directory:?}"
            );
            record["source_dir"] = json!(directory);
            assert!(
                serde_json::from_value::<InputImage>(record.clone()).is_err(),
                "{directory:?}"
            );
        }
    }
}
