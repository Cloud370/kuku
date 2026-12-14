jobs-title = Background jobs
jobs-all = All Agents
jobs-empty = No jobs in this session
jobs-owner-empty = No jobs for this Agent
jobs-active = { $count ->
    [one] One running
    *[other] { $count } running
    }
job-running = Running
job-done = Completed
job-failed = Failed
job-interrupted = Interrupted
job-cancelled = Cancelled
job-expired = Timed out
job-cancelling = Cancelling…
job-exit = Exit code { $code }
job-signal = Stopped by signal { $signal }
job-cleanup = Cleanup unconfirmed. Check the process and files before continuing.
job-no-output = No retained output
job-awaiting-output = No output yet
job-output-failed = Output could not be saved.
job-truncated = Partial output saved
job-cancel-title = Cancel { $id } for { $agent }?
job-cancel-effects = Files already written stay on disk. Other jobs continue.
job-keep = Keep running
job-cancel = Cancel job
job-review = Review cleanup
job-pause = Keep paused
job-continue = Continue after review
job-changed = The job changed. Check its current state before acting.
job-limit = Time limit { $duration }
job-output-stats = { $bytes } bytes · last output { $age } ago
job-console = Console
job-output = Output
