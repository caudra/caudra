import { useState, type SubmitEvent } from "react"

import type { AgentView } from "@/store/messaging"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { useMailRequest, type MessagingProps } from "./model"

const LABELS = {
  pause: "Pause agent", resume: "Resume agent", retire: "Retire agent", reclaim: "Reclaim name",
}
const CONSEQUENCES = {
  pause: "New messages wait until you resume it. A run that has started still finishes.",
  resume: "The messages that waited come in now. They can start runs, which can cost money.",
  retire: "This cannot be undone. Nobody can write to its name after that. Keep the ID below if you want to use the name again.",
  reclaim: "Gives this agent the name of a retired one. Others have to add its new ID when they write to it.",
}
const FIELD = "grid min-w-0 gap-1 text-sm"

type Command = { action: keyof typeof LABELS; agent: AgentView }
export type AgentAction = { action: "create" } | { action: "edit"; agent: AgentView } | Command

export function agentChanged(agent: AgentView, agents: AgentView[]) {
  const latest = agents.find((known) => known.agent.id === agent.agent.id)
  return !latest || latest.agent.lifecycle !== agent.agent.lifecycle || latest.revision?.revision !== agent.revision?.revision || latest.alias?.alias !== agent.alias?.alias || latest.space !== agent.space
}

/** Asks before an agent is paused, resumed, retired or given a name. */
export function AgentCommand({ data, go, refresh, command, close }: MessagingProps & { command: Command; close: () => void }) {
  const request = useMailRequest()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const { action, agent } = command
  const id = agent.agent.id
  const stale = agentChanged(agent, data.agents)

  async function submit(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy || stale) return
    const form = new FormData(event.currentTarget)
    const alias = String(form.get("alias") ?? "").trim().replace(/^@/, "")
    setBusy(true)
    setError("")
    try {
      const body = action === "reclaim" ? { alias, old: String(form.get("old")).trim() } : undefined
      const updated = await request<AgentView>(`/api/agents/${encodeURIComponent(id)}/${action}`, body, "POST")
      refresh()
      close()
      go({ participant: action === "retire" ? undefined : updated.agent.id, session: undefined })
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason))
      refresh()
    } finally {
      setBusy(false)
    }
  }

  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent className="sm:max-w-lg" showCloseButton={!busy}>
      <DialogHeader>
        <DialogTitle>{LABELS[action]}</DialogTitle>
        <DialogDescription>{CONSEQUENCES[action]}</DialogDescription>
      </DialogHeader>
      <DialogBody>
        <form id="agent-editor" onSubmit={submit}>
          <fieldset className="min-w-0 space-y-3" disabled={busy || stale}>
            <p className="rounded-md bg-muted p-2 wrap-anywhere">{agent.alias && `@${agent.alias.alias} · `}<code>{id}</code></p>
            {action === "reclaim" && <>
              <label className={FIELD}>Retired name<Input name="alias" required /></label>
              <label className={FIELD}>Retired agent ID<Input name="old" placeholder="agt_…" required /></label>
            </>}
          </fieldset>
        </form>
      </DialogBody>
      {(error || stale) && <p role="alert" className="text-sm wrap-anywhere text-destructive">{stale ? "This agent changed. Close this and look at it again." : error}</p>}
      <DialogFooter>
        <Button type="button" variant="outline" disabled={busy} onClick={close}>Cancel</Button>
        <Button type="submit" form="agent-editor" disabled={busy || stale} variant={action === "retire" ? "destructive" : "default"}>{busy ? "Saving…" : LABELS[action]}</Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>
}
