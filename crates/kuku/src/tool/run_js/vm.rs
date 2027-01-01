#[cfg(any(unix, windows))]
mod allocation;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::function::{Opt, Rest};
use rquickjs::object::Accessor;
use rquickjs::{
    Array, CString as JsCString, Context, Ctx, Error, Exception, Function, Object, Persistent,
    Promise, Runtime, String as JsString, TypedArray, Value as JsValue,
};
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, mpsc};

use crate::tool::ToolDefinition;
use crate::tool::builtin::common::ExecutorObservation;
use crate::tool::builtin::run_command::encoding::display_text;

use super::host::cap_str;
use super::{ScriptExecution, ScriptOperation};

const MAX_EXCEPTION_BYTES: usize = 2048;
const MAX_SAVED_REJECTIONS: usize = 1024;
const MICROTASKS_PER_HOST_POLL: usize = 64;
const MAX_METHOD_HINT_NAME_BYTES: usize = 80;
const MAX_OUTPUT_LINE_BYTES: usize = 128 * 1024;
// serde_json rejects the 128th container. Leave room for the event, Job record,
// tool result, script facts and a response wrapper even before Job promotion.
pub(super) const MAX_INLINE_RETURN_DEPTH: usize = 122;
// NOTE: QuickJS's AsyncFunction constructor adds two lines before the strict-mode directive.
const SCRIPT_WRAPPER_LINES: usize = 3;
const SCRIPT_LINE_ENDS: [char; 4] = ['\n', '\r', '\u{2028}', '\u{2029}'];
const TOOLS_INSTALLER: &str = include_str!("tools.js");
const CONSOLE_INSTALLER: &str = include_str!("console.js");

pub(super) struct Request {
    pub(super) ordinal: usize,
    pub(super) op: ScriptOperation,
    pub(super) json: Vec<u8>,
    pub(super) expected_version: Option<String>,
}

pub(super) struct Reply {
    pub(super) ordinal: usize,
    pub(super) response: Result<BufferedResponse, &'static str>,
}

pub(super) struct BufferedResponse {
    pub(super) json: Vec<u8>,
    pub(super) observation: Option<ExecutorObservation>,
    pub(super) _capacity: OwnedSemaphorePermit,
}

#[derive(Debug)]
pub(super) enum Failure {
    Error(String),
    RetainReturn(String),
    TimedOut,
    Stopped,
}

struct JavaScriptBudget {
    started: Instant,
    limit: Duration,
    host_wait: Mutex<Duration>,
}

impl JavaScriptBudget {
    fn new(limit: Duration) -> Self {
        Self {
            started: Instant::now(),
            limit,
            host_wait: Mutex::new(Duration::ZERO),
        }
    }

    fn used(&self, now: Instant) -> Duration {
        now.duration_since(self.started)
            .saturating_sub(*self.host_wait.lock().unwrap())
    }

    fn expired(&self, now: Instant) -> bool {
        self.used(now) >= self.limit
    }

    fn wait_for_reply(
        &self,
        replies: &Receiver<Reply>,
        timer: Option<Instant>,
        host_pending: bool,
    ) -> Result<Option<Reply>, Failure> {
        let wait_started = Instant::now();
        let used = self.used(wait_started);
        if used >= self.limit {
            return Err(Failure::TimedOut);
        }
        // The driver drops the sender on cancellation, including when the
        // only pending work is a timer. Never sleep through a host reply.
        let reply = if let Some(due) = timer {
            let mut duration = due.saturating_duration_since(wait_started);
            if !host_pending {
                duration = duration.min(self.limit - used);
            }
            match replies.recv_timeout(duration) {
                Ok(reply) => Ok(Some(reply)),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => Err(Failure::Stopped),
            }
        } else {
            replies.recv().map(Some).map_err(|_| Failure::Stopped)
        };
        if host_pending {
            *self.host_wait.lock().unwrap() += wait_started.elapsed();
        }
        reply
    }
}

pub(super) fn run(
    source: String,
    methods: Vec<ToolDefinition>,
    execution: Arc<ScriptExecution>,
    requests: mpsc::Sender<Request>,
    replies: Receiver<Reply>,
    host: Arc<dyn super::ScriptHost>,
) -> Result<Value, Failure> {
    let budget = Arc::new(JavaScriptBudget::new(Duration::from_millis(
        execution.limits.timeout_ms,
    )));
    #[cfg(any(unix, windows))]
    let runtime = Runtime::new_with_alloc(allocation::ScriptAllocator);
    #[cfg(not(any(unix, windows)))]
    let runtime = Runtime::new();
    let runtime = runtime.map_err(runtime_error)?;
    runtime.set_memory_limit(execution.limits.heap_bytes);
    runtime.set_max_stack_size(execution.limits.stack_bytes);
    let control = execution.clone();
    let interrupt_budget = budget.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        control.is_cancelled() || interrupt_budget.expired(Instant::now())
    })));
    let rejections = Rc::new(RefCell::new(Rejections::default()));
    // The runtime owns the callback. Only the worker may keep JS values alive.
    let tracker = Rc::downgrade(&rejections);
    runtime.set_host_promise_rejection_tracker(Some(Box::new(
        move |ctx, promise, reason, handled| {
            if let Some(tracker) = tracker.upgrade() {
                tracker.borrow_mut().observe(&ctx, promise, reason, handled);
            }
        },
    )));
    let context = Context::full(&runtime).map_err(runtime_error)?;
    context.with(|ctx| {
        Worker {
            ctx,
            execution,
            budget,
            rejections,
            pending: Rc::new(RefCell::new(Pending::default())),
            requests,
            replies,
            host,
        }
        .run(&source, methods)
    })
}

type SavedValue = Persistent<JsValue<'static>>;

#[derive(Default)]
struct Rejections {
    saved: HashMap<SavedValue, (u64, SavedValue)>,
    sequence: u64,
    unhandled: u64,
    overflow_since: Option<u64>,
}

impl Rejections {
    fn observe<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        promise: JsValue<'js>,
        reason: JsValue<'js>,
        handled: bool,
    ) {
        // QuickJS reports each rejection once and its first handler once.
        // Count all of them, but bound the Rust storage for diagnostics.
        if handled {
            self.unhandled -= 1;
            self.saved.remove(&Persistent::save(ctx, promise));
            if self.unhandled == self.saved.len() as u64 {
                self.overflow_since = None;
            }
            return;
        }
        self.unhandled += 1;
        self.sequence += 1;
        if self.saved.len() < MAX_SAVED_REJECTIONS {
            self.saved.insert(
                Persistent::save(ctx, promise),
                (self.sequence, Persistent::save(ctx, reason)),
            );
        } else {
            self.overflow_since.get_or_insert(self.sequence);
        }
    }

    fn waiting_for_handlers(&self, through: u64) -> bool {
        // Unsaved promises have no individual IDs. Keep them together until
        // all have handlers, so a new handler cannot mask an older rejection.
        self.overflow_since.is_some_and(|first| first <= through)
            || self.saved.values().any(|(order, _)| *order <= through)
    }
}

#[derive(Default)]
struct Pending<'js> {
    requests: HashMap<usize, Continuation<'js>>,
    timers: BTreeMap<(Instant, u32), Timer<'js>>,
    last_timer: u32,
    bytes: usize,
    issued: usize,
    closed: bool,
}

struct Timer<'js> {
    callback: Function<'js>,
    args: Rest<JsValue<'js>>,
}

struct Continuation<'js> {
    resolve: Function<'js>,
    reject: Function<'js>,
    bytes: usize,
}

struct Script<'js, 'source> {
    source: &'source str,
    tools: Object<'js>,
}

struct Worker<'js> {
    host: Arc<dyn super::ScriptHost>,
    ctx: Ctx<'js>,
    execution: Arc<ScriptExecution>,
    budget: Arc<JavaScriptBudget>,
    rejections: Rc<RefCell<Rejections>>,
    pending: Rc<RefCell<Pending<'js>>>,
    requests: mpsc::Sender<Request>,
    replies: Receiver<Reply>,
}

impl<'js> Worker<'js> {
    fn run(&self, source: &str, methods: Vec<ToolDefinition>) -> Result<Value, Failure> {
        self.check_running()?;
        self.install_timers()
            .map_err(|error| self.describe(error))?;
        let console = self.console().map_err(|error| self.describe(error))?;
        let tools = self.tools(methods).map_err(|error| self.describe(error))?;
        let script = Script { source, tools };
        let result = self
            .start(&script)
            .and_then(|promise| self.complete(promise, &script));
        self.pending.borrow_mut().closed = true;
        let result = result.and_then(|value| {
            if value.is_undefined() {
                console.call(()).map_err(|error| self.describe(error))
            } else {
                Ok(value)
            }
        });
        let result = result.and_then(|value| self.return_value(value, &script));
        self.check_running()?;
        result
    }

    fn install_timers(&self) -> rquickjs::Result<()> {
        let pending = Rc::downgrade(&self.pending);
        let limit = self.execution.limits.queued_operations;
        let schedule = Function::new(
            self.ctx.clone(),
            move |ctx: Ctx<'js>,
                  callback: Function<'js>,
                  delay: Opt<f64>,
                  args: Rest<JsValue<'js>>| {
                let pending = pending.upgrade().ok_or(Error::Unknown)?;
                let mut pending = pending.borrow_mut();
                if pending.timers.len() >= limit || pending.last_timer == u32::MAX {
                    return Err(Exception::throw_range(&ctx, "run_js timer limit reached"));
                }
                pending.last_timer += 1;
                let id = pending.last_timer;
                let millis = delay.0.unwrap_or_default() as u32;
                let due = Instant::now() + Duration::from_millis(u64::from(millis));
                pending.timers.insert((due, id), Timer { callback, args });
                Ok(id)
            },
        )?;
        let pending = Rc::downgrade(&self.pending);
        let clear = Function::new(self.ctx.clone(), move |id: Opt<u32>| {
            if let (Some(pending), Some(id)) = (pending.upgrade(), id.0) {
                pending.borrow_mut().timers.retain(|&(_, key), _| key != id);
            }
        })?;
        self.ctx.globals().set("setTimeout", schedule)?;
        self.ctx.globals().set("clearTimeout", clear)
    }

    fn console(&self) -> rquickjs::Result<Function<'js>> {
        let install: Function = self.ctx.eval(CONSOLE_INSTALLER)?;
        let host = self.host.clone();
        let budget = self.budget.clone();
        let publish = Function::new(
            self.ctx.clone(),
            move |ctx: Ctx<'js>, text: String, truncated: bool| {
                let started = Instant::now();
                let result = host.console_write(text, truncated);
                *budget.host_wait.lock().unwrap() += started.elapsed();
                result.map_err(|err| Exception::throw_message(&ctx, &err.to_string()))
            },
        )?;
        install.call((self.execution.limits.result_bytes, publish))
    }

    fn start(&self, script: &Script<'js, '_>) -> Result<Promise<'js>, Failure> {
        let constructor: Function = self
            .ctx
            .eval("(async function () {}).constructor")
            .map_err(|error| self.describe(error))?;
        let body = format!("\"use strict\";\n{}", script.source);
        let code: Function = constructor
            .call(("tools", body))
            .map_err(|error| self.describe_at(error, script))?;
        code.call((script.tools.clone(),))
            .map_err(|error| self.describe_at(error, script))
    }

    fn tools(&self, definitions: Vec<ToolDefinition>) -> rquickjs::Result<Object<'js>> {
        let tools = Object::new(self.ctx.clone())?;
        tools.set_prototype(None)?;
        let methods = Array::new(self.ctx.clone())?;
        let native = definitions.into_iter().map(|definition| {
            (
                ScriptOperation::from(definition.name),
                Some(definition.input_schema),
            )
        });
        let external = self
            .host
            .external_method_names()
            .into_iter()
            .map(|name| (ScriptOperation::External(name.to_owned()), None));
        for (index, (op, schema)) in native.chain(external).enumerate() {
            if tools.contains_key(op.tool_name())? {
                return Err(Exception::throw_type(&self.ctx, "duplicate script method"));
            }
            let method = Object::new(self.ctx.clone())?;
            method.set("name", op.tool_name())?;
            if let Some(schema) = schema {
                // Only materialize a built-in schema when the script or an
                // installed reader actually inspects it.
                method.prop(
                    "input_schema",
                    Accessor::from(move |ctx: Ctx<'js>| {
                        ctx.json_parse(serde_json::to_vec(&schema).expect("JSON schema"))
                    })
                    .enumerable(),
                )?;
            }
            methods.set(index, method)?;
            let bridge = Bridge {
                op: op.clone(),
                execution: self.execution.clone(),
                budget: self.budget.clone(),
                pending: Rc::downgrade(&self.pending),
                requests: self.requests.clone(),
            };
            let call = Function::new(self.ctx.clone(), move |ctx, args| bridge.send(ctx, args))?;
            tools.set(op.tool_name(), call)?;
        }
        let encode = Function::new(self.ctx.clone(), encode_text)?;
        let decode = Function::new(self.ctx.clone(), decode_line)?;
        let install: Function = self.ctx.eval(TOOLS_INSTALLER)?;
        install.call((
            tools,
            methods,
            encode,
            decode,
            MAX_OUTPUT_LINE_BYTES,
            super::MAX_OUTPUT_TEXT_BYTES,
        ))
    }

    fn complete(
        &self,
        promise: Promise<'js>,
        script: &Script<'js, '_>,
    ) -> Result<JsValue<'js>, Failure> {
        let mut jobs_left = MICROTASKS_PER_HOST_POLL;
        let mut deferred_through = None;
        loop {
            self.check_running()?;
            if let Some(result) = promise.result() {
                self.pending.borrow_mut().closed = true;
                let value = result.map_err(|error| self.describe_at(error, script))?;
                if !self.pending.borrow().requests.is_empty() {
                    return Err(Failure::Error(
                        "script returned with pending host operations; await every host call"
                            .into(),
                    ));
                }
                // A handler can still be attached in a queued microtask. Stop
                // before starting a new timer or dispatching another host call.
                self.finish_microtasks(script)?;
                return Ok(value);
            }
            let poll_busy_queue = jobs_left == 0;
            if poll_busy_queue {
                // Give queued handlers priority over host replies. Freeze the
                // cutoff so a stream of new, short-lived rejections cannot keep
                // postponing the same poll after those handlers have run.
                let tracked = self.rejections.borrow();
                let through = *deferred_through.get_or_insert(tracked.sequence);
                if tracked.waiting_for_handlers(through) {
                    jobs_left = MICROTASKS_PER_HOST_POLL;
                    continue;
                }
            } else {
                if self.run_microtask(script)? {
                    jobs_left -= 1;
                    continue;
                }
                self.check_rejections(script)?;
            }
            deferred_through = None;
            jobs_left = MICROTASKS_PER_HOST_POLL;
            match self.replies.try_recv() {
                Ok(reply) => {
                    self.resume(reply).map_err(|error| self.describe(error))?;
                    continue;
                }
                Err(TryRecvError::Empty) if poll_busy_queue => continue,
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => return Err(Failure::Stopped),
            }
            let (host_pending, due) = {
                let pending = self.pending.borrow();
                (
                    !pending.requests.is_empty(),
                    pending.timers.first_key_value().map(|(&(due, _), _)| due),
                )
            };
            if due.is_some_and(|at| at <= Instant::now()) {
                let (_, timer) = self
                    .pending
                    .borrow_mut()
                    .timers
                    .pop_first()
                    .expect("timer was due");
                timer
                    .callback
                    .call::<_, ()>((timer.args,))
                    .map_err(|error| self.describe_at(error, script))?;
                continue;
            }
            if !host_pending && due.is_none() {
                return Err(Failure::Error(
                    "script is waiting on a promise with no host work or scheduled JavaScript jobs"
                        .into(),
                ));
            }
            if let Some(reply) = self
                .budget
                .wait_for_reply(&self.replies, due, host_pending)?
            {
                self.check_running()?;
                self.resume(reply).map_err(|error| self.describe(error))?;
            }
        }
    }

    fn run_microtask(&self, script: &Script<'js, '_>) -> Result<bool, Failure> {
        // Ctx::execute_pending_job drains a throwing job's exception. Keep it
        // so all jobs (including promise reactions) report their actual error.
        let ctx = self.ctx.as_raw().as_ptr();
        let mut owner = std::ptr::null_mut();
        // SAFETY: run() creates exactly one context per runtime. Context::with
        // holds the runtime lock and keeps ctx alive throughout this call.
        // owner is writable and no pointer escapes the locked scope.
        let status = unsafe {
            rquickjs::qjs::JS_ExecutePendingJob(rquickjs::qjs::JS_GetRuntime(ctx), &mut owner)
        };
        if status < 0 {
            debug_assert_eq!(owner, ctx);
            return Err(self.describe_at(Error::Exception, script));
        }
        Ok(status != 0)
    }

    fn finish_microtasks(&self, script: &Script<'js, '_>) -> Result<(), Failure> {
        while self.run_microtask(script)? {
            self.check_running()?;
        }
        self.check_rejections(script)
    }

    fn check_rejections(&self, script: &Script<'js, '_>) -> Result<(), Failure> {
        let tracked = self.rejections.borrow();
        if tracked.unhandled == 0 {
            return Ok(());
        }
        let Some((_, reason)) = tracked.saved.values().min_by_key(|(order, _)| order) else {
            return Err(Failure::Error(
                "Unhandled promise rejection (saved reason limit exceeded)".into(),
            ));
        };
        let reason = reason.clone().restore(&self.ctx).map_err(runtime_error)?;
        drop(tracked);
        Err(self.describe_error(
            self.ctx.throw(reason),
            Some(script),
            "Unhandled promise rejection: ",
        ))
    }

    fn resume(&self, reply: Reply) -> rquickjs::Result<()> {
        let continuation = {
            let mut pending = self.pending.borrow_mut();
            let continuation = pending
                .requests
                .remove(&reply.ordinal)
                .ok_or(Error::Unknown)?;
            pending.bytes -= continuation.bytes;
            continuation
        };
        match reply.response {
            Ok(reply) => {
                let response = self.ctx.json_parse(reply.json)?;
                if let Some(observation) = reply.observation {
                    self.execution.remember_observation(observation);
                }
                continuation.resolve.call((response,))
            }
            Err(error) => {
                let exception = Exception::from_message(self.ctx.clone(), error)?;
                continuation.reject.call((exception,))
            }
        }
    }

    fn return_value(
        &self,
        value: JsValue<'js>,
        script: &Script<'js, '_>,
    ) -> Result<Value, Failure> {
        if value.is_undefined() {
            return Ok(Value::Null);
        }
        let json = json_bytes(&self.ctx, value).map_err(|error| self.describe_at(error, script))?;
        // Getters and toJSON can enqueue more work during serialization.
        self.finish_microtasks(script)?;
        if json.len() <= self.execution.limits.result_bytes
            && let Ok(value) = serde_json::from_str(json.as_str())
            && (json.len() <= 2 * MAX_INLINE_RETURN_DEPTH
                || fits_inline_depth(&value, MAX_INLINE_RETURN_DEPTH))
        {
            return Ok(value);
        }
        // QuickJS already serialized the complete return. Keep those bytes even
        // when the JSON reader cannot materialize it as an inline Value.
        Err(Failure::RetainReturn(json.to_string()))
    }

    fn check_running(&self) -> Result<(), Failure> {
        if self.execution.is_cancelled() {
            return Err(Failure::Stopped);
        }
        if self.budget.expired(Instant::now()) {
            return Err(Failure::TimedOut);
        }
        Ok(())
    }

    fn describe(&self, error: Error) -> Failure {
        self.describe_error(error, None, "")
    }

    fn describe_at(&self, error: Error, script: &Script<'js, '_>) -> Failure {
        self.describe_error(error, Some(script), "")
    }

    fn describe_error(
        &self,
        error: Error,
        script: Option<&Script<'js, '_>>,
        prefix: &str,
    ) -> Failure {
        self.pending.borrow_mut().closed = true;
        if let Err(stopped) = self.check_running() {
            return stopped;
        }
        if !matches!(error, Error::Exception) {
            return runtime_error(error);
        }
        let exception = self.ctx.catch();
        let location = script
            .zip(exception.as_exception())
            .and_then(|(script, error)| script_location(script.source, error));
        let location_text = location.map(ScriptLocation::render);
        let message_budget =
            MAX_EXCEPTION_BYTES - prefix.len() - location_text.as_ref().map_or(0, String::len);
        let message = if let Some(error) = exception.as_exception() {
            error.as_object().get("message").ok()
        } else {
            exception.is_string().then_some(exception)
        };
        let message = message
            .filter(JsValue::is_string)
            .and_then(|value| json_bytes(&self.ctx, value).ok())
            .map(|json| {
                if json.len() > message_budget {
                    format!(
                        "{}…",
                        cap_str(
                            json.as_str().trim_start_matches('"'),
                            message_budget - '…'.len_utf8(),
                        )
                    )
                } else {
                    serde_json::from_str(json.as_str())
                        .unwrap_or_else(|_| "JavaScript exception".into())
                }
            });
        let mut message = message.unwrap_or_else(|| "JavaScript threw an exception".into());
        let method = if message == "not a function" {
            location.zip(script).and_then(|(location, script)| {
                let method = location.method_at_column()?;
                matches!(script.tools.contains_key(method), Ok(false)).then_some(method)
            })
        } else {
            None
        };
        let unsupported = needs_api_hint(&message, location);
        message.insert_str(0, prefix);
        if let Some(text) = location_text {
            message.push_str(&text);
        }
        if let Some(method) = method {
            let _ = write!(
                message,
                ". The run_js host does not expose tools.{method}. Check tools.methods or call {method} separately if offered as a top-level tool."
            );
        } else if unsupported && let Some(script) = script {
            message.push_str(". run_js has no import, require, Node.js globals or browser APIs. Use standard JavaScript and tools.methods.");
            if matches!(script.tools.contains_key("read_file"), Ok(true)) {
                message.push_str(" Read files with await tools.read_file({path}).");
            }
            if matches!(script.tools.contains_key("run_command"), Ok(true)) {
                message.push_str(" For Node.js use run_command with program \"node\".");
            }
        }
        message.truncate(message.floor_char_boundary(MAX_EXCEPTION_BYTES));
        Failure::Error(message)
    }
}

// Diagnose the engine error after evaluation. Source literals can contain
// valid Node.js code intended for a separate command.
fn needs_api_hint(message: &str, location: Option<ScriptLocation<'_>>) -> bool {
    message.starts_with("could not load module ")
        || location.and_then(|at| at.text).is_some_and(|line| {
            line.trim_start()
                .strip_prefix("import")
                .is_some_and(|rest| {
                    rest.starts_with(char::is_whitespace) || rest.starts_with(['{', '*', '\'', '"'])
                })
        })
        || message.strip_suffix(" is not defined").is_some_and(|name| {
            matches!(
                name.trim_matches('\''),
                "require" | "process" | "Buffer" | "fetch" | "window" | "document" | "__dirname"
            )
        })
}

#[derive(Clone, Copy)]
struct ScriptLocation<'a> {
    line: usize,
    column: usize,
    text: Option<&'a str>,
}

impl<'a> ScriptLocation<'a> {
    fn render(self) -> String {
        if self.text.is_none() {
            return " (at the end of the script)".into();
        }
        format!(" (script line {}, column {})", self.line, self.column)
    }

    fn method_at_column(self) -> Option<&'a str> {
        let text = self.text?;
        let byte = self.column - 1;
        let before = text.get(..byte)?.strip_suffix("tools.")?;
        if before
            .chars()
            .next_back()
            .is_some_and(|ch| !ch.is_whitespace() && !"([{=,;?:!~+-*/%&|^<>".contains(ch))
        {
            return None;
        }
        let rest = text.get(byte..)?;
        let end = rest.find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$')))?;
        (end > 0 && end <= MAX_METHOD_HINT_NAME_BYTES && rest[end..].trim_start().starts_with('('))
            .then(|| &rest[..end])
    }
}

fn script_location<'a>(source: &'a str, error: &Exception<'_>) -> Option<ScriptLocation<'a>> {
    let stack = error.stack()?;
    let (line, column) = stack.lines().find_map(|frame| {
        let frame = frame.trim_start().strip_prefix("at ")?;
        let coordinates = frame.strip_prefix("<input>:").or_else(|| {
            let (_, coordinates) = frame.rsplit_once(" (<input>:")?;
            coordinates.strip_suffix(')')
        })?;
        let (line, column) = coordinates.split_once(':')?;
        let line = line
            .parse::<usize>()
            .ok()?
            .checked_sub(SCRIPT_WRAPPER_LINES)?;
        let column = column.parse::<usize>().ok()?;
        (line > 0 && column > 0).then_some((line, column))
    })?;
    Some(ScriptLocation {
        line,
        column,
        text: script_line(source, line),
    })
}

fn script_line(mut source: &str, line: usize) -> Option<&str> {
    for _ in 1..line {
        let at = source.find(SCRIPT_LINE_ENDS)?;
        let ending = &source[at..];
        let len = if ending.starts_with("\r\n") {
            2
        } else {
            ending.chars().next()?.len_utf8()
        };
        source = &ending[len..];
    }
    source.split(SCRIPT_LINE_ENDS).next()
}

struct Bridge<'js> {
    op: ScriptOperation,
    execution: Arc<ScriptExecution>,
    budget: Arc<JavaScriptBudget>,
    pending: Weak<RefCell<Pending<'js>>>,
    requests: mpsc::Sender<Request>,
}

impl<'js> Bridge<'js> {
    fn send(&self, ctx: Ctx<'js>, args: JsValue<'js>) -> rquickjs::Result<Promise<'js>> {
        let Some(state) = self.pending.upgrade() else {
            return Err(Exception::throw_message(&ctx, "run_js has finished"));
        };
        self.check_admission(&ctx, &state.borrow())?;
        if !args.is_object() || args.is_array() {
            return Err(Exception::throw_type(
                &ctx,
                "workspace methods require an object argument",
            ));
        }
        // JSON.stringify can drop undefined or non-enumerable properties, or
        // replace the object through toJSON. Never turn a guarded edit into a blind one.
        let expected_version = if matches!(
            self.op,
            ScriptOperation::EditFile | ScriptOperation::WriteFile | ScriptOperation::RemoveFile
        ) && let Some(object) = args.as_object()
            && object.contains_key("expected_version")?
        {
            let version = object.get::<_, String>("expected_version").map_err(|_| {
                Exception::throw_type(&ctx, "Pass the file's content_hash as expected_version. Omit the field only if no version check is intended.")
            })?;
            if version.is_empty() || version.len() > 128 {
                return Err(Exception::throw_range(
                    &ctx,
                    "Use the content_hash from a full read_file snapshot as expected_version.",
                ));
            }
            Some(version)
        } else {
            None
        };
        let json = json_bytes(&ctx, args)?;
        let mut pending = state.borrow_mut();
        self.check_admission(&ctx, &pending)?;
        if json.len() > self.execution.limits.host_bytes {
            return Err(Exception::throw_range(
                &ctx,
                "workspace host request exceeds its byte limit",
            ));
        }
        if json.len() > self.execution.limits.queued_bytes - pending.bytes {
            return Err(Exception::throw_range(
                &ctx,
                "workspace host request queue exceeds its byte limit",
            ));
        }
        let permit = self
            .requests
            .try_reserve()
            .map_err(|_| Exception::throw_message(&ctx, "run_js request queue is unavailable"))?;
        let (promise, resolve, reject) = ctx.promise()?;
        pending.issued += 1;
        pending.bytes += json.len();
        let ordinal = pending.issued;
        pending.requests.insert(
            ordinal,
            Continuation {
                resolve,
                reject,
                bytes: json.len(),
            },
        );
        self.execution.accepted.store(ordinal, Ordering::Release);
        permit.send(Request {
            ordinal,
            op: self.op.clone(),
            json: json.as_str().as_bytes().to_vec(),
            expected_version,
        });
        Ok(promise)
    }

    fn check_admission(&self, ctx: &Ctx<'js>, pending: &Pending<'js>) -> rquickjs::Result<()> {
        if pending.closed || self.execution.is_cancelled() || self.budget.expired(Instant::now()) {
            return Err(Exception::throw_message(ctx, "run_js has stopped"));
        }
        if pending.issued >= self.execution.limits.actions {
            return Err(Exception::throw_range(ctx, "run_js action limit reached"));
        }
        if pending.requests.len() >= self.execution.limits.queued_operations {
            return Err(Exception::throw_range(
                ctx,
                "run_js host queue limit reached",
            ));
        }
        Ok(())
    }
}

fn json_bytes<'js>(ctx: &Ctx<'js>, value: JsValue<'js>) -> rquickjs::Result<JsCString<'js>> {
    ctx.json_stringify(value)?
        .ok_or_else(|| Exception::throw_type(ctx, "run_js return value is not JSON-serializable"))?
        .to_cstring()
}

pub(super) fn fits_inline_depth(value: &Value, remaining: usize) -> bool {
    match value {
        Value::Array(values) => {
            remaining > 0
                && values
                    .iter()
                    .all(|value| fits_inline_depth(value, remaining - 1))
        }
        Value::Object(fields) => {
            remaining > 0
                && fields
                    .values()
                    .all(|value| fits_inline_depth(value, remaining - 1))
        }
        _ => true,
    }
}

fn runtime_error(error: Error) -> Failure {
    Failure::Error(format!("run_js: {error}"))
}

fn encode_text<'js>(ctx: Ctx<'js>, text: JsString<'js>) -> rquickjs::Result<TypedArray<'js, u8>> {
    TypedArray::new_copy(ctx, text.to_string()?.as_bytes())
}

fn decode_line<'js>(
    ctx: Ctx<'js>,
    bytes: TypedArray<'js, u8>,
    starts_line: bool,
    ends_stream: bool,
) -> rquickjs::Result<Object<'js>> {
    let (text, lossy_utf8) = {
        // SAFETY: This worker owns the runtime and executes no JavaScript until
        // decoding has copied the borrowed backing store into a Rust string.
        // rquickjs has no safe borrowed access to TypedArray elements.
        let bytes = unsafe { bytes.as_bytes() }.ok_or(Error::Unknown)?;
        let (text, lossy_utf8) = display_text(bytes, starts_line, ends_stream);
        (text.into_owned(), lossy_utf8)
    };
    let line = Object::new(ctx)?;
    line.set("text", text)?;
    line.set("lossy_utf8", lossy_utf8)?;
    Ok(line)
}
