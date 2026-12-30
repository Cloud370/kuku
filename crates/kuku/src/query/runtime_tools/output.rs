use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

use crate::query::adapters::View;
use crate::session::runtime::{OutputSelector, ScriptOutputPin, ToolIoObserver};
use crate::tool::builtin::run_command::output::search::{
    DEFAULT_MATCHES, MAX_LITERAL_BYTES, MAX_MATCHES, OutputSearch,
};
use crate::tool::builtin::run_command::output::validate_output_id;
use crate::tool::run_js::ScriptExecution;
use crate::tool::{ToolDefinition, ToolResultEnvelope};
use crate::{Error, MAX_VALUE_NAME_BYTES, OutputRead, OutputStream, Result, Session};

const DEFAULT_READ_BYTES: usize = 8 * 1024;
const MAX_READ_BYTES: usize = 32 * 1024;
const MAX_READ_RESULT_BYTES: usize = 64 * 1024;
const MAX_SEARCH_RESULT_BYTES: usize = 16 * 1024;
const DEFAULT_LOCAL_READ_BYTES: usize = 65_536;
const MAX_LOCAL_READ_BYTES: usize = 80_000;
const DEFAULT_LOCAL_RESULT_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy)]
struct PageBounds {
    default: usize,
    scan: usize,
    result: usize,
}

const MODEL_BOUNDS: PageBounds = PageBounds {
    default: DEFAULT_READ_BYTES,
    scan: MAX_READ_BYTES,
    result: MAX_READ_RESULT_BYTES,
};

const LOCAL_BOUNDS: PageBounds = PageBounds {
    default: DEFAULT_LOCAL_READ_BYTES,
    scan: MAX_LOCAL_READ_BYTES,
    result: DEFAULT_LOCAL_RESULT_BYTES,
};

pub(super) fn definition() -> ToolDefinition {
    definition_with_bounds(MODEL_BOUNDS)
}

pub(crate) fn definition_local() -> ToolDefinition {
    definition_with_bounds(LOCAL_BOUNDS)
}

fn definition_with_bounds(bounds: PageBounds) -> ToolDefinition {
    ToolDefinition {
        name: "read_output".into(),
        description: "Read a byte range of saved output by ID or name. Use next_offset to continue. Pages can split UTF-8 characters. For exact bytes use each segment's raw_bytes when present, otherwise encode its text as UTF-8. A running command can add more output later.".into(),
        input_schema: json!({
            "type":"object",
            "properties":{
                "id":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9_-]+$"},
                "name":{"type":"string","minLength":1,"maxLength":MAX_VALUE_NAME_BYTES,"pattern":"^[A-Za-z][A-Za-z0-9_-]*$"},
                "offset":{"type":"integer","minimum":0,"description":"Starting byte offset. Defaults to 0."},
                "limit":{"type":"integer","minimum":1,"default":bounds.default,"description":format!("Bytes to read. At most {} per call.", bounds.scan)}
            },
            "oneOf":[{"required":["id"]},{"required":["name"]}],
            "additionalProperties":false
        }),
        read_only: true,
        risk: "read".into(),
    }
}

fn page_bounds(view: View) -> PageBounds {
    match view {
        View::Model => MODEL_BOUNDS,
        View::Script { inline_bytes } => PageBounds {
            result: inline_bytes,
            ..LOCAL_BOUNDS
        },
    }
}

#[derive(Clone)]
pub(in crate::query) enum Reader {
    Model {
        observer: Option<Arc<ToolIoObserver>>,
        stop: tokio::sync::watch::Receiver<Option<crate::StopSource>>,
    },
    Script(Arc<ScriptExecution>),
}

impl Reader {
    async fn cancelled(&mut self) {
        match self {
            Self::Model { stop, .. } => {
                let _ = stop.wait_for(Option::is_some).await;
            }
            Self::Script(execution) => execution.cancelled().await,
        }
    }

    fn is_cancelled(&self) -> bool {
        match self {
            Self::Model { stop, .. } => stop.borrow().is_some(),
            Self::Script(execution) => execution.is_cancelled(),
        }
    }
}

pub(in crate::query) async fn execute_tool(
    session: Session,
    agent: &str,
    name: &str,
    args: Value,
    reader: Reader,
) -> Result<ToolResultEnvelope> {
    let limits = &session.inner.options.limits;
    let timeout = Duration::from_millis(limits.workspace_io.output_timeout_ms.get());
    let view = match &reader {
        Reader::Model { .. } => View::Model,
        Reader::Script(_) => View::Script {
            inline_bytes: limits.workspace_script.host_bytes / 2,
        },
    };
    // A live command can hold a host permit for its entire lifetime.
    // Its retained output must remain readable while those permits are occupied.
    let permits = session.workspace_execution_host().output_reads();
    let agent = agent.to_owned();
    let search = name == "search_output";
    run_lookup(reader, permits, timeout, move |cancelled| {
        if search {
            let limit = match view {
                View::Model => MAX_SEARCH_RESULT_BYTES,
                View::Script { inline_bytes } => inline_bytes,
            };
            execute_search(&session, &agent, &args, limit, cancelled)
        } else {
            execute_with_bounds(&session, &agent, &args, page_bounds(view), cancelled)
        }
    })
    .await
}

async fn run_lookup(
    mut reader: Reader,
    permits: Arc<tokio::sync::Semaphore>,
    timeout: Duration,
    lookup: impl FnOnce(&dyn Fn() -> bool) -> Result<ToolResultEnvelope> + Send + 'static,
) -> Result<ToolResultEnvelope> {
    let observer = match &mut reader {
        Reader::Model { observer, .. } => observer.take(),
        Reader::Script(_) => None,
    };
    let deadline = tokio::time::Instant::now() + timeout;
    let check = reader.clone();
    let stop = async {
        tokio::select! {
            biased;
            _ = reader.cancelled() => ToolResultEnvelope::cancelled("output lookup cancelled"),
            _ = tokio::time::sleep_until(deadline) => lookup_timeout(),
        }
    };
    tokio::pin!(stop);
    let permit = tokio::select! {
        biased;
        result = &mut stop => return Ok(result),
        permit = ToolIoObserver::acquire(observer.as_deref(), permits) =>
            permit.ok_or_else(|| Error::InvalidArgument("output lookup capacity closed".into()))?,
    };
    let mut worker = ToolIoObserver::spawn(observer.clone(), permit, move |observer| {
        if tokio::time::Instant::now() >= deadline {
            return Ok(lookup_timeout());
        }
        if let Some(observer) = observer {
            observer.executing();
        }
        if check.is_cancelled() {
            return Ok(ToolResultEnvelope::cancelled("output lookup cancelled"));
        }
        let result = lookup(&|| check.is_cancelled() || tokio::time::Instant::now() >= deadline);
        if tokio::time::Instant::now() >= deadline {
            return Ok(lookup_timeout());
        }
        result
    });
    let result = tokio::select! {
        biased;
        result = stop => {
            // Abort queued reads. A running read has no effects to settle and
            // keeps its own permit until the blocking closure actually exits.
            worker.abort();
            Ok(result)
        }
        result = &mut worker => result.unwrap_or_else(|error| Err(Error::InvalidEventStream(error.to_string()))),
    };
    if let Some(observer) = observer {
        observer.finish();
    }
    result
}

fn lookup_timeout() -> ToolResultEnvelope {
    ToolResultEnvelope::error(
        "retained output lookup timed out",
        "No output page was returned before the read deadline.",
    )
}

fn execute_search(
    session: &Session,
    agent: &str,
    args: &Value,
    max_json_result_bytes: usize,
    cancelled: impl Fn() -> bool,
) -> Result<ToolResultEnvelope> {
    let (selector, mut request) = search_request(args)?;
    request.limit = request
        .limit
        .min((max_json_result_bytes.saturating_sub(512) / 96).max(1));
    let page = match session.search_selected_output(agent, selector, request, cancelled) {
        Ok(page) => page,
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::Interrupted => {
            return Ok(ToolResultEnvelope::cancelled("output search cancelled"));
        }
        Err(error) => return Err(error),
    };
    let summary = format!("searched retained output {}", page.output_id);
    let value = serde_json::to_value(&page)?;
    let content = serde_json::to_string(&value)?;
    if content.len() > max_json_result_bytes {
        return Err(Error::InvalidArgument(
            "search_output page exceeds the JSON result bound".into(),
        ));
    }
    Ok(ToolResultEnvelope::ok(summary, content, value))
}

fn execute_with_bounds(
    session: &Session,
    agent: &str,
    args: &Value,
    bounds: PageBounds,
    cancelled: impl Fn() -> bool,
) -> Result<ToolResultEnvelope> {
    let (mut selector, mut request) = request(args, bounds)?;
    let resolved;
    if let OutputSelector::Name(name) = selector {
        resolved = session.named_value(agent, name)?.reference.id;
        selector = OutputSelector::Id(&resolved);
    }
    loop {
        if cancelled() {
            return Ok(ToolResultEnvelope::cancelled("output lookup cancelled"));
        }
        let chunk = session.read_selected_output(agent, selector, &request)?;
        let value = serde_json::to_value(&chunk)?;
        let content = serde_json::to_string(&value)?;
        if content.len() <= bounds.result {
            return Ok(ToolResultEnvelope::ok(
                format!(
                    "output bytes {}..{} of {}",
                    chunk.offset, chunk.next_offset, chunk.total_bytes
                ),
                content,
                value,
            ));
        }
        if request.limit == 1 {
            return Err(invalid("page exceeds the JSON result bound"));
        }
        request.limit /= 2;
    }
}

pub(super) fn prepare(
    context: &super::ActionContext<'_>,
    name: &str,
    args: &mut Value,
) -> Result<Option<ScriptOutputPin>> {
    let selector = if name == "search_output" {
        search_request(args)?.0
    } else {
        request(args, page_bounds(context.view))?.0
    };
    let by_name = matches!(selector, OutputSelector::Name(_));
    let (resolved, pin) = match context.view {
        View::Model => {
            let id = context
                .session
                .pin_readable_output(context.agent, context.turn, selector)?;
            (by_name.then_some(id), None)
        }
        View::Script { .. } => {
            let pin = context
                .session
                .pin_script_output(context.agent, selector, false)?;
            (by_name.then(|| pin.id.clone()), Some(pin))
        }
    };
    if let Some(id) = resolved {
        let object = args.as_object_mut().expect("validated output arguments");
        object.remove("name");
        object.insert("id".into(), id.into());
    }
    Ok(pin)
}

fn selection(
    object: &Map<String, Value>,
    invalid: impl Fn(&str) -> Error,
) -> Result<(OutputSelector<'_>, u64)> {
    let selector = match (object.get("id"), object.get("name")) {
        (Some(id), None) => {
            let id = id.as_str().ok_or_else(|| invalid("id must be a string"))?;
            validate_output_id(id).map_err(|error| invalid(&error.to_string()))?;
            OutputSelector::Id(id)
        }
        (None, Some(name)) => OutputSelector::Name(
            name.as_str()
                .ok_or_else(|| invalid("name must be a string"))?,
        ),
        _ => return Err(invalid("provide exactly one of id or name")),
    };
    let offset = match object.get("offset") {
        Some(value) => value
            .as_u64()
            .ok_or_else(|| invalid("offset must be a nonnegative integer"))?,
        None => 0,
    };
    Ok((selector, offset))
}

fn search_request(args: &Value) -> Result<(OutputSelector<'_>, OutputSearch<'_>)> {
    let invalid_search =
        |message: &str| Error::InvalidArgument(format!("search_output: {message}"));
    let object = args
        .as_object()
        .ok_or_else(|| invalid_search("arguments must be an object"))?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "id" | "name" | "offset" | "limit" | "text" | "stream"
        )
    }) {
        return Err(invalid_search(
            "expected id or name, text, and optional stream, offset or limit",
        ));
    }
    let (selector, offset) = selection(object, invalid_search)?;
    let text = args["text"]
        .as_str()
        .filter(|text| (1..=MAX_LITERAL_BYTES).contains(&text.len()))
        .ok_or_else(|| invalid_search("text must contain 1–4096 UTF-8 bytes"))?;
    let limit = match object.get("limit") {
        Some(value) => value
            .as_u64()
            .filter(|limit| (1..=MAX_MATCHES as u64).contains(limit))
            .ok_or_else(|| invalid_search("limit must be an integer between 1 and 128 matches"))?
            as usize,
        None => DEFAULT_MATCHES,
    };
    let stream = match object.get("stream") {
        None => None,
        Some(value) => Some(match value.as_str() {
            Some("stdout") => OutputStream::Stdout,
            Some("stderr") => OutputStream::Stderr,
            _ => return Err(invalid_search("stream must be stdout or stderr")),
        }),
    };
    Ok((
        selector,
        OutputSearch {
            text,
            stream,
            offset,
            limit,
        },
    ))
}

fn request(args: &Value, bounds: PageBounds) -> Result<(OutputSelector<'_>, OutputRead)> {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "id" | "name" | "offset" | "limit"))
    {
        return Err(invalid(
            "only id or name, offset and limit are accepted. For literal searches, use search_output with text if available.",
        ));
    }
    let (selector, offset) = selection(object, invalid)?;
    let limit = match object.get("limit") {
        Some(value) => value
            .as_u64()
            .filter(|value| *value > 0)
            .ok_or_else(|| invalid("limit must be a positive integer"))?
            .min(bounds.scan as u64) as usize,
        None => bounds.default,
    };
    Ok((selector, OutputRead { offset, limit }))
}

fn invalid(message: &str) -> Error {
    Error::InvalidArgument(format!("read_output: {message}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        DEFAULT_LOCAL_READ_BYTES, DEFAULT_READ_BYTES, LOCAL_BOUNDS, MAX_LOCAL_READ_BYTES,
        MAX_READ_BYTES, MAX_READ_RESULT_BYTES, MODEL_BOUNDS, definition, definition_local, request,
    };
    use crate::session::runtime::OutputSelector;

    fn readers(
        stop: tokio::sync::watch::Receiver<Option<crate::StopSource>>,
    ) -> [super::Reader; 2] {
        [
            super::Reader::Model {
                observer: None,
                stop,
            },
            super::Reader::Script(std::sync::Arc::new(super::ScriptExecution::new(
                Default::default(),
            ))),
        ]
    }

    #[tokio::test]
    async fn retained_output_lookup_runs_while_all_command_permits_are_held() {
        let workspace = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let mut options =
            crate::SessionOptions::new(workspace.path(), data.path(), crate::config::test_config());
        let host = crate::WorkspaceExecutionHost::new(1, 1).unwrap();
        let _command = host.operations().acquire_owned().await.unwrap();
        options.workspace_host = host;
        let session = crate::Session::open(options).await.unwrap();
        session
            .create_agent("create", "main", Default::default())
            .unwrap();
        let (_sender, stop) = tokio::sync::watch::channel(None);
        for reader in readers(stop) {
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                super::execute_tool(
                    session.clone(),
                    "main",
                    "read_output",
                    json!({"id":"absent_fixture_output"}),
                    reader,
                ),
            )
            .await
            .expect("the lookup waited on a command permit");
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("absent_fixture_output")
            );
        }
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_lookup_releases_the_caller_but_not_the_running_read_permit() {
        let (sender, stop) = tokio::sync::watch::channel(None);
        for reader in readers(stop) {
            check_cancelled_lookup(reader.clone(), || match reader {
                super::Reader::Model { .. } => sender.send(Some(crate::StopSource::User)).unwrap(),
                super::Reader::Script(execution) => execution.stop(),
            })
            .await;
        }
    }

    async fn check_cancelled_lookup(reader: super::Reader, cancel: impl FnOnce()) {
        use std::sync::Arc;
        use std::time::Duration;

        let capacity = Arc::new(tokio::sync::Semaphore::new(1));
        let (started, entered) = tokio::sync::oneshot::channel();
        let (finished, stopped) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        let lookup = tokio::spawn(super::run_lookup(
            reader,
            capacity.clone(),
            Duration::from_secs(10),
            move |cancelled| {
                started.send(()).unwrap();
                held.recv_timeout(Duration::from_secs(5)).unwrap();
                finished.send(cancelled()).unwrap();
                Ok(super::ToolResultEnvelope::cancelled("read stopped"))
            },
        ));
        entered.await.unwrap();
        cancel();
        let result = tokio::time::timeout(Duration::from_secs(2), lookup)
            .await
            .expect("the caller waited for a read already in progress")
            .unwrap()
            .unwrap();
        assert_eq!("cancelled", result.status);
        assert!(!result.faults.cleanup_incomplete);
        assert_eq!(0, capacity.available_permits());
        release.send(()).unwrap();
        assert!(stopped.await.unwrap());
        let _permit = tokio::time::timeout(Duration::from_secs(2), capacity.acquire_owned())
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn retained_output_lookup_times_out_while_its_own_capacity_is_occupied() {
        let workspace = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let mut options =
            crate::SessionOptions::new(workspace.path(), data.path(), crate::config::test_config());
        let host = crate::WorkspaceExecutionHost::new(1, 1).unwrap();
        let _reader = host.output_reads().acquire_owned().await.unwrap();
        options.workspace_host = host;
        options.limits.workspace_io.output_timeout_ms = std::num::NonZeroU64::new(20).unwrap();
        let session = crate::Session::open(options).await.unwrap();
        let (_sender, stop) = tokio::sync::watch::channel(None);
        for reader in readers(stop) {
            let result = super::execute_tool(
                session.clone(),
                "main",
                "read_output",
                json!({"id":"absent_fixture_output"}),
                reader,
            )
            .await
            .unwrap();
            assert_eq!(result.summary, "retained output lookup timed out");
        }
        session.close().await.unwrap();
    }

    #[test]
    fn output_definition_is_read_only_with_a_bounded_result() {
        let definition = definition();
        assert_eq!("read_output", definition.name);
        assert!(definition.read_only);
        assert_eq!("read", definition.risk);
        assert_eq!(MAX_READ_RESULT_BYTES, MODEL_BOUNDS.result);
        assert_eq!(
            json!([{"required":["id"]},{"required":["name"]}]),
            definition.input_schema["oneOf"]
        );
        let limit = &definition.input_schema["properties"]["limit"];
        assert_eq!(1, limit["minimum"]);
        assert_eq!(DEFAULT_READ_BYTES, limit["default"]);
        assert!(limit.get("maximum").is_none());
        assert!(limit["description"].as_str().unwrap().contains("32768"));
    }

    #[test]
    fn output_request_preserves_explicit_arguments_and_defaults() {
        let args = json!({"id":"output_1"});
        let (id, read) = request(&args, MODEL_BOUNDS).unwrap();
        assert!(matches!(id, OutputSelector::Id("output_1")));
        assert_eq!(0, read.offset);
        assert_eq!(DEFAULT_READ_BYTES, read.limit);
        let args = json!({"id":"output_1","offset":17,"limit":1024});
        let (_, read) = request(&args, MODEL_BOUNDS).unwrap();
        assert_eq!(17, read.offset);
        assert_eq!(1024, read.limit);
    }

    #[test]
    fn malformed_output_requests_are_rejected() {
        for args in [
            json!(null),
            json!({}),
            json!({"id":1}),
            json!({"id":"out","path":"outside"}),
            json!({"id":"out","offset":-1}),
            json!({"id":"out","offset":1.5}),
            json!({"id":"out","offset":null}),
            json!({"id":"out","limit":0}),
            json!({"id":"out","limit":-1}),
            json!({"id":"out","limit":1.5}),
            json!({"id":"out","limit":"12"}),
            json!({"id":"out","name":"log"}),
            json!({"id":"out","stream":"stdout"}),
            json!({"id":"out","text":"literal"}),
        ] {
            assert!(
                request(&args, MODEL_BOUNDS).is_err(),
                "unexpected valid request: {args}"
            );
        }
    }

    #[test]
    fn output_readers_reject_search_instead_of_returning_unrequested_bytes() {
        for (definition, bounds) in [
            (definition(), MODEL_BOUNDS),
            (definition_local(), LOCAL_BOUNDS),
        ] {
            assert!(
                definition.input_schema["properties"]
                    .get("search")
                    .is_none()
            );
            assert_eq!(false, definition.input_schema["additionalProperties"]);
            for search in [json!("needle"), json!(""), json!(null)] {
                let args = json!({"id":"out","search":search});
                let Err(error) = request(&args, bounds) else {
                    panic!("accepted a search as a byte range: {args}");
                };
                assert!(error.to_string().contains("search_output"), "{error}");
            }
        }
    }

    #[test]
    fn literal_search_validates_its_own_arguments_and_match_limit() {
        let args =
            json!({"name":"log","text":"literal.*标记","limit":1,"offset":17,"stream":"stderr"});
        let (selector, search) = super::search_request(&args).unwrap();
        assert!(matches!(selector, OutputSelector::Name("log")));
        assert_eq!("literal.*标记", search.text);
        assert_eq!(1, search.limit);
        assert_eq!(17, search.offset);
        assert_eq!(Some(crate::OutputStream::Stderr), search.stream);
        for args in [
            json!({"id":"out"}),
            json!({"id":"out","text":""}),
            json!({"id":"out","text":"标".repeat(1366)}),
            json!({"id":"out","text":"x","stream":"both"}),
            json!({"id":"out","text":"x","limit":0}),
            json!({"id":"out","text":"x","limit":129}),
            json!({"id":"out","text":"x","offset":-1}),
            json!({"id":"out","text":"x","name":"log"}),
            json!({"id":"out","text":"x","extra":true}),
        ] {
            let Err(error) = super::search_request(&args) else {
                panic!("accepted malformed search: {args}");
            };
            assert!(error.to_string().contains("search_output:"), "{error}");
        }
    }

    #[test]
    fn local_output_reader_has_a_larger_page_than_the_model_reader() {
        let definition = definition_local();
        let limit = &definition.input_schema["properties"]["limit"];
        assert_eq!(DEFAULT_LOCAL_READ_BYTES, limit["default"]);
        assert!(limit.get("maximum").is_none());
        assert!(limit["description"].as_str().unwrap().contains("80000"));
        let args = json!({"name":"baseline"});
        let (selected, read) = request(&args, LOCAL_BOUNDS).unwrap();
        assert!(matches!(selected, OutputSelector::Name("baseline")));
        assert_eq!(DEFAULT_LOCAL_READ_BYTES, read.limit);
        let args = json!({"id":"captured","offset":17,"limit":u64::MAX});
        let (_, model) = request(&args, MODEL_BOUNDS).unwrap();
        let (_, local) = request(&args, LOCAL_BOUNDS).unwrap();
        assert_eq!(MAX_READ_BYTES, model.limit);
        assert_eq!(MAX_LOCAL_READ_BYTES, local.limit);
        assert_eq!(17, model.offset);
        assert_eq!(17, local.offset);
    }
}
