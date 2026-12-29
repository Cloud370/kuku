use std::fs::{File, Metadata};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::execution::OutputReference;
use crate::tool::builtin::run_command::output::{
    MAX_FRAME_BYTES, OutputLimits, OutputWriter, framed_bytes,
};
use crate::{Error, Result};

use super::super::{OutputReservation, OutputStream, Session};
use super::{NamedValue, NamedValueKind, output_dir, validate_name};

impl Session {
    /// Save a snapshot of a regular file as a named byte value for this agent.
    ///
    /// The host supplies an authorized, readable handle. The entire file is read from
    /// the beginning, regardless of its current position. Keep the file stable until
    /// this call returns. A read error or insufficient output quota leaves any prior
    /// binding intact. Pass the returned reference to [`Session::send_with_values`]
    /// to share the snapshot without sharing the file path.
    pub async fn save_named_file(
        &self,
        agent: &str,
        name: &str,
        file: File,
        replace: bool,
    ) -> Result<NamedValue> {
        validate_name(name)?;
        let _write = self.inner.value_writes.lock().await;
        let mut file = tokio::fs::File::from_std(file);
        let metadata = file.metadata().await?;
        if !metadata.is_file() {
            return Err(Error::InvalidArgument("expected a regular file".into()));
        }
        let material = Material::File(&mut file, &metadata);
        Box::pin(self.save_material(agent, name, NamedValueKind::Bytes, material, replace)).await
    }
}

pub(super) enum Material<'a> {
    Bytes(&'a [u8]),
    File(&'a mut tokio::fs::File, &'a Metadata),
}

impl Material<'_> {
    pub(super) fn len(&self) -> u64 {
        match self {
            Self::Bytes(bytes) => bytes.len() as u64,
            Self::File(_, metadata) => metadata.len(),
        }
    }

    // Only a possible retry needs a digest before reserving space. New files are
    // hashed while being written, and a retry works even when the quota is full.
    pub(super) async fn digest(&mut self) -> Result<String> {
        let mut digest = Sha256::new();
        self.transfer(None, Some(&mut digest)).await?;
        Ok(format!("{:x}", digest.finalize()))
    }

    pub(super) async fn capture(
        mut self,
        session: &Session,
        agent: &str,
        digest: Option<&mut Sha256>,
    ) -> Result<(OutputReservation, OutputReference)> {
        let bytes = self.len();
        let size = framed_bytes(bytes);
        let reservation = session.reserve_retained_output(agent, size..=size, None)?;
        let (mut writer, draft) = OutputWriter::create_staged(
            &output_dir(session.events_path())?,
            reservation.id(),
            OutputLimits {
                max_output_bytes: reservation.max_bytes(),
                max_preview_bytes: 0,
            },
        )
        .await?;
        if let Err(error) = self.transfer(Some(&mut writer), digest).await {
            writer.close().await;
            draft.discard()?;
            return Err(error);
        }
        let metadata = writer.finish(false).await?;
        if metadata.quota_truncated {
            return Err(Error::OutputQuotaExceeded {
                available: reservation.max_bytes(),
            });
        }
        if !metadata.complete || metadata.cleanup_incomplete || metadata.stored_bytes != bytes {
            return Err(std::io::Error::other("incomplete value capture").into());
        }
        draft.publish()?;
        let reference = OutputReference {
            id: reservation.id().into(),
            offset: 0,
            bytes,
        };
        Ok((reservation, reference))
    }

    async fn transfer(
        &mut self,
        mut writer: Option<&mut OutputWriter>,
        mut digest: Option<&mut Sha256>,
    ) -> Result<()> {
        let mut remaining = self.len();
        let mut buffer = Vec::new();
        if let Self::File(file, _) = self {
            file.rewind().await?;
            buffer.resize(MAX_FRAME_BYTES, 0);
        }
        while remaining > 0 {
            // The reservation includes a fixed overhead per frame. Short reads
            // must not turn one frame into several or silently lose the tail.
            let n = remaining.min(MAX_FRAME_BYTES as u64) as usize;
            let chunk = match self {
                Self::Bytes(bytes) => {
                    let start = bytes.len() - remaining as usize;
                    &bytes[start..start + n]
                }
                Self::File(file, _) => {
                    file.read_exact(&mut buffer[..n]).await?;
                    &buffer[..n]
                }
            };
            if let Some(hash) = &mut digest {
                hash.update(chunk);
            }
            if let Some(output) = &mut writer {
                output.write(OutputStream::Stdout, chunk).await?;
            }
            remaining -= n as u64;
        }
        if let Self::File(file, initial) = self {
            let extra = file.read(&mut buffer[..1]).await?;
            let current = file.metadata().await?;
            if extra != 0
                || current.len() != initial.len()
                || current.modified().ok() != initial.modified().ok()
            {
                return Err(Error::InvalidArgument("file changed during capture".into()));
            }
        }
        Ok(())
    }
}
