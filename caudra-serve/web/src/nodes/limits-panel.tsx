import { useId, type FormEvent } from "react"

import { DetailSection } from "#web/components/surfaces/details"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Textarea } from "#web/components/ui/textarea"
import { useNodeLimits } from "@/headless/use-limits"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { LINK_SERVICES, type LinkService } from "@/limits/api"
import { DEFAULT, DEFAULT_ROOTS, LIMITS_DETAIL, MANAGED_ELSEWHERE_LIMITS, READ_ONLY_LIMITS, type LimitsDraft } from "@/limits/form"
import type { Management } from "@/nodes/fleet"
import type { HelpTarget } from "#web/docs/help-button"

export const LINK_LIMITS = "Link limits"
export const LOADING_LIMITS = "Loading link limits…"
export const LIMITS_UNSUPPORTED = "This node's Caudra does not serve its link limits to the hub. Update Caudra on the node to change them here."
export const OWN_LIMITS_HOLD = "The node's own limits hold until you save limits for it here."
export const SAVE_LIMITS = "Save limits"
export const DISCARD_LIMITS = "Discard changes"
export const RELOAD_LIMITS = "Reload"
const LIMITS_HELP: HelpTarget = { topic: "link-limits" }
const NEW_SESSION_CHOICES: Record<LimitsDraft["newSessions"], string> = {
  [DEFAULT]: "Default: on for caudra node, off for the TUI",
  allowed: "Allowed",
  refused: "Not allowed",
}
const MODE_LABELS: Record<LimitsDraft["mode"], string> = { [DEFAULT]: "Default: auto", ask: "Ask", auto: "Auto", yolo: "Yolo" }
const SERVICE_LABELS: Record<LinkService, string> = { workbench: "Workbench", terminal: "Terminals", browser: "Browser", mail: "Messaging", memory: "Memory" }

/** A node's link limits: a form while this hub manages it or it is the hub's own machine, else why the hub
 * cannot change them. `managed` is null for the hub's own machine. */
export function NodeLimits({ node, managed }: { node: NodeId; managed: Management | null }) {
  if (managed === "operational" || managed === "opted_out") {
    return (
      <DetailSection title={LINK_LIMITS} help={LIMITS_HELP}>
        <p className="text-sm text-muted-foreground" data-testid="node-limits-read-only">{READ_ONLY_LIMITS[managed]}</p>
      </DetailSection>
    )
  }
  return <LimitsEditor node={node} />
}

function LimitsEditor({ node }: { node: NodeId }) {
  const form = useNodeLimits(node)
  const { view, draft } = form
  const id = useId()
  if (view.state === "loading") return <p role="status" className="text-sm text-muted-foreground" data-testid="node-limits-status">{LOADING_LIMITS}</p>
  if (view.state === "unsupported") return <p className="text-sm text-muted-foreground" data-testid="node-limits-unsupported">{LIMITS_UNSUPPORTED}</p>
  if (view.state === "failed") {
    return (
      <Notice tone="danger" data-testid="node-limits-failed" action={<Button size="sm" variant="outline" onClick={form.reload}>{RELOAD_LIMITS}</Button>}>
        {view.message}
      </Notice>
    )
  }
  if (view.reply.managed_elsewhere) {
    return (
      <DetailSection title={LINK_LIMITS} help={LIMITS_HELP}>
        <p className="text-sm text-muted-foreground" data-testid="node-limits-read-only">{MANAGED_ELSEWHERE_LIMITS}</p>
      </DetailSection>
    )
  }
  if (draft === null) return null
  const change = (changed: Partial<LimitsDraft>) => form.edit({ ...draft, ...changed })
  const toggle = (service: LinkService, on: boolean) =>
    change({ services: on ? [...draft.services, service] : draft.services.filter((kept) => kept !== service) })
  const submit = (event: FormEvent) => {
    event.preventDefault()
    void form.save()
  }
  const ownHold = node !== SELF_NODE && view.reply.managed === null
  return (
    <DetailSection title={LINK_LIMITS} help={LIMITS_HELP}>
      <form className="flex flex-col gap-3 text-sm" onSubmit={submit} data-testid="node-limits">
        <p className="text-muted-foreground">{LIMITS_DETAIL}</p>
        {ownHold && <p className="text-muted-foreground" data-testid="node-limits-own">{OWN_LIMITS_HOLD}</p>}
        <label className="flex flex-col gap-1" htmlFor={`${id}-roots`}>
          <span className="font-medium">Roots</span>
          <Textarea
            id={`${id}-roots`}
            value={draft.roots}
            onChange={(event) => change({ roots: event.target.value })}
            aria-invalid={form.failure?.kind === "invalid"}
            aria-describedby={`${id}-roots-hint`}
            data-testid="limits-roots"
          />
          <span id={`${id}-roots-hint`} className="text-xs text-muted-foreground">{DEFAULT_ROOTS}</span>
        </label>
        <div className="flex flex-col gap-1">
          <span id={`${id}-sessions`} className="font-medium">New sessions</span>
          <Select value={draft.newSessions} onValueChange={(value) => change({ newSessions: value as LimitsDraft["newSessions"] })}>
            <SelectTrigger aria-labelledby={`${id}-sessions`} className="pointer-coarse:min-h-11" data-testid="limits-new-sessions">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {Object.entries(NEW_SESSION_CHOICES).map(([value, label]) => <SelectItem key={value} value={value}>{label}</SelectItem>)}
            </SelectContent>
          </Select>
        </div>
        <div className="flex flex-col gap-1">
          <span id={`${id}-mode`} className="font-medium">Highest permission mode</span>
          <Select value={draft.mode} onValueChange={(value) => change({ mode: value as LimitsDraft["mode"] })}>
            <SelectTrigger aria-labelledby={`${id}-mode`} className="pointer-coarse:min-h-11" data-testid="limits-mode">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {Object.entries(MODE_LABELS).map(([mode, label]) => <SelectItem key={mode} value={mode}>{label}</SelectItem>)}
            </SelectContent>
          </Select>
        </div>
        <fieldset className="flex flex-col">
          <legend className="font-medium">Services</legend>
          {LINK_SERVICES.map((service) => (
            <label key={service} className="flex min-h-11 items-center gap-2 py-1">
              <input type="checkbox" checked={draft.services.includes(service)} onChange={(event) => toggle(service, event.target.checked)} data-service={service} />
              {SERVICE_LABELS[service]}
            </label>
          ))}
        </fieldset>
        {form.failure && <Notice tone="danger" role="alert" data-testid="node-limits-failure">{form.failure.message}</Notice>}
        {form.notice && <p role="status" className="text-muted-foreground" data-testid="node-limits-saved">{form.notice}</p>}
        <div className="flex flex-wrap gap-2">
          <Button size="sm" type="submit" disabled={!form.edited || form.saving} data-testid="save-limits">{SAVE_LIMITS}</Button>
          {form.edited && <Button size="sm" type="button" variant="ghost" onClick={form.reload}>{DISCARD_LIMITS}</Button>}
        </div>
      </form>
    </DetailSection>
  )
}
