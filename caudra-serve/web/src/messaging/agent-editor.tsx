import { useState, type SubmitEvent } from "react"

import { bareMemberships } from "@/spaces/names"
import type { AgentDefinition, AgentView } from "@/store/messaging"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { SELECT } from "./memberships"
import { useMailRequest, type MessagingProps } from "./model"
import { AGENT_SPACE, useDivided } from "./space-field"

const LABELS = {
  create: "Create agent", edit: "Save definition", pause: "Pause agent", resume: "Resume agent", retire: "Retire agent", reclaim: "Reclaim name",
}
const CONSEQUENCES = {
  create: "The agent stays on this machine. Mail can wake it and start billable turns. Add memberships after creating it.",
  edit: "Changes apply on the next wake. An existing conversation keeps its model. Memberships stay unchanged.",
  pause: "Queued mail will wait. Pausing prevents automatic wakes but does not stop a running turn.",
  resume: "The hub offers queued mail again. This may wake the agent and start billable turns.",
  retire: "Retirement is permanent. The hub refuses mail to the retired name. Keep the ID below if you plan to reclaim that name.",
  reclaim: "Assign a retired name to this agent. Senders must include its new agent ID. The bare name will still refuse mail.",
}
const DEFAULT_WAKE = { max_concurrent: 1, per_hour: 60 }
const DEFAULT_HOPS = 8
const MAX_HOPS = 64
const FIELD = "grid min-w-0 gap-1 text-sm"
const PAIR = "grid gap-3 sm:grid-cols-2"

export type AgentAction = { action: "create" } | { action: Exclude<keyof typeof LABELS, "create">; agent: AgentView }

function definition(form: FormData, current?: AgentDefinition): AgentDefinition {
  const field = (name: string) => String(form.get(name) ?? "").trim()
  const optional = (name: string) => field(name) ? Number(field(name)) : undefined
  const budget = {
    daily_usd: optional("daily_usd"), chain_usd: optional("chain_usd"), chain_turns: optional("chain_turns"), max_hops: Number(field("max_hops")),
  }
  return {
    ...(current && bareMemberships(current)),
    cwd: field("cwd"), model: field("model") || null, profile: field("profile") || null, mode: "build",
    inbound_policy: field("inbound_policy"), permission_ceiling: field("permission_ceiling"), enabled: form.has("enabled"),
    wake: { max_concurrent: Number(field("max_concurrent")), per_hour: Number(field("per_hour")) },
    budget: current?.budget || budget.max_hops !== DEFAULT_HOPS || budget.daily_usd !== undefined || budget.chain_usd !== undefined || budget.chain_turns ? budget : null,
  }
}

function DefinitionFields({ current }: { current?: AgentDefinition }) {
  const wake = current?.wake ?? DEFAULT_WAKE
  const budget = current?.budget
  return <>
    <label className={FIELD}>Working directory<Input required name="cwd" defaultValue={current?.cwd} placeholder="Absolute path on the agent's machine" /></label>
    <div className={PAIR}>
      <label className={FIELD}>Model<Input name="model" defaultValue={current?.model ?? ""} placeholder="Machine default" /></label>
      <label className={FIELD}>Profile<Input name="profile" defaultValue={current?.profile ?? ""} placeholder="Optional" /></label>
      <label className={FIELD}>Inbound policy
        <select className={SELECT} name="inbound_policy" defaultValue={current?.inbound_policy ?? "hold"}>
          <option value="hold">Hold for review</option><option value="auto">Auto</option>
          <option value="accept">Accept</option><option value="refuse">Refuse</option>
        </select>
      </label>
      <label className={FIELD}>Permission ceiling
        <select className={SELECT} name="permission_ceiling" defaultValue={current?.permission_ceiling ?? "ask"}>
          <option value="ask">Ask</option><option value="auto">Auto</option><option value="yolo">Yolo</option>
        </select>
      </label>
    </div>
    <p className="text-xs text-muted-foreground">Accept allows mail without review. Yolo allows tools without approval up to the machine and project limits.</p>
    <label className="flex items-center gap-2"><input type="checkbox" name="enabled" defaultChecked={current?.enabled ?? true} /> Allow automatic wakes</label>
    <div className={PAIR}>
      <label className={FIELD}>Concurrent wakes<Input required name="max_concurrent" type="number" min="1" defaultValue={wake.max_concurrent} /></label>
      <label className={FIELD}>Wakes per hour<Input required name="per_hour" type="number" min="1" defaultValue={wake.per_hour} /></label>
    </div>
    <fieldset className="min-w-0 space-y-2 border-t pt-2">
      <legend className="pr-2 font-medium">Budget</legend>
      <p className="text-xs text-muted-foreground">Leave a cost or turn limit blank to remove it. Chain limits span all agents the chain wakes.</p>
      <div className={PAIR}>
        <label className={FIELD}>USD per day<Input type="number" min="0" step="any" name="daily_usd" defaultValue={budget?.daily_usd} /></label>
        <label className={FIELD}>USD per chain<Input type="number" min="0" step="any" name="chain_usd" defaultValue={budget?.chain_usd} /></label>
        <label className={FIELD}>Turns per chain<Input type="number" min="1" name="chain_turns" defaultValue={budget?.chain_turns} /></label>
        <label className={FIELD}>Maximum hops<Input required type="number" min="1" max={MAX_HOPS} name="max_hops" defaultValue={budget?.max_hops ?? DEFAULT_HOPS} /></label>
      </div>
    </fieldset>
  </>
}

export function AgentEditor({ data, search, go, refresh, command, close }: MessagingProps & { command: AgentAction; close: () => void }) {
  const request = useMailRequest()
  const divided = useDivided()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const { action } = command
  const agent = command.action === "create" ? null : command.agent
  const id = agent?.agent.id
  const latest = data.agents.find(a => a.agent.id === id)
  const stale = agent && (!latest || latest.agent.lifecycle !== agent.agent.lifecycle || latest.revision?.revision !== agent.revision?.revision || latest.alias?.alias !== agent.alias?.alias)

  async function submit(event: SubmitEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy || stale) return
    const form = new FormData(event.currentTarget)
    const alias = String(form.get("alias") ?? "").trim().replace(/^@/, "")
    setBusy(true)
    setError("")
    try {
      let updated: AgentView
      if (!agent) {
        updated = await request<AgentView>("/api/agents", { alias: alias || null, node: form.get("node") || null, definition: definition(form) })
      } else {
        const path = `/api/agents/${encodeURIComponent(agent.agent.id)}`
        if (action === "edit" && agent.revision) {
          updated = await request<AgentView>(path, { revision: agent.revision.revision, definition: definition(form, agent.revision.definition) }, "PATCH")
        } else if (action === "reclaim") {
          updated = await request<AgentView>(`${path}/reclaim`, { alias, old: String(form.get("old")).trim() })
        } else updated = await request<AgentView>(`${path}/${action}`, undefined, "POST")
      }
      refresh()
      close()
      go({ participant: action === "retire" ? undefined : updated.agent.id, session: undefined, node: search.node && action === "create" ? updated.agent.node : search.node })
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
        <DialogTitle>{action === "edit" ? "Edit agent" : LABELS[action]}</DialogTitle>
        <DialogDescription>{CONSEQUENCES[action]}</DialogDescription>
      </DialogHeader>
      <DialogBody>
        <form id="agent-editor" onSubmit={submit}>
          <fieldset className="min-w-0 space-y-3" disabled={busy || !!stale}>
            {agent && <p className="rounded-md bg-muted p-2 wrap-anywhere">{agent.alias && `@${agent.alias.alias} · `}<code>{id}</code></p>}
            {action === "create" && <div className={PAIR}>
              <label className={FIELD}>Messaging name<Input name="alias" placeholder="Optional, e.g. releases" /></label>
              <label className={FIELD}>Machine
                <select className={SELECT} name="node" defaultValue={search.node}>
                  {data.machines.map(m => <option key={m.node} value={m.node}>{m.machine}{!m.online ? " (offline)" : ""}</option>)}
                </select>
              </label>
            </div>}
            {divided && action === "create" && <p className="text-xs text-muted-foreground" data-testid="agent-space">{AGENT_SPACE}</p>}
            {(action === "edit" || action === "create") && <DefinitionFields current={agent?.revision?.definition} />}
            {action === "reclaim" && <>
              <label className={FIELD}>Retired name<Input name="alias" required /></label>
              <label className={FIELD}>Retired agent ID<Input name="old" placeholder="agt_…" required /></label>
            </>}
          </fieldset>
        </form>
      </DialogBody>
      {(error || stale) && <p role="alert" className="text-sm wrap-anywhere text-destructive">{stale ? "Agent changed. Close and review its latest settings." : error}</p>}
      <DialogFooter>
        <Button type="button" variant="outline" disabled={busy} onClick={close}>Cancel</Button>
        <Button type="submit" form="agent-editor" disabled={busy || !!stale} variant={action === "retire" ? "destructive" : "default"}>{busy ? "Saving…" : LABELS[action]}</Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>
}
