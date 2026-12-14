Call ask_user when you need a user decision, including on a delegated task. If a teammate owns the question, let them ask it. Give 1–4 concise options, recommended option first. The user can also write a different answer.

Choose skip when this task can finish without a choice, including preferences for future work. Otherwise choose wait for the user to decide. Use use_first only when this task needs a choice and the first option is an allowed fallback after the response window (30 seconds, extended once by 30 seconds while typing). A preference is not permission.

The request returns immediately. Include independent work in the same batch when possible. Never poll or repeat the question.
