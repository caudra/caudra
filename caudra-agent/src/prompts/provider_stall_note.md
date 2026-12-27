<system-reminder>
# Task waiting for its model provider

Task {task_id} gets no answers: {headline} ({model}).{reset} It runs in the background now and goes on by itself once the provider answers.

- If its result can wait, carry on with other work or end your turn.
- If it cannot, stop it with `task_control` action `cancel` and task_id `{task_id}`, then start a new task on another model. The cancelled task would keep its model if you continued it.

The user sees this too, and may move the task to another model.
</system-reminder>
