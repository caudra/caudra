import { useEffect, useRef, useState } from "react"
import { WrenchIcon } from "lucide-react"

import type { AppTool, CallOutcome, Confirmation, ConfirmRequest } from "@/apps/api"
import { errorKindText } from "@/apps/text"
import { errorMessage } from "@/lib/error-message"
import { useApp } from "@/store"
import { runTool } from "#web/apps/bridge"
import { ConfirmDialog } from "#web/apps/confirm-dialog"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Label } from "#web/components/ui/label"
import { Textarea } from "#web/components/ui/textarea"

export const NO_TOOLS = "This app has no tools."
export const RUN = "Run"
export const RUN_TOOL = "Run tool"
export const RUNNING = "Running…"
export const CLOSE = "Close"
export const INPUT = "Input (JSON)"
export const READ_ONLY = "Read-only"
export const WRITES = "Writes"
export const DESTRUCTIVE = "Destructive"
const EMPTY_INPUT = "{}"

export function invalidJson(message: string): string {
  return `Not valid JSON: ${message}`
}

/** The text's JSON, or why it is none. */
function parsed(text: string): { value: unknown } | { error: string } {
  try {
    return { value: JSON.parse(text) as unknown }
  } catch (error) {
    return { error: invalidJson(errorMessage(error)) }
  }
}

type Ask = { request: ConfirmRequest; answer: (confirmation: Confirmation | null) => void }
type Call = { state: "idle" } | { state: "running" } | { state: "done"; outcome: CallOutcome } | { state: "failed"; message: string }

/** Calls `tool` with input the user writes as JSON, asking first as the app's UI would for a tool that writes. */
function RunForm({ app, revision, tool, changed }: { app: string; revision: string; tool: string; changed: () => void }) {
  const api = useApp((state) => state.appsApi)
  const [text, setText] = useState(EMPTY_INPUT)
  const [call, setCall] = useState<Call>({ state: "idle" })
  const [ask, setAsk] = useState<Ask | null>(null)
  const cancel = useRef<AbortController | null>(null)
  const input = parsed(text)
  const fieldId = `app-tool-input-${tool}`
  useEffect(() => () => cancel.current?.abort(), [])

  const confirm = (request: ConfirmRequest, signal: AbortSignal) =>
    new Promise<Confirmation | null>((resolve) => {
      const answer = (confirmation: Confirmation | null) => {
        setAsk(null)
        resolve(confirmation)
      }
      signal.addEventListener("abort", () => answer(null), { once: true })
      setAsk({ request, answer })
    })
  const run = () => {
    if (!("value" in input)) return
    cancel.current?.abort()
    const controller = new AbortController()
    cancel.current = controller
    setCall({ state: "running" })
    runTool({ api, app, revision, confirm, changed }, tool, input.value, controller.signal).then(
      (outcome) => setCall({ state: "done", outcome }),
      (error: unknown) => setCall({ state: "failed", message: errorMessage(error) })
    )
  }

  return (
    <div className="mt-2 flex flex-col gap-2" data-testid="tool-run">
      <Label htmlFor={fieldId}>{INPUT}</Label>
      <Textarea
        id={fieldId}
        value={text}
        onChange={(event) => setText(event.target.value)}
        spellCheck={false}
        aria-invalid={"error" in input}
        className="min-h-24 font-mono text-xs"
        data-testid="tool-input"
      />
      {"error" in input && <p className="text-xs text-destructive" role="alert">{input.error}</p>}
      <Button size="sm" className="self-start pointer-coarse:min-h-11" disabled={"error" in input || call.state === "running"} onClick={run} data-testid="tool-run-button">
        {call.state === "running" ? RUNNING : RUN_TOOL}
      </Button>
      {call.state === "failed" && <Notice tone="danger" role="alert">{call.message}</Notice>}
      {call.state === "done" &&
        (call.outcome.ok ? (
          <div data-testid="tool-result">
            <JsonTree value={call.outcome.value} />
          </div>
        ) : (
          <Notice tone="danger" role="alert" data-testid="tool-error">
            <span className="font-medium">{errorKindText(call.outcome.error.kind)}</span>
            <span className="whitespace-pre-wrap">{call.outcome.error.message}</span>
          </Notice>
        ))}
      {ask && <ConfirmDialog app={app} request={ask.request} answer={ask.answer} />}
    </div>
  )
}

function ToolCard({ app, revision, tool, changed }: { app: string; revision: string; tool: AppTool; changed: () => void }) {
  const [open, setOpen] = useState(false)
  return (
    <ListCard
      icon={WrenchIcon}
      title={tool.name}
      pills={
        <>
          {tool.read_only ? <StatusPill size="sm" tone="ok" label={READ_ONLY} /> : <StatusPill size="sm" tone="warn" label={WRITES} />}
          {tool.destructive && <StatusPill size="sm" tone="error" label={DESTRUCTIVE} />}
        </>
      }
      meta={tool.description && <span className="break-words">{tool.description}</span>}
      aside={
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" aria-expanded={open} onClick={() => setOpen(!open)} data-testid="tool-toggle">
          {open ? CLOSE : RUN}
        </Button>
      }
      data-testid="tool"
      data-tool={tool.name}
    >
      {open && <RunForm app={app} revision={revision} tool={tool.name} changed={changed} />}
    </ListCard>
  )
}

/** The app's tools, each with what it may do and a form that runs it. */
export function ToolsSection({ app, revision, tools, changed }: { app: string; revision: string; tools: AppTool[]; changed: () => void }) {
  if (tools.length === 0) return <EmptyState compact>{NO_TOOLS}</EmptyState>
  return (
    <ul className="flex flex-col gap-2" data-testid="app-tools">
      {tools.map((tool) => <ToolCard key={tool.name} app={app} revision={revision} tool={tool} changed={changed} />)}
    </ul>
  )
}
