import type { TerminalInfo } from "@/terminal/api"
import { StatusPill } from "~/ui/status-pill"

const LOGIN_SHELL = "Login shell · "
const EXITED = "Exited"
const RUNNING = "Running"

/** What a terminal's row says under its label: its directory, and whether it runs a login shell. */
export function terminalMeta(terminal: TerminalInfo): string {
  return terminal.command === null ? `${LOGIN_SHELL}${terminal.cwd}` : terminal.cwd
}

export function TerminalStatePill({ terminal }: { terminal: TerminalInfo }) {
  return terminal.exited
    ? <StatusPill testID="terminal-state-exited" label={EXITED} tone="muted" />
    : <StatusPill testID="terminal-state-running" label={RUNNING} tone="ok" />
}
