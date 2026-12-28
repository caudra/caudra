import { useEffect, useRef, useState } from "react"
import { CopyIcon, FileDownIcon, LoaderCircleIcon, SquareTerminalIcon, XIcon } from "lucide-react"
import { toast } from "sonner"

import type { Computer, TaskOutput } from "@/computers/api"
import { CANCEL_TASK, CANCEL_TASK_DETAIL, cancelTaskTitle, DISMISS, KEEP_COPY, NO_TASK_OUTPUT, SAVE_FILES, TASK_GONE, TASK_RUNNING, TASK_TRUNCATED, taskLatest, taskOutputLabel, taskState, type LaunchedTask } from "@/computers/launches"
import type { NodeId } from "@/lib/node"
import { isComputerRefusal, useApp } from "@/store"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { ListCard, RowMenu } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { ResourceActions } from "#web/hub-provider-accounts/providers-page"
import { ItemPlace } from "#web/spaces/page-scope"
import { KeepDialogs, type KeepDialog } from "./copy-dialog"
import { actionsFor, sentence } from "./parts"

const POLL_MS = 1000
/** The reason the node gives once it no longer holds a task: a refused request, as `UNKNOWN_JOB` in
 * `caudra-serve/src/computers/launches.rs` is. */
const GONE_REASON = "invalid"

/** How a task's output read: what it said so far, that the node no longer holds it, or why the last read failed. */
type Read = { state: "output"; output: TaskOutput } | { state: "gone" } | { state: "failed"; error: string }

/** Reads task `id`'s output each second until it finishes or the node no longer holds it. A node lists the computer
 * before it holds the task, so a task it does not know is gone only once its computer is not `listed` either. */
function useTaskOutput(node: NodeId, id: string, listed: boolean) {
  const readTask = useApp((state) => state.readComputerTask)
  const [read, setRead] = useState<Read | null>(null)
  const settled = read?.state === "gone" || (read?.state === "output" && read.output.finished)
  const present = useRef(listed)
  useEffect(() => { present.current = listed }, [listed])
  useEffect(() => {
    if (settled) return
    let current = true
    let timer: ReturnType<typeof setTimeout> | undefined
    const poll = async () => {
      const starting = present.current
      const answer = await readTask(node, id, false)
      if (!current) return
      if (!isComputerRefusal(answer)) setRead({ state: "output", output: answer })
      else if (answer.reason !== GONE_REASON) setRead({ state: "failed", error: sentence(answer.error) })
      else if (!starting) setRead({ state: "gone" })
      timer = setTimeout(() => void poll(), POLL_MS)
    }
    void poll()
    return () => {
      current = false
      clearTimeout(timer)
    }
  }, [readTask, node, id, settled])
  return { read, settled, show: (output: TaskOutput) => setRead({ state: "output", output }) }
}

/** A command a disposable computer runs until it exits: how it stands, its output as it comes, cancelling it after
 * asking, and keeping its files or a copy while it runs. Once it ended, its output stays until dismissed. */
export function TaskCard({ node, task, computer }: { node: NodeId; task: LaunchedTask; computer: Computer | undefined }) {
  const readTask = useApp((state) => state.readComputerTask)
  const dismiss = useApp((state) => state.dismissComputerTask)
  const { read, settled, show } = useTaskOutput(node, task.id, computer !== undefined)
  const [asking, setAsking] = useState(false)
  const [cancelling, setCancelling] = useState(false)
  const [keeping, setKeeping] = useState<KeepDialog | null>(null)
  const output = read?.state === "output" ? read.output : null
  const { label, tone } = output || read?.state === "gone" ? taskState(output) : { label: TASK_RUNNING, tone: "busy" as const }
  const running = !settled && computer !== undefined
  const cancel = async () => {
    setCancelling(true)
    const answer = await readTask(node, task.id, true)
    setCancelling(false)
    if (!isComputerRefusal(answer)) show(answer)
    else toast.error(sentence(answer.error))
  }
  return (
    <ListCard
      icon={SquareTerminalIcon}
      title={task.name}
      pills={
        <>
          <StatusPill size="sm" tone={tone} label={label} live={tone === "busy"} data-testid="task-state" data-state={read?.state === "output" ? (output?.finished ? "finished" : "running") : (read?.state ?? "reading")} />
          <ItemPlace kind="computer" id={task.id} />
          <ResourceActions>
            {running && (
              <ConfirmAction title={cancelTaskTitle(task.name)} detail={CANCEL_TASK_DETAIL} confirm={CANCEL_TASK} open={asking} onOpenChange={setAsking} onConfirm={() => void cancel()} testId="task-cancel-confirm">
                <Button size="sm" variant="outline" disabled={cancelling} aria-busy={cancelling} className="pointer-coarse:min-h-11" data-testid="task-cancel">
                  {cancelling ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <XIcon aria-hidden />}
                  {CANCEL_TASK}
                </Button>
              </ConfirmAction>
            )}
            {running && (
              <RowMenu label={actionsFor(task.name)} testId="task-menu" actions={[
                { label: SAVE_FILES, icon: FileDownIcon, movesFocus: true, onSelect: () => setKeeping("save"), testId: "task-save-files" },
                { label: KEEP_COPY, icon: CopyIcon, movesFocus: true, onSelect: () => setKeeping("keep"), testId: "task-keep" },
              ]} />
            )}
            {settled && (
              <Button size="sm" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => dismiss(node, task.id)} data-testid="task-dismiss">
                {DISMISS}
              </Button>
            )}
          </ResourceActions>
        </>
      }
      meta={
        <span className="flex flex-wrap gap-x-3 gap-y-0.5">
          {task.command && <code className="break-all">{task.command}</code>}
          {task.deadline !== null && !settled && <span>{taskLatest(task.deadline)}</span>}
        </span>
      }
      data-testid="task-row"
      data-computer={task.name}
    >
      {read?.state === "gone" && <Notice tone="info" className="mt-2">{TASK_GONE}</Notice>}
      {read?.state === "failed" && <Notice tone="danger" role="alert" className="mt-2">{read.error}</Notice>}
      {output && (
        <div className="mt-2 flex flex-col gap-1">
          {output.error && <Notice tone="warning">{sentence(output.error)}</Notice>}
          {output.truncated && <span className="text-xs text-muted-foreground">{TASK_TRUNCATED}</span>}
          <pre className="max-h-72 overflow-auto rounded-lg border bg-muted/40 p-3 font-mono text-xs whitespace-pre-wrap break-all" tabIndex={0} aria-label={taskOutputLabel(task.name)} data-testid="task-output">
            {output.output === "" ? NO_TASK_OUTPUT : output.output}
          </pre>
        </div>
      )}
      {computer && <KeepDialogs node={node} computer={computer} open={keeping} close={() => setKeeping(null)} />}
    </ListCard>
  )
}
