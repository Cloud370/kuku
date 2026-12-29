//! Actions depend on typed failure codes. Diagnostics are data, never UI input.
use crate::{
    i18n::ui,
    text::{cap, single_line},
};
use kuku_client::Error;

pub(crate) fn explanation(error: &Error) -> &'static str {
    let l = ui();
    match error.code() {
        Some("job_not_found") => l.job_unavailable(),
        Some("job_not_active") => l.job_not_active(),
        Some("output_unavailable") => l.output_unavailable(),
        Some("permission_denied") => l.permission_denied(),
        Some("session_not_found") => l.session_missing(),
        Some("reply_not_pending" | "question_not_pending") => l.reply_settled(),
        Some("session_locked") => l.session_busy(),
        Some("session_creation_conflict") => l.session_conflict(),
        Some("command_conflict") => l.command_conflict(),
        Some("input_not_queued") => l.queue_changed(),
        Some("execution_not_active") => l.execution_done(),
        Some("output_quota_exceeded") => l.output_full(),
        Some("job_cleanup_review_required") => l.job_needs_review(),
        Some("session_job_cleanup_incomplete") => l.job_incomplete(),
        Some("interrupted_open_tool") => l.tool_interrupted(),
        Some("model_configuration") => l.model_config_error(),
        Some("invalid_request" | "invalid_selection") => l.service_request(),
        Some("not_found") => l.resource_missing(),
        _ => match error {
            Error::Transport(_) | Error::Local(kuku_client::local::LocalError::Transport(_)) => {
                l.service_offline()
            }
            Error::ObservationEnded => l.service_ended(),
            Error::PendingConflict(_) => l.command_conflict(),
            Error::Io(_) | Error::Local(kuku_client::local::LocalError::Io(_)) => {
                l.service_storage()
            }
            Error::HttpStatus(401 | 403)
            | Error::Service {
                status: 401 | 403, ..
            } => l.service_auth(),
            Error::Protocol(_) | Error::HttpStatus(_) => l.service_invalid(),
            _ => l.service_failed(),
        },
    }
}

pub(crate) fn diagnostic(error: &Error) -> String {
    match error {
        // Transport failures can contain request URLs. Expose only structured
        // metadata for remote responses, except for fixed service messages.
        Error::Service {
            code,
            status,
            error_message,
            parameters,
        } => {
            let mut detail = format!("HTTP {status} · {}", single_line(cap(code, 80)));
            if code == "job_not_found" {
                for name in ["agent", "job_id"] {
                    if let Some(value) = parameters.get(name) {
                        detail.push_str(&format!(" · {name}={}", single_line(cap(value, 96))));
                    }
                }
            }
            if matches!(
                code.as_str(),
                "job_not_found" | "job_not_active" | "output_unavailable"
            ) {
                detail.push_str(&format!(" · {}", single_line(cap(error_message, 256))));
            }
            detail
        }
        Error::HttpStatus(code) => format!("HTTP {code}"),
        Error::Io(io) => single_line(cap(&io.to_string(), 256)),
        Error::Protocol(message) => single_line(cap(message, 256)),
        _ => ui().service_no_details().into(),
    }
}

/// UI text for a failed operation. Local option errors carry field information.
pub(crate) fn message(error: &Error) -> String {
    match error {
        Error::Options(value) => single_line(cap(value, 512)),
        _ => explanation(error).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codes_drive_actions_and_untrusted_diagnostics_stay_out_of_feedback() {
        let mut error = Error::Service {
            code: "session_locked".into(),
            status: 409,
            error_message: "permission denied\nhttp://user:pw@private.invalid".into(),
            parameters: Default::default(),
        };
        assert_eq!(message(&error), ui().session_busy());
        assert!(!diagnostic(&error).contains("pw"));
        if let Error::Service { code, .. } = &mut error {
            *code = "unknown".into();
        }
        assert_eq!(message(&error), ui().service_failed());
        assert_eq!(diagnostic(&error), "HTTP 409 · unknown");
    }
}
