//! Read-only host projections. Selection changes can abort these operations.
//! Cancellation takes a separate, non-abortable path.

use crate::output::OUTPUT_PAGE_BYTES;
use kuku_client::{Client, Error, JobPage, JobSnapshot, OutputChunk, Target};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub(crate) agent: String,
    pub(crate) id: String,
}

impl Key {
    pub(crate) fn of(job: &JobSnapshot) -> Self {
        Self {
            agent: job.agent.clone(),
            id: job.id.clone(),
        }
    }
    pub(crate) fn matches(&self, job: &JobSnapshot) -> bool {
        self.agent == job.agent && self.id == job.id
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Range {
    Tail,
    /// Refresh retained length without replacing the page being read.
    Measure,
    Before(u64),
    From(u64),
}

#[derive(Debug)]
pub(crate) struct KnownOutput {
    pub(crate) id: String,
    pub(crate) bytes: u64,
    pub(crate) paused: bool,
}

#[derive(Debug)]
pub(crate) enum Request {
    List {
        current: bool,
        before: Option<u64>,
    },
    Preview {
        key: Key,
        console: bool,
        range: Range,
        known: Option<KnownOutput>,
    },
}

#[derive(Debug)]
pub(crate) struct Preview {
    pub(crate) job: JobSnapshot,
    pub(crate) output: Result<Option<OutputChunk>, Error>,
    pub(crate) unchanged: bool,
    pub(crate) range: Range,
}

pub(crate) enum Response {
    List(JobPage),
    Preview(Box<Preview>),
}

pub(crate) fn console(job: &JobSnapshot) -> Option<&str> {
    let id = job.result.as_ref()?.structured.as_ref()?["console_output_ref"]["id"].as_str()?;
    (Some(id) != job.output_id.as_deref()).then_some(id)
}

// A script's live console becomes the alternate output when a retained
// return value is published. A paused page and its offsets belong to that console.
pub(crate) fn selected_output<'a>(
    job: &'a JobSnapshot,
    alternate: bool,
    paused: Option<&str>,
) -> Option<&'a str> {
    if let Some(id) = console(job)
        && (alternate || paused == Some(id))
    {
        return Some(id);
    }
    job.output_id.as_deref()
}

impl Request {
    pub(crate) async fn read(self, client: &Client, mut target: Target) -> Result<Response, Error> {
        match self {
            Self::List { current, before } => {
                let owner = current.then_some(target.agent.as_str());
                let page = client
                    .jobs(&target.workspace, &target.session_id, owner, before)
                    .await?;
                if current && page.jobs.iter().any(|j| j.agent != target.agent) {
                    return Err(Error::Protocol("unexpected Job owner".into()));
                }
                Ok(Response::List(page))
            }
            Self::Preview {
                key,
                console: alternate,
                range,
                known,
            } => {
                target.agent.clone_from(&key.agent);
                let job = client.job(&target, &key.id).await?;
                if !key.matches(&job) {
                    return Err(Error::Protocol("unexpected Job identity".into()));
                }
                let paused = known
                    .as_ref()
                    .filter(|page| page.paused)
                    .map(|page| page.id.as_str());
                let output_id = selected_output(&job, alternate, paused);
                let known = known.filter(|page| {
                    matches!(range, Range::Tail) && Some(page.id.as_str()) == output_id
                });
                let unchanged = known.as_ref().is_some_and(|page| {
                    job.output_bytes == Some(page.bytes) && job.finished_at.is_none()
                });
                let range = if known.is_some_and(|page| page.paused) {
                    Range::Measure
                } else {
                    range
                };
                let output = match output_id {
                    Some(id) if !unchanged => {
                        read_page(client, &target, id, range, job.output_bytes)
                            .await
                            .map(Some)
                    }
                    _ => Ok(None),
                };
                Ok(Response::Preview(Box::new(Preview {
                    job,
                    output,
                    unchanged,
                    range,
                })))
            }
        }
    }
}

async fn read_page(
    client: &Client,
    target: &Target,
    id: &str,
    range: Range,
    bytes: Option<u64>,
) -> Result<OutputChunk, Error> {
    let page = OUTPUT_PAGE_BYTES as u64;
    let (offset, limit) = match range {
        Range::Tail => (bytes.unwrap_or_default().saturating_sub(page), page),
        // Terminal snapshots have no live byte count. The smallest permitted
        // read returns the retained size even for an empty output.
        Range::Measure => (0, 1),
        Range::Before(end) => (end.saturating_sub(page), end.min(page)),
        Range::From(start) => (start, page),
    };
    let mut chunk = client.output(target, id, offset, limit as usize).await?;
    if matches!(range, Range::Tail)
        && chunk.has_more
        && chunk.total_bytes.saturating_sub(page) > offset
    {
        chunk = client
            .output(target, id, chunk.total_bytes - page, OUTPUT_PAGE_BYTES)
            .await?;
    }
    if chunk.output_id != id {
        return Err(Error::Protocol("unexpected output identity".into()));
    }
    Ok(chunk)
}
