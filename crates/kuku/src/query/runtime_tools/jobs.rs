use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::context::replay::{escaped, input_model_text};
use crate::query::batch::JobControls;
use crate::session::runtime::{JobControl, StepWait};
use crate::tool::{ToolDefinition, ToolResultEnvelope};
use crate::{Error, Result, Session};

fn job_schema() -> Value {
    json!({"type":"object","properties":{"job_id":{"type":"string","minLength":1,"description":"Copy id from list_jobs."}},
           "required":["job_id"],"additionalProperties":false})
}

pub(super) fn list_definition() -> ToolDefinition {
    let mut tool = super::definition(
        "list_jobs",
        "List your Session Jobs, newest first. Returns id, tool, status, summary and output_id. For an older page pass the returned next_before.",
        json!({"type":"object","properties":{"before":{"type":"integer","minimum":1},"limit":{"type":"integer","minimum":1,"maximum":25,"default":25}},"additionalProperties":false}),
    );
    tool.read_only = true;
    tool
}

pub(super) fn wait_definition() -> ToolDefinition {
    let mut tool = super::definition(
        "wait_job",
        "Wait for a Session Job by job_id only. For delegate requests, reply in plain text without tools. The Session delivers completion automatically. For a progress question, answer from current status and elapsed time. New messages or another Job outcome can end this wait early. A terminal result includes its status and bounded completion receipt.",
        job_schema(),
    );
    tool.read_only = true;
    tool
}

pub(super) fn cancel_definition() -> ToolDefinition {
    super::definition(
        "cancel_job",
        "Stop a specific Session Job by job_id and wait for cleanup. Returns the final status and a bounded completion receipt with retained output references when available.",
        job_schema(),
    )
}

pub(super) fn list(session: &Session, agent: &str, args: &Value) -> Result<ToolResultEnvelope> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Page {
        before: Option<std::num::NonZeroU64>,
        limit: Option<usize>,
    }
    let page = <Page as serde::Deserialize>::deserialize(args)
        .map_err(|error| Error::InvalidArgument(format!("list_jobs: {error}")))?;
    let limit = page.limit.unwrap_or(25);
    if !(1..=25).contains(&limit) {
        return Err(Error::InvalidArgument(
            "list_jobs limit must be 1-25".into(),
        ));
    }
    let mut jobs =
        session.jobs_before(agent, page.before.map(std::num::NonZeroU64::get), limit + 1)?;
    let has_more = jobs.len() > limit;
    jobs.truncate(limit);
    let next_before = jobs.last().filter(|_| has_more).map(|job| job.started_at);
    let value = json!({"jobs":jobs, "has_more":has_more, "next_before":next_before});
    Ok(ToolResultEnvelope::ok(
        "Session Jobs",
        value.to_string(),
        value,
    ))
}

pub(in crate::query) async fn control(
    session: Session,
    owner: String,
    args: Value,
    cancel: Arc<Notify>,
    control: JobControl,
    skills: Vec<String>,
    batch: JobControls,
) -> ToolResultEnvelope {
    let result = async {
        let id = super::required(&args, "job_id")?;
        if matches!(control, JobControl::Wait) && batch.snapshot_waits {
            let job = session.job(&owner, id)?;
            if job.status == crate::JobStatus::Running {
                return Ok(wait_snapshot(json!({"job_id":id,"status":job.status,"elapsed_ms":job.elapsed_ms,"output_bytes":job.output_bytes})));
            }
        }
        let observation = match control {
            JobControl::Cancel => session.cancel_job_observation(&owner, id, crate::StopSource::Agent).await?,
            JobControl::Wait => tokio::select! {
                biased;
                _ = cancel.notified() => return Ok(ToolResultEnvelope::cancelled("Job wait cancelled")),
                result = session.wait_job_observation(&owner, id) => result?,
                input = wait_input(&session, &owner, &skills, id, &batch) => {
                    let source = input?;
                    let observed = session.job(&owner, id)?;
                    return Ok(wait_yielded(serde_json::json!({"job_id":id,"status":observed.status,"elapsed_ms":observed.elapsed_ms}),
                        source));
                }
            },
        };
        let mut job = observation.snapshot;
        let missing = || Error::InvalidEventStream(format!("Job '{id}' has no completion receipt"));
        let delivery = observation.delivery.ok_or_else(missing)?;
        let result = job.result.as_mut().ok_or_else(missing)?;
        // A sibling can miss this delivery if the worker commits our receipt
        // first. Keep just its ID for this batch, never a previously read result.
        if session.input_status(&owner, &delivery.command_id)? == crate::InputStatus::Queued {
            batch.completed.send_replace(Some(job.id.clone()));
        }
        let truncated = result.truncated;
        // This control consumes the automatic delivery. Keep its attachments,
        // without copying the returned value or the script's action history.
        let mut retained = serde_json::Map::new();
        let mut outputs = Vec::new();
        for (key, reference) in result.output_references() {
            retained.insert(key.to_owned(), json!(reference));
            outputs.push(reference);
        }
        if job.tool == "run_js" && let Some(dirs) = result.take_instruction_dirs() {
            retained.insert("instruction_dirs".into(), json!(dirs));
        }
        result.structured = (!retained.is_empty()).then(|| retained.into());
        let text = escaped(&delivery.text);
        let model_content = input_model_text(&text, &outputs);
        job.command = None;
        let mut value = serde_json::to_value(&job)?;
        value["kind"] = json!(control.result_kind());
        let mut envelope = ToolResultEnvelope::ok(job.summary, model_content, value);
        envelope.truncated = truncated;
        Ok(envelope)
    }.await;
    result.unwrap_or_else(|err: Error| {
        ToolResultEnvelope::error("Job operation failed", err.to_string())
    })
}

async fn wait_input(
    session: &Session,
    owner: &str,
    skills: &[String],
    id: &str,
    batch: &JobControls,
) -> Result<crate::InputSource> {
    let mut completed = batch.completed.subscribe();
    tokio::select! {
        biased;
        input = session.wait_for_step_input(owner, skills, StepWait::ExplicitJob(id)) => input,
        other = completed.wait_for(|job| job.as_deref().is_some_and(|other| other != id)) => {
            let job = other.expect("the batch owns the sender");
            Ok(crate::InputSource::Job(job.as_ref().expect("other Job completed").clone()))
        }
    }
}

fn wait_snapshot(target: Value) -> ToolResultEnvelope {
    let facts = json!({"kind":"wait_snapshot","target":target});
    ToolResultEnvelope::ok("Current Job status", facts.to_string(), facts)
}

fn wait_yielded(target: Value, source: crate::InputSource) -> ToolResultEnvelope {
    let facts = json!({"kind":"wait_yielded","target":target,"incoming_source":source});
    ToolResultEnvelope::ok("Wait ended for incoming input", facts.to_string(), facts)
}
