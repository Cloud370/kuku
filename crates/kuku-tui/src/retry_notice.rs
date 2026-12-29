use crate::i18n::ui;
use kuku_client::{
    HistoryEntry, RetryFailureKind, RetryMetadata, RetryPhase, RetrySource, RetryStopReason,
};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::text::{cap, single_line};

const EXPLANATION_LIMIT: usize = 240;

pub(crate) fn history_metadata(entry: Option<&HistoryEntry>, kind: &str) -> RetryMetadata {
    let mut retry: RetryMetadata = entry
        .and_then(|entry| entry.details.get("retry"))
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default();
    if retry.source == RetrySource::Unknown {
        retry.source = source_for_kind(kind);
    }
    retry
}

pub(crate) fn live_recovery(event: &Value) -> RetryMetadata {
    serde_json::from_value(json!({
        "source":"model.recovery",
        "phase":"started",
        "attempt":event["attempt"],
        "max_attempts":event["max_attempts"],
        "reason":event["reason"],
        "from_request_id":event["from_request_id"],
        "to_request_id":event["to_request_id"],
    }))
    .unwrap_or_default()
}

pub(crate) fn banner(retry: &RetryMetadata, now: OffsetDateTime, can_interrupt: bool) -> String {
    let mut parts = vec![match decision(retry) {
        Some(false) => stopped_reason(retry),
        None => ui().service_retry().to_owned(),
        Some(true) if retry.source == RetrySource::Recovery => ui().service_recovery().to_owned(),
        Some(true) if retry.phase == RetryPhase::Waiting => {
            wait_label(retry, now).unwrap_or_else(|| ui().service_scheduled().to_owned())
        }
        Some(true) if retry.phase == RetryPhase::Started => ui().service_retrying().to_owned(),
        Some(true) => ui().service_auto().to_owned(),
    }];
    if let Some(attempt) = attempt_label(retry) {
        parts.push(attempt);
    }
    if can_interrupt && decision(retry) == Some(true) {
        parts.push(ui().service_esc().to_owned());
    }
    parts.join(" · ")
}

pub(crate) fn detail(retry: &RetryMetadata) -> String {
    let explanation = retry
        .message
        .as_deref()
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(safe)
        .unwrap_or_else(|| reason(retry));
    let mut parts = vec![explanation];
    if let Some(status) = retry.status {
        parts.push(format!("HTTP {status}"));
    }
    parts.join(" · ")
}

pub(crate) fn history_text(retry: &RetryMetadata, include_detail: bool) -> String {
    let state = match decision(retry) {
        Some(false) => stopped_reason(retry),
        None => ui().service_retry().to_owned(),
        Some(true) if retry.source == RetrySource::Recovery => ui().service_recovery().to_owned(),
        Some(true) if retry.phase == RetryPhase::Waiting => ui().service_scheduled().to_owned(),
        Some(true) if retry.phase == RetryPhase::Started => ui().service_retrying().to_owned(),
        Some(true) => ui().service_decision().to_owned(),
    };
    let mut parts = vec![state];
    if let Some(attempt) = attempt_label(retry) {
        parts.push(attempt);
    }
    if include_detail {
        parts.push(detail(retry));
    } else if let Some(status) = retry.status {
        parts.push(format!("HTTP {status}"));
    }
    parts.join(" · ")
}

pub(crate) fn model_error_title(code: Option<&str>) -> &'static str {
    match code {
        Some("authentication") => ui().service_authentication(),
        Some("permission_denied") => ui().service_permission(),
        Some("quota_exhausted") => ui().service_quota(),
        Some("context_too_large") => ui().service_context(),
        Some("rate_limited") => ui().setup_limited(),
        Some("provider_unavailable") => ui().service_provider(),
        Some("transport") => ui().service_transport(),
        Some("timeout") => ui().service_timeout(),
        Some("invalid_request") => ui().service_invalid_request(),
        Some("invalid_response") => ui().service_invalid_reply(),
        Some("internal") => ui().shell_failed(),
        _ => ui().service_execution(),
    }
}

pub(crate) fn model_error_hint(code: Option<&str>) -> &'static str {
    match code {
        Some("authentication") => ui().service_credentials(),
        Some("permission_denied") => ui().service_check_access(),
        Some("quota_exhausted") => ui().service_check_quota(),
        Some("context_too_large") => ui().service_reduce(),
        Some("rate_limited" | "provider_unavailable" | "transport" | "timeout") => {
            ui().service_network()
        }
        _ => ui().service_resume(),
    }
}

pub(crate) fn decision(retry: &RetryMetadata) -> Option<bool> {
    retry
        .will_retry
        .or_else(|| (retry.phase == RetryPhase::Started).then_some(true))
}

fn source_for_kind(kind: &str) -> RetrySource {
    match kind {
        "runtime.model_retry" => RetrySource::Provider,
        "model.recovery" => RetrySource::Recovery,
        _ => RetrySource::Unknown,
    }
}

fn reason(retry: &RetryMetadata) -> String {
    match retry.source {
        RetrySource::Recovery => match retry.reason.as_deref() {
            Some("length" | "max_tokens" | "max_output_tokens") => ui().setup_limit().to_owned(),
            Some("incomplete") => ui().service_incomplete().to_owned(),
            Some("invalid_response") => ui().service_bad_reply().to_owned(),
            Some("content_filter" | "refusal") => ui().service_filtered().to_owned(),
            _ => ui().service_response().to_owned(),
        },
        RetrySource::Provider => match retry.failed_kind {
            Some(RetryFailureKind::Authentication) => ui().service_auth_failed().to_owned(),
            Some(RetryFailureKind::PermissionDenied) => ui().service_permission().to_owned(),
            Some(RetryFailureKind::QuotaExhausted) => ui().service_quota().to_owned(),
            Some(RetryFailureKind::ContextTooLarge) => ui().service_context().to_owned(),
            Some(RetryFailureKind::InvalidRequest) => ui().service_invalid_request().to_owned(),
            Some(RetryFailureKind::InvalidResponse) => ui().service_bad_response().to_owned(),
            Some(RetryFailureKind::RateLimited) => ui().setup_limited().to_owned(),
            Some(RetryFailureKind::Timeout) => ui().service_timeout().to_owned(),
            Some(RetryFailureKind::ProviderUnavailable) => ui().service_provider().to_owned(),
            Some(RetryFailureKind::Transport) => ui().service_transport().to_owned(),
            Some(RetryFailureKind::Internal | RetryFailureKind::Unknown) | None => {
                ui().shell_failed().to_owned()
            }
        },
        RetrySource::Unknown => ui().service_auto().to_owned(),
    }
}

fn stop_reason(reason: Option<RetryStopReason>) -> &'static str {
    match reason {
        Some(RetryStopReason::NonRetryable) => ui().service_non_retry(),
        Some(RetryStopReason::AttemptLimit) => ui().service_attempts(),
        Some(RetryStopReason::RequestBudget) => ui().service_budget(),
        Some(RetryStopReason::Disabled) => ui().service_disabled(),
        Some(RetryStopReason::StreamStarted) => ui().service_started(),
        Some(RetryStopReason::Unknown) | None => ui().service_no_retry(),
    }
}

fn stopped_reason(retry: &RetryMetadata) -> String {
    if retry.stop_reason == Some(RetryStopReason::StreamStarted) {
        ui().service_no_stream_retry().to_owned()
    } else {
        ui().service_no_auto(stop_reason(retry.stop_reason))
    }
}

fn attempt_label(retry: &RetryMetadata) -> Option<String> {
    let attempt = retry.attempt?;
    Some(match retry.max_attempts {
        Some(maximum) => ui().service_attempt_limit(attempt.to_string(), maximum.to_string()),
        None => ui().service_attempt(attempt.to_string()),
    })
}

fn wait_label(retry: &RetryMetadata, now: OffsetDateTime) -> Option<String> {
    let delay_ms = retry.delay_ms?;
    let scheduled_ms = delay_ms.saturating_add(999) / 1_000;
    let (label, seconds) = match retry.ts.as_deref().and_then(parse_timestamp) {
        Some(timestamp) => {
            let elapsed_ms = now
                .unix_timestamp_nanos()
                .saturating_sub(timestamp.unix_timestamp_nanos())
                .max(0)
                / 1_000_000;
            let elapsed_ms = u64::try_from(elapsed_ms).unwrap_or(u64::MAX);
            let remaining_ms = delay_ms.saturating_sub(elapsed_ms);
            if remaining_ms == 0 {
                return Some(ui().service_due().to_owned());
            }
            (
                ui().service_countdown(),
                remaining_ms.saturating_add(999) / 1_000,
            )
        }
        None => (ui().service_wait_time(), scheduled_ms),
    };
    Some(format!("{label} {seconds}s"))
}

fn parse_timestamp(timestamp: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(timestamp, &Rfc3339).ok()
}

fn safe(text: &str) -> String {
    let text = single_line(text);
    cap(&text, EXPLANATION_LIMIT).to_owned()
}

#[cfg(test)]
mod tests {
    use kuku_client::{RetryFailureKind, RetryPhase, RetrySource};
    use time::OffsetDateTime;

    use super::{banner, detail, history_text, live_recovery, model_error_hint};
    use kuku_client::{RetryMetadata, RetryStopReason};

    fn timestamp(text: &str) -> OffsetDateTime {
        OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).unwrap()
    }

    #[test]
    fn waiting_countdown_uses_event_timestamp_and_scheduled_delay() {
        let retry = RetryMetadata {
            source: RetrySource::Provider,
            phase: RetryPhase::Waiting,
            attempt: Some(2),
            max_attempts: Some(4),
            failed_kind: Some(RetryFailureKind::RateLimited),
            delay_ms: Some(5_000),
            ts: Some("2025-01-01T00:00:00Z".into()),
            will_retry: Some(true),
            ..RetryMetadata::default()
        };
        assert!(banner(&retry, timestamp("2025-01-01T00:00:00Z"), true).contains("Retry in 5s"));
        assert!(banner(&retry, timestamp("2025-01-01T00:00:03Z"), true).contains("Retry in 2s"));
        let missing_timestamp = RetryMetadata {
            ts: None,
            ..retry.clone()
        };
        assert!(
            banner(&missing_timestamp, timestamp("2025-01-01T00:00:00Z"), true)
                .contains("Scheduled wait 5s")
        );
        let due = banner(&retry, timestamp("2025-01-01T00:00:08Z"), true);
        assert!(due.contains("Retry due"));
        assert!(!due.contains("Retry in 0s"));
    }

    #[test]
    fn compact_waiting_banner_keeps_progress_ahead_of_long_unicode_message() {
        let message = "服务暂时不可用，请检查网络连接并等待重试。".repeat(30);
        let retry = RetryMetadata {
            source: RetrySource::Provider,
            phase: RetryPhase::Waiting,
            attempt: Some(2),
            max_attempts: Some(4),
            failed_kind: Some(RetryFailureKind::ProviderUnavailable),
            delay_ms: Some(5_000),
            ts: Some("2025-01-01T00:00:00Z".into()),
            will_retry: Some(true),
            status: Some(429),
            message: Some(message),
            ..RetryMetadata::default()
        };

        let summary = banner(&retry, timestamp("2025-01-01T00:00:03Z"), true);
        assert_eq!("Retry in 2s · attempt 2/4 · Esc stop", summary);
        assert_eq!(
            "Retry in 2s · attempt 2/4",
            banner(&retry, timestamp("2025-01-01T00:00:03Z"), false)
        );
        assert!(!summary.contains("服务"));
        let diagnostic = detail(&retry);
        assert!(diagnostic.contains("服务暂时不可用"));
        assert!(diagnostic.contains("HTTP 429"));
        assert!(!diagnostic.contains("Provider unavailable"));
        assert!(!diagnostic.contains("then Continue"));
        let fallback = RetryMetadata {
            message: None,
            status: None,
            ..retry.clone()
        };
        assert_eq!("Provider unavailable", detail(&fallback));
    }

    #[test]
    fn retry_history_is_durable_and_stopped_reasons_are_explicit() {
        let stopped = RetryMetadata {
            source: RetrySource::Provider,
            phase: RetryPhase::Stopped,
            attempt: Some(3),
            failed_kind: Some(RetryFailureKind::Transport),
            will_retry: Some(false),
            stop_reason: Some(RetryStopReason::StreamStarted),
            ..RetryMetadata::default()
        };
        let text = history_text(&stopped, true);
        assert!(text.contains("Reply already started; no automatic retry"));
        assert!(!text.contains("Esc stop"));
        assert!(!text.contains("currently retrying"));
    }

    #[test]
    fn recovery_keeps_its_attempt_semantics_and_request_ids() {
        let retry = live_recovery(&serde_json::json!({
            "attempt":2,"max_attempts":3,"reason":"length",
            "from_request_id":"failed","to_request_id":"recovered"
        }));
        assert_eq!(RetrySource::Recovery, retry.source);
        assert_eq!(RetryPhase::Started, retry.phase);
        assert_eq!(Some(2), retry.attempt);
        assert_eq!(Some(3), retry.max_attempts);
        assert_eq!(Some("failed"), retry.from_request_id.as_deref());
        assert_eq!(Some("recovered"), retry.to_request_id.as_deref());
    }

    #[test]
    fn unknown_phase_without_decision_does_not_claim_retry_or_offer_stop() {
        let retry = RetryMetadata {
            source: RetrySource::Provider,
            phase: RetryPhase::Unknown,
            attempt: Some(3),
            ..RetryMetadata::default()
        };
        let text = banner(&retry, timestamp("2025-01-01T00:00:00Z"), true);
        assert!(text.contains("Retry decision recorded"));
        assert!(!text.contains("Esc stop"));
        assert!(!text.contains("Retry in"));
    }

    #[test]
    fn auth_and_quota_hints_do_not_suggest_continue() {
        assert!(model_error_hint(Some("authentication")).contains("/model"));
        assert!(!model_error_hint(Some("authentication")).contains("/continue"));
        assert!(!model_error_hint(Some("quota_exhausted")).contains("/continue"));
        assert!(model_error_hint(Some("unknown")).contains("Continue"));
    }
}
