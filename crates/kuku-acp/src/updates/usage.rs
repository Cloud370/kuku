//! Account only for model attempts made after this ACP prompt was admitted.

use kuku::event::{EventPayload, StoredEvent};
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct Usage {
    command_id: Option<String>,
    turn: Option<u64>,
    request: Option<Request>,
    totals: Option<Totals>,
}

struct Request {
    id: String,
    attempt: u64,
    window: Option<u32>,
    reported: bool,
    reasoning: Option<(u64, u64)>,
}

#[derive(Default)]
struct Totals {
    input: Option<u64>,
    output: Option<u64>,
    read: Option<u64>,
    written: Option<u64>,
    thought: Option<u64>,
}

impl Usage {
    pub(crate) fn for_prompt(command_id: &str) -> Self {
        Self {
            command_id: Some(command_id.to_owned()),
            ..Self::default()
        }
    }

    pub(crate) fn observe(&mut self, event: &StoredEvent) -> Option<Value> {
        let fact = match &event.payload {
            EventPayload::MessageUser { turn, delivery, .. }
                if self.turn != Some(*turn)
                    && self
                        .command_id
                        .as_ref()
                        .is_none_or(|id| id == &delivery.command_id) =>
            {
                self.turn = Some(*turn);
                self.request = None;
                self.totals = None;
                return None;
            }
            EventPayload::Unknown(fact) if fact["turn"] == self.turn? => fact,
            _ => return None,
        };

        // A prompt can join an existing Turn. Its settlement includes earlier
        // work, and model.response repeats the serving attempt's measurements.
        let id = fact["request_id"].as_str()?;
        let kind = event.payload.kind_name();
        let (attempt, window) = match kind {
            "runtime.step_prepared" => (
                1,
                fact["context_window_tokens"]
                    .as_u64()
                    .and_then(|size| u32::try_from(size).ok())
                    .filter(|size| *size > 0),
            ),
            // Summarization consumes tokens but measures a different context.
            "runtime.compaction_started" => (1, None),
            "runtime.model_retry" if fact["phase"] == "started" => {
                let request = self.request.as_ref()?;
                let attempt = fact["attempt"].as_u64()?;
                if id != request.id {
                    return None;
                }
                (attempt, request.window)
            }
            "runtime.provider_report" | "runtime.model_usage" => {
                let request = self.request.as_mut()?;
                if id != request.id || request.reported || fact["attempt"] != request.attempt {
                    return None;
                }
                if kind == "runtime.provider_report" {
                    // Streaming reports are cumulative. Keep only the latest breakdown.
                    request.reasoning = reasoning(&fact["report"]["raw_usage"]);
                    return None;
                }
                request.reported = true;
                let used = record(&mut self.totals, &fact["usage"], request.reasoning)?;
                let size = request.window.filter(|size| used <= u64::from(*size))?;
                return Some(json!({"sessionUpdate": "usage_update", "used": used, "size": size}));
            }
            _ => return None,
        };

        // Attempts run serially. A missing report makes the sum incomplete
        // even when a retry subsequently succeeds.
        if let Some(previous) = &self.request {
            if previous.id == id && attempt <= previous.attempt {
                return None;
            }
            if !previous.reported || (previous.id == id && attempt - previous.attempt > 1) {
                self.totals = Some(Totals::default());
            }
        }
        self.request = Some(Request {
            id: id.to_owned(),
            attempt,
            window,
            reported: false,
            reasoning: None,
        });
        None
    }

    pub(crate) fn response(&self) -> Option<Value> {
        if !self.request.as_ref()?.reported {
            return None;
        }
        let totals = self.totals.as_ref()?;
        let input = totals.input?;
        let output = totals.output?;
        // Cache and reasoning breakdowns are included in input and output respectively.
        let mut usage = json!({
            "inputTokens": input, "outputTokens": output, "totalTokens": input.checked_add(output)?,
        });
        for (key, count) in [
            ("cachedReadTokens", totals.read),
            ("cachedWriteTokens", totals.written),
            ("thoughtTokens", totals.thought),
        ] {
            if let Some(count) = count {
                usage[key] = count.into();
            }
        }
        Some(usage)
    }
}

// The SDK retains the provider's explicit reasoning count in the raw report.
// Pair it with the reported output to reject stale stream samples.
fn reasoning(raw: &Value) -> Option<(u64, u64)> {
    let (output, details) = if raw["output_tokens_details"].is_object() {
        (
            raw["output_tokens"].as_u64()?,
            &raw["output_tokens_details"],
        )
    } else {
        (
            raw["completion_tokens"].as_u64()?,
            &raw["completion_tokens_details"],
        )
    };
    let thought = details["reasoning_tokens"]
        .as_u64()
        .or_else(|| details["thinking_tokens"].as_u64())?;
    (thought <= output).then_some((output, thought))
}

// A counter is known only if every attempt supplied it and the sum fits.
fn record(
    totals: &mut Option<Totals>,
    usage: &Value,
    reasoning: Option<(u64, u64)>,
) -> Option<u64> {
    let input = usage["input_tokens"].as_u64();
    let output = usage["output_tokens"].as_u64();
    let mut sample = Totals {
        input,
        output,
        read: usage["cache_read_input_tokens"].as_u64(),
        written: usage["cache_creation_input_tokens"].as_u64(),
        thought: reasoning
            .filter(|(n, _)| Some(*n) == output)
            .map(|(_, count)| count),
    };
    let read = sample.read.unwrap_or_default();
    let written = sample.written.unwrap_or_default();
    if input.is_none_or(|n| read > n || written > n - read) {
        sample.read = None;
        sample.written = None;
    }
    if let Some(previous) = totals {
        for (count, prior) in [
            (&mut sample.input, previous.input),
            (&mut sample.output, previous.output),
            (&mut sample.read, previous.read),
            (&mut sample.written, previous.written),
            (&mut sample.thought, previous.thought),
        ] {
            *count = count.zip(prior).and_then(|(a, b)| a.checked_add(b));
        }
    }
    *totals = Some(sample);
    input
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admit(turn: u64, command: &str) -> StoredEvent {
        serde_json::from_value(json!({
            "id": 1, "ts": "t", "kind": "message.user", "conversation": "main",
            "turn": turn, "source": kuku::InputSource::User, "text": "prompt",
            "delivery": {"command_id": command, "steering": true},
        }))
        .unwrap()
    }

    fn fact(kind: &str, request: &str, mut fields: Value) -> StoredEvent {
        fields["kind"] = kind.into();
        fields["agent"] = "main".into();
        fields["turn"] = 5.into();
        fields["request_id"] = request.into();
        StoredEvent {
            id: 2,
            payload: EventPayload::Unknown(fields),
        }
    }

    fn prepare(request: &str, window: Option<u32>) -> StoredEvent {
        fact(
            "runtime.step_prepared",
            request,
            json!({
                "context_window_tokens": window, "input_limit_tokens": 1000,
            }),
        )
    }

    fn measurement(request: &str, attempt: u64, usage: Value) -> StoredEvent {
        fact(
            "runtime.model_usage",
            request,
            json!({"attempt": attempt, "usage": usage}),
        )
    }

    #[test]
    fn only_post_admission_attempts_count_even_when_joining_an_open_turn() {
        let mut usage = Usage::for_prompt("current");
        let step = prepare("req_1", Some(2048));
        let report = measurement(
            "req_1",
            1,
            json!({
                "input_tokens": 91, "output_tokens": 9,
                "cache_read_input_tokens": 80, "cache_creation_input_tokens": 10,
            }),
        );
        usage.observe(&admit(5, "previous"));
        usage.observe(&step);
        assert_eq!(usage.observe(&report), None);
        assert_eq!(usage.response(), None);

        usage.observe(&admit(5, "current"));
        usage.observe(&step);
        assert_eq!(
            usage.observe(&report),
            Some(json!({
                "sessionUpdate": "usage_update", "used": 91, "size": 2048,
            }))
        );
        usage.observe(&step);
        assert_eq!(usage.observe(&report), None);
        usage.observe(&admit(5, "other"));
        usage.observe(&prepare("req_2", Some(4096)));
        assert_eq!(usage.observe(&report), None);
        assert_eq!(usage.response(), None);
        let second = measurement(
            "req_2",
            1,
            json!({
                "input_tokens": 128, "output_tokens": 2, "cache_read_input_tokens": 0,
            }),
        );
        assert_eq!(
            usage.observe(&second),
            Some(json!({
                "sessionUpdate": "usage_update", "used": 128, "size": 4096,
            }))
        );
        usage.observe(&admit(6, "later"));
        assert_eq!(
            usage.response(),
            Some(json!({
                "inputTokens": 219, "outputTokens": 11, "totalTokens": 230, "cachedReadTokens": 80,
            }))
        );
    }

    #[test]
    fn replay_counts_retries_and_compaction_once_but_only_reports_measured_context() {
        let mut usage = Usage::default();
        usage.observe(&admit(5, "input"));
        usage.observe(&prepare("req", None));
        let sample =
            json!({"input_tokens": 7, "output_tokens": 3, "cache_creation_input_tokens": 1});
        let first = measurement("req", 1, sample.clone());
        assert_eq!(usage.observe(&first), None);
        usage.observe(&fact(
            "runtime.model_retry",
            "req",
            json!({"phase":"started", "attempt":2}),
        ));
        assert_eq!(usage.observe(&first), None);
        assert_eq!(usage.observe(&measurement("req", 2, sample.clone())), None);
        usage.observe(&fact(
            "runtime.compaction_started",
            "summary",
            json!({"context_window_tokens": 4096}),
        ));
        assert_eq!(usage.observe(&measurement("summary", 1, sample)), None);
        assert_eq!(
            usage.response(),
            Some(json!({
                "inputTokens": 21, "outputTokens": 9, "totalTokens": 30, "cachedWriteTokens": 3,
            }))
        );
        usage.observe(&admit(6, "next"));
        assert_eq!(usage.response(), None);
    }

    #[test]
    fn missing_or_overflowing_counters_never_become_partial_totals() {
        for sample in [
            Value::Null,
            json!({"input_tokens": 8}),
            json!({"output_tokens": 4}),
            json!({"input_tokens": u64::MAX, "output_tokens": 1}),
        ] {
            let mut usage = Usage::default();
            usage.observe(&admit(5, "input"));
            usage.observe(&prepare("first", Some(1024)));
            usage.observe(&measurement("first", 1, sample));
            assert_eq!(usage.response(), None);
            usage.observe(&prepare("second", Some(1024)));
            let valid = measurement("second", 1, json!({"input_tokens": 12, "output_tokens": 0}));
            assert!(usage.observe(&valid).is_some());
            assert_eq!(usage.response(), None);
        }
    }

    #[test]
    fn a_retry_cannot_fill_in_missing_usage_or_exceed_the_reported_window() {
        let mut usage = Usage::default();
        usage.observe(&admit(5, "input"));
        usage.observe(&prepare("req", Some(12)));
        usage.observe(&fact(
            "runtime.model_retry",
            "req",
            json!({"phase":"started", "attempt":2}),
        ));
        let retry = measurement("req", 2, json!({"input_tokens": 13, "output_tokens": 0}));
        assert_eq!(usage.observe(&retry), None);
        assert_eq!(usage.response(), None);
    }

    #[test]
    fn reasoning_needs_a_matching_final_output_on_every_attempt() {
        let mut usage = Usage::for_prompt("prompt");
        usage.observe(&admit(5, "prompt"));
        let report = |id: &str, raw: Value| {
            fact(
                "runtime.provider_report",
                id,
                json!({
                    "attempt": 1, "report": {"raw_usage": raw}
                }),
            )
        };
        let sample = |id: &str| measurement(id, 1, json!({"input_tokens": 10, "output_tokens": 4}));
        usage.observe(&prepare("chat", None));
        for n in [1, 3] {
            usage.observe(&report(
                "chat",
                json!({
                    "completion_tokens": 4, "completion_tokens_details": {"reasoning_tokens": n}
                }),
            ));
        }
        usage.observe(&sample("chat"));
        usage.observe(&prepare("responses", None));
        usage.observe(&report(
            "responses",
            json!({
                "output_tokens": 4, "output_tokens_details": {"reasoning_tokens": 2}
            }),
        ));
        usage.observe(&sample("responses"));
        assert_eq!(
            usage.response(),
            Some(json!({
                "inputTokens": 20, "outputTokens": 8, "totalTokens": 28, "thoughtTokens": 5,
            }))
        );
        usage.observe(&prepare("partial", None));
        usage.observe(&report(
            "partial",
            json!({
                "output_tokens": 3, "output_tokens_details": {"thinking_tokens": 1}
            }),
        ));
        usage.observe(&sample("partial"));
        assert_eq!(
            usage.response(),
            Some(json!({
                "inputTokens": 30, "outputTokens": 12, "totalTokens": 42,
            }))
        );
    }

    #[test]
    fn invalid_cache_breakdown_does_not_hide_measured_totals() {
        let mut usage = Usage::default();
        usage.observe(&admit(5, "input"));
        usage.observe(&prepare("req", Some(0)));
        let sample = json!({
            "input_tokens": 2, "output_tokens": 0,
            "cache_read_input_tokens": u64::MAX, "cache_creation_input_tokens": 1,
        });
        assert_eq!(usage.observe(&measurement("req", 1, sample)), None);
        assert_eq!(
            usage.response(),
            Some(json!({
                "inputTokens": 2, "outputTokens": 0, "totalTokens": 2,
            }))
        );
    }
}
