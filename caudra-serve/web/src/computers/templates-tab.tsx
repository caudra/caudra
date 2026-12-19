import { LayersIcon } from "lucide-react"

import type { Computer, Template } from "@/computers/api"
import { candidatesOf, computersOf, CURRENT, LOADING_TEMPLATES, NO_TEMPLATES, NO_VERSION_PILL, TEMPLATES_UNSUPPORTED, templateOutdated, versionText } from "@/computers/templates"
import { useNodeComputers, useWatchTemplates } from "@/headless/use-computers"
import type { NodeId } from "@/lib/node"
import { machineLabel, nodeComputers, nodeOffline, useApp } from "@/store"
import { When } from "#web/apps/manage/parts"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { MachineMark } from "#web/nodes/machine-mark"
import { useOpenTemplate } from "./address"
import { OFFLINE, OFFLINE_UNLISTED } from "./computer-card"
import { ComputerStatePill, FailedRead } from "./parts"

function countText(count: number, one: string, many: string): string {
  return `${count} ${count === 1 ? one : many}`
}

/** A template's row: its current version, how its draft stands, and who uses it. */
function TemplateRow({ node, template, listing }: { node: NodeId; template: Template; listing: Computer[] }) {
  const open = useOpenTemplate()
  const { draft, linked } = computersOf(template, listing)
  const candidates = candidatesOf(template).filter((system) => system.state !== "stale")
  return (
    <ListCard
      icon={LayersIcon}
      title={template.name}
      onOpen={() => open(node, template.id)}
      wholeCard
      pills={
        <>
          <StatusPill size="sm" tone={template.current === null ? "muted" : "ok"} label={template.current === null ? NO_VERSION_PILL : `${CURRENT} ${versionText(template.current)}`} data-testid="template-current" />
          {draft && <ComputerStatePill computer={draft} />}
        </>
      }
      meta={
        <span className="flex flex-wrap gap-x-3 gap-y-0.5">
          <span>{countText(linked.length, "linked computer", "linked computers")}</span>
          {candidates.length > 0 && <span>{countText(candidates.length, "candidate", "candidates")}</span>}
          <span>Created <When at={template.created_ms} /></span>
        </span>
      }
      data-testid="template-row"
      data-template={template.name}
    />
  )
}

/** `node`'s templates, read while it is linked, or why it shows none. */
function MachineTemplates({ node }: { node: NodeId }) {
  const offline = useApp((state) => nodeOffline(state, node))
  const { listing, error } = useNodeComputers(node, !offline)
  useWatchTemplates(node, !offline)
  const catalog = useApp((state) => nodeComputers(state, node).templates)
  const templatesError = useApp((state) => nodeComputers(state, node).templatesError)
  const refresh = useApp((state) => state.refreshComputers)
  const machine = useApp((state) => machineLabel(state, node)) ?? node
  const retry = () => void refresh(node)
  if (offline) return <Notice tone="warning" data-testid="templates-offline">{OFFLINE_UNLISTED}</Notice>
  if (templatesError) return <FailedRead refusal={templatesError} retry={retry} data-testid="templates-failed" />
  if (error) return <FailedRead refusal={error} retry={retry} data-testid="computers-failed" />
  if (catalog === null || listing === null) return <p role="status" className="text-sm text-muted-foreground">{LOADING_TEMPLATES}</p>
  switch (catalog.state) {
    case "outdated":
      return <Notice tone="warning" data-testid="templates-outdated">{templateOutdated(machine)}</Notice>
    case "unsupported":
      return <Notice tone="info" data-testid="templates-unsupported">{TEMPLATES_UNSUPPORTED}</Notice>
    case "ready":
      if (catalog.templates.length === 0) return <EmptyState icon={LayersIcon} data-testid="templates-empty">{NO_TEMPLATES}</EmptyState>
      return (
        <ul className="flex flex-col gap-2" data-testid="templates">
          {catalog.templates.map((template) => <TemplateRow key={template.id} node={node} template={template} listing={listing} />)}
        </ul>
      )
  }
}

function MachineSection({ node }: { node: NodeId }) {
  const label = useApp((state) => machineLabel(state, node))
  const offline = useApp((state) => nodeOffline(state, node))
  return (
    <section className="flex min-w-0 flex-col gap-2" data-testid="templates-machine" data-node={node}>
      <h2 className="flex items-center gap-1.5 text-sm font-medium">
        <MachineMark node={node} className="size-3.5" />
        {label}
        {offline && <StatusPill size="sm" tone="warn" label={OFFLINE} />}
      </h2>
      <MachineTemplates node={node} />
    </section>
  )
}

/** The templates of each machine, grouped by machine once any is linked. */
export function TemplatesTab({ machines }: { machines: NodeId[] }) {
  if (machines.length === 1) return <MachineTemplates node={machines[0]!} />
  return <div className="flex flex-col gap-6">{machines.map((node) => <MachineSection key={node} node={node} />)}</div>
}
