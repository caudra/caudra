import { nodeOf, SELF_NODE } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { terminalKey, useApp } from "@/store"
import type { TerminalInfo } from "@/terminal/api"
import { progressLabel } from "@/terminal/signals"
import { progressTone } from "~/terminal/progress"
import { StatusPill } from "~/ui/status-pill"

const LOGIN_SHELL = "Login shell · "
const EXITED = "Exited"
const RUNNING = "Running"
const MACHINE_SEPARATOR = " · "

/** What a terminal's row says under its label: its directory, and whether it runs a login shell. */
export function terminalMeta(terminal: TerminalInfo): string {
  return terminal.command === null ? `${LOGIN_SHELL}${terminal.cwd}` : terminal.cwd
}

/** [`terminalMeta`], led by the terminal's machine once the server links
 * `remotes`, the server's own by `serverName`. */
export function terminalPlace(terminal: TerminalInfo, remotes: readonly LinkedNode[], serverName: string): string {
  if (remotes.length === 0) return terminalMeta(terminal)
  const node = nodeOf(terminal)
  const machine = node === SELF_NODE ? serverName : remotes.find((remote) => remote.id === node)?.label
  return [machine, terminalMeta(terminal)].filter(Boolean).join(MACHINE_SEPARATOR)
}

/** Whether a terminal runs, and while it does, the progress its program last reported. */
export function TerminalPills({ terminal }: { terminal: TerminalInfo }) {
  const progress = useApp((state) => state.terminalStatus[terminalKey(terminal.id, nodeOf(terminal))]?.progress ?? null)
  if (terminal.exited) return <StatusPill testID="terminal-state-exited" label={EXITED} tone="muted" />
  return (
    <>
      <StatusPill testID="terminal-state-running" label={RUNNING} tone="ok" />
      {progress && <StatusPill testID="terminal-progress-pill" label={progressLabel(progress)} tone={progressTone(progress)} />}
    </>
  )
}
