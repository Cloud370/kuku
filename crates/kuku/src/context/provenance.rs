/// A file path and its content hash for provenance tracking.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileSource {
    pub path: String,
    pub hash: String,
}
