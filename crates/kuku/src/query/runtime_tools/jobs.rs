use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::session::runtime::JobControl;
use crate::tool::{ToolDefinition, ToolResultEnvelope};
use crate::{Error, Result, Session};

fn job_schema() -> Value {
    json!({"type":"object","properties":{"job_id":{"type":"string","minLength":1}},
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
    feedback: bool,
) -> ToolResultEnvelope {
    let result = async {
        let id = super::required(&args, "job_id")?;
        if feedback {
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
                input = session.wait_for_step_input(&owner, &skills, crate::session::runtime::StepWait::ExplicitJob(id)) => {
                    let (source, job) = input?;
                    let observed = session.job(&owner, id)?;
                    return Ok(wait_yielded(serde_json::json!({"job_id":id,"status":observed.status,"elapsed_ms":observed.elapsed_ms}),
                        source, job));
                }
            },
        };
        let mut job = observation.snapshot;
        let missing = || Error::InvalidEventStream(format!("Job '{id}' has no completion receipt"));
        let model_content = observation.model_content.ok_or_else(missing)?;
        let result = job.result.as_mut().ok_or_else(missing)?;
        let truncated = result.truncated;
        // This control consumes the automatic delivery. Keep its attachments,
        // without copying the returned value or the script's action history.
        let mut retained = json!({});
        let mut outputs = Vec::new();
        for (key, reference) in result.output_references() {
            retained[key] = json!(reference);
            outputs.push(reference);
        }
        result.structured = (!outputs.is_empty()).then_some(retained);
        let model_content = crate::context::replay::input_model_text(&model_content, &outputs);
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

fn wait_snapshot(target: Value) -> ToolResultEnvelope {
    let facts = json!({"kind":"wait_snapshot","target":target});
    ToolResultEnvelope::ok(
        "Current status for the user's follow-up",
        format!(
            "The user is waiting for a reply. Answer with the facts available now. If further work depends on completion, you can wait after replying.\n{facts}"
        ),
        facts,
    )
}

fn wait_yielded(
    target: Value,
    source: crate::InputSource,
    completed_job: Option<String>,
) -> ToolResultEnvelope {
    let facts = json!({"kind":"wait_yielded","target":target,"incoming_source":source,"incoming_job":completed_job});
    ToolResultEnvelope::ok("Wait ended for incoming input", facts.to_string(), facts)
}
