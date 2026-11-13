import { formatElapsed } from "@/chat/clock"
import { Markdown } from "@/chat/markdown"
import { ChildControls } from "@/chat/subagent-card"
import { JsonTree } from "@/chat/tools/bodies/json-tree"
import { Details, Entries, type BodyProps, type OutputOf } from "@/chat/tools/bodies/kit"
import { Badge } from "@/components/ui/badge"
import { TaskLink } from "@/orchestration/task-link"

const TODO_MARKS = {
  completed: "✓",
  in_progress: "◐",
  pending: "○",
  cancelled: "○",
} as const
const ACTIVE_TASKS = new Set(["queued", "running", "cancelling"])

export function TodoBody({ value }: BodyProps<OutputOf<"TodoList">>) {
  return (
    <Entries entries={value} list="ol" className="flex flex-col gap-2">
      {(todo, index) => (
        <li key={index} data-status={todo.status} className="flex gap-2">
          <span aria-label={todo.status}>{TODO_MARKS[todo.status]}</span>
          <span className={todo.status === "completed" || todo.status === "cancelled" ? "text-muted-foreground line-through" : ""}>{todo.content}</span>
          <span className="ml-auto text-muted-foreground">{todo.priority}</span>
        </li>
      )}
    </Entries>
  )
}

export function TasksBody({ value }: BodyProps<OutputOf<"Tasks">>) {
  if (value.length === 0) return <p>No tasks.</p>
  return (
    <Entries entries={value}>
      {(task) => (
        <section key={task.invocation_id} className="flex flex-col gap-2 rounded border p-2">
          <TaskLink taskId={task.task_id} />
          <div className="flex justify-between">
            <span>{task.label}</span>
            <Badge variant="secondary">{task.state}</Badge>
          </div>
          <p className="font-mono text-muted-foreground">
            {task.task_id} · {task.root_call_id}
          </p>
          {task.duration_ms !== undefined && <p>{formatElapsed(task.duration_ms)}</p>}
          {task.result_preview && <Markdown text={task.result_preview} />}
          {task.reports?.map((report, index) => (
            <Markdown key={index} text={report} />
          ))}
          {task.output_ref && (
            <p>
              Output · {task.output_ref.line_count} lines · {task.output_ref.id}
            </p>
          )}
          <ChildControls id={task.task_id} kind={task.kind === "shell" ? "task" : "subagent"} active={ACTIVE_TASKS.has(task.state)} background={task.background} />
        </section>
      )}
    </Entries>
  )
}

export function WorkflowBody({ value }: BodyProps<OutputOf<"WorkflowRun">>) {
  return (
    <>
      <TaskLink taskId={`workflow:${value.run_id}`} />
      <div className="flex justify-between gap-2">
        <h4 className="font-medium">{value.display_name}</h4>
        <Badge variant={value.status === "failed" ? "destructive" : "secondary"}>{value.status}</Badge>
      </div>
      <p>
        {value.usage.agents_admitted} / {value.agent_budget} agents · {value.usage.tokens_used.toLocaleString()} tokens
      </p>
      <ol className="flex flex-wrap gap-2">
        {value.phases.map((phase) => (
          <li key={phase} className={phase === value.phase ? "font-medium text-primary" : "text-muted-foreground"}>
            {value.phase_history.some((entry) => entry.title === phase) ? "✓ " : "○ "}
            {phase}
          </li>
        ))}
      </ol>
      {value.pause_message && <p>{value.pause_message}</p>}
      {value.error && <p className="text-destructive">{value.error}</p>}
      <Entries entries={value.logs}>{(log, index) => <p key={index}>{log.message}</p>}</Entries>
      {value.result_preview && <Markdown text={value.result_preview} />}
      {value.roster.length > 0 && (
        <Details title="Agents">
          <JsonTree value={value.roster} />
        </Details>
      )}
    </>
  )
}

export function PeersBody({ value }: BodyProps<OutputOf<"Peers">>) {
  return (
    <>
      <h4>{value.kind}</h4>
      <JsonTree value={value} />
    </>
  )
}
