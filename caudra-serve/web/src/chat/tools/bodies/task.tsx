import { ACTIVE_TASKS } from "@/acp/tasks"
import { formatElapsed } from "@/chat/clock"
import { Markdown } from "#web/chat/markdown"
import { ChildControls } from "#web/chat/subagent-card"
import { TodoRow } from "#web/chat/todos/row"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { Details, Entries, type BodyProps, type OutputOf } from "#web/chat/tools/bodies/kit"
import { TaskLink } from "#web/orchestration/task-link"
import { CommissionCard } from "#web/watch/commission-card"

export function TodoBody({ value }: BodyProps<OutputOf<"TodoList">>) {
  return (
    <Entries entries={value} list="ol" className="flex flex-col gap-1">
      {(todo, index) => <TodoRow key={index} todo={todo} />}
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
          <div className="flex justify-between gap-2">
            <span>{task.label}</span>
            <span className="text-muted-foreground">{task.state}</span>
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
              Output · {task.output_ref.line_count} lines · <span className="font-mono text-muted-foreground">{task.output_ref.id}</span>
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
        <span className={value.status === "failed" ? "text-destructive" : "text-muted-foreground"}>{value.status}</span>
      </div>
      <p>
        {value.usage.agents_admitted} / {value.agent_budget} agents · {value.usage.tokens_used.toLocaleString()} tokens
      </p>
      <ol className="flex flex-wrap gap-2">
        {value.phases.map((phase) => (
          <li key={phase} className={phase === value.phase ? "font-medium" : "text-muted-foreground"}>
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
  if (value.kind === "commission") return <CommissionCard id={value.commission.id} saw={value.commission} notes={value.notes} />
  if (value.kind === "commissions") {
    if (value.commissions.length === 0) return <p>No commissions.</p>
    return <Entries entries={value.commissions}>{(commission) => <CommissionCard key={commission.id} id={commission.id} saw={commission} />}</Entries>
  }
  return (
    <>
      <h4>{value.kind}</h4>
      <JsonTree value={value} />
    </>
  )
}
