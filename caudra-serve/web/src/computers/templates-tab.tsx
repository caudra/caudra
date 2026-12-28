import { useState } from "react"
import { CopyIcon, CopyPlusIcon, LayersIcon, RefreshCwIcon, SquareIcon } from "lucide-react"
import { toast } from "sonner"
import { useShallow } from "zustand/react/shallow"

import type { Computer, Template, TemplateMirror } from "@/computers/api"
import { selectAllTemplates } from "@/computers/bulk"
import { chosenKey, chosenOf } from "@/computers/selection"
import { candidatesOf, computersOf, CURRENT, LOADING_TEMPLATES, NEW_TEMPLATE, NO_TEMPLATES, NO_VERSION_PILL, TEMPLATES_UNSUPPORTED, templateOutdated, versionText } from "@/computers/templates"
import {
  COPY_AS_NEW, COPY_TO, DETACHED, DETACHED_DETAIL, homeText, MAKE_INDEPENDENT, MIRROR_READ_ONLY, mirroredOn, mirrorHome, mirrorOf, mirrorPill, OPEN_HOME, STOP_MIRRORING, stopMirrorDetail, stopMirrorTitle, SYNC_NOW,
  type TemplateMode,
} from "@/computers/transfers"
import { useNodeComputers, useWatchTemplates } from "@/headless/use-computers"
import type { NodeId } from "@/lib/node"
import { machineLabel, nodeComputers, nodeOffline, useApp, type AppState } from "@/store"
import { When } from "#web/apps/manage/parts"
import { ActionCard } from "#web/components/surfaces/action-card"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { MachineMark } from "#web/nodes/machine-mark"
import { useNewTemplate, useOpenTemplate } from "./address"
import { OFFLINE, OFFLINE_UNLISTED } from "./computer-card"
import { MachineBar, SelectBox, selectionKeys, TemplatesBulkBar, useMachineSelection } from "./computer-selection"
import { canMakeTemplate } from "./creatable"
import { useMachineName } from "./held"
import { ComputerStatePill, FailedRead, sentence } from "./parts"
import { TransferSheet, type TransferRequest } from "./transfer-dialog"

const TALL = "pointer-coarse:min-h-11"
const TEMPLATE_ACTIONS = "Template actions"
const MIRROR = "Mirror"

function countText(count: number, one: string, many: string): string {
  return `${count} ${count === 1 ? one : many}`
}

function stopMirroringTo(machine: string): string {
  return `Stop mirroring to ${machine}`
}

/** Whether a template can be chosen to copy elsewhere: one made here, not a mirror of another machine's. */
function choosable(template: Template): boolean {
  return template.source === "local"
}

/** The keys of the templates `node` lists that can be chosen, in the list's order. */
function sectionOf(node: NodeId, templates: readonly Template[]): string[] {
  return templates.filter(choosable).map((template) => chosenKey({ node, id: template.id }))
}

type Selection = ReturnType<typeof useMachineSelection>

/** What a template's row offers beyond opening it: choosing it, and copying it to another machine. Absent while no
 * other machine is linked. */
interface RowTools {
  selection: Selection
  copy: (node: NodeId, id: string, mode: TemplateMode) => void
}

/** Each machine that mirrors a template, as a pill of how its mirror stands, and why those that failed did. */
function MirrorPills({ mirrors }: { mirrors: TemplateMirror[] }) {
  const name = useMachineName()
  const failed = mirrors.flatMap((mirror) => {
    const { detail } = mirrorPill(mirror)
    return detail === null ? [] : [{ node: mirror.node, detail }]
  })
  return (
    <>
      <span className="flex flex-wrap gap-1" data-testid="template-mirrors">
        {mirrors.map((mirror) => {
          const pill = mirrorPill(mirror)
          return <StatusPill key={mirror.node} size="sm" tone={pill.tone} label={`${name(mirror.node)}: ${pill.label}`} data-testid="template-mirror" data-node={mirror.node} data-label={pill.label} />
        })}
      </span>
      {failed.length > 0 && (
        <ul className="flex flex-col gap-0.5 text-xs text-muted-foreground">
          {failed.map(({ node, detail }) => <li key={node} className="break-words" data-testid="template-mirror-failure">{`${name(node)}: ${sentence(detail)}`}</li>)}
        </ul>
      )}
    </>
  )
}

/** A template's row: its current version, how its draft stands, and who uses it. A template made here says where it is
 * mirrored and offers copying it; a mirror says whose it is and offers nothing to change; a detached mirror offers
 * making it independent. */
function TemplateRow({ node, template, listing, section, tools }: { node: NodeId; template: Template; listing: Computer[]; section: readonly string[]; tools: RowTools | null }) {
  const open = useOpenTemplate()
  const name = useMachineName()
  const syncMirrors = useApp((state) => state.syncMirrors)
  const stopMirror = useApp((state) => state.stopMirror)
  const makeIndependent = useApp((state) => state.makeIndependent)
  const [stopping, setStopping] = useState<NodeId | null>(null)
  const [busy, setBusy] = useState(false)
  const { draft, linked } = computersOf(template, listing)
  const candidates = candidatesOf(template).filter((system) => system.state !== "stale")
  const { source, mirrors } = template
  const mirrorSource = typeof source === "object" ? source.mirror : null
  const key = chosenKey({ node, id: template.id })
  const settle = async (action: () => Promise<{ error: string } | null>) => {
    setBusy(true)
    const refusal = await action()
    setBusy(false)
    if (refusal) toast.error(sentence(refusal.error))
  }
  const actions: RowAction[] = tools && choosable(template) ? [
    { label: COPY_TO, icon: CopyIcon, onSelect: () => tools.copy(node, template.id, "mirror"), movesFocus: true, testId: "template-copy" },
    { label: COPY_AS_NEW, icon: CopyPlusIcon, onSelect: () => tools.copy(node, template.id, "fork"), movesFocus: true, testId: "template-fork" },
    ...(mirrors.length > 0 ? [{ label: SYNC_NOW, icon: RefreshCwIcon, onSelect: () => void settle(() => syncMirrors([node, ...mirrors.map((mirror) => mirror.node as NodeId)])), disabled: busy, testId: "template-sync" }] : []),
    ...mirrors.filter((mirror) => !mirror.stopping).map((mirror) => ({ label: stopMirroringTo(name(mirror.node)), icon: SquareIcon, onSelect: () => setStopping(mirror.node as NodeId), destructive: true, movesFocus: true, testId: "template-stop-mirror" })),
  ] : []
  const facts = (
    <span className="flex flex-wrap gap-x-3 gap-y-0.5">
      {mirrorSource && (
        <span>
          {mirrorOf(template.name, mirrorHome(node, mirrorSource, name))}
          {mirrorSource.home_node !== node && (
            <>
              {" · "}
              <Button variant="link" size="sm" className={`h-auto p-0 text-xs ${TALL}`} onClick={() => open(mirrorSource.home_node as NodeId, mirrorSource.home_template_id)} data-testid="template-open-home">{OPEN_HOME}</Button>
            </>
          )}
        </span>
      )}
      {mirrors.length > 0 && <span data-testid="template-home">{homeText(name(node))} · {mirroredOn(mirrors.map((mirror) => name(mirror.node)))}</span>}
      <span>{countText(linked.length, "linked computer", "linked computers")}</span>
      {candidates.length > 0 && <span>{countText(candidates.length, "candidate", "candidates")}</span>}
      <span>Created <When at={template.created_ms} /></span>
    </span>
  )
  return (
    <ListCard
      icon={LayersIcon}
      title={template.name}
      onOpen={source === "local" ? () => open(node, template.id) : undefined}
      wholeCard
      leading={tools && choosable(template) && <SelectBox name={template.name} chosen={tools.selection.selection.keys.has(key)} pick={(extend) => tools.selection.pick(section, key, extend)} testId="template-select" />}
      pills={
        <>
          <StatusPill size="sm" tone={template.current === null ? "muted" : "ok"} label={template.current === null ? NO_VERSION_PILL : `${CURRENT} ${versionText(template.current)}`} data-testid="template-current" />
          {mirrorSource && <StatusPill size="sm" label={MIRROR} data-testid="template-mirror-of" />}
          {source === "detached" && <StatusPill size="sm" tone="warn" label={DETACHED} data-testid="template-detached" />}
          {draft && <ComputerStatePill computer={draft} />}
        </>
      }
      meta={facts}
      aside={source === "detached" && (
        <Button size="sm" variant="outline" className={TALL} disabled={busy} onClick={() => void settle(() => makeIndependent(node, template.id, template.revision))} data-testid="template-make-independent">{MAKE_INDEPENDENT}</Button>
      )}
      menu={actions.length > 0 && <RowMenu label={TEMPLATE_ACTIONS} actions={actions} testId="template-menu" />}
      data-testid="template-row"
      data-template={template.name}
      data-source={typeof source === "object" ? "mirror" : source}
    >
      {source === "detached" && <p className="text-xs text-muted-foreground">{DETACHED_DETAIL}</p>}
      {mirrorSource && <p className="text-xs text-muted-foreground">{MIRROR_READ_ONLY}</p>}
      {mirrors.length > 0 && <MirrorPills mirrors={mirrors} />}
      <ConfirmAction
        title={stopping ? stopMirrorTitle(template.name, name(stopping)) : ""}
        detail={stopping ? stopMirrorDetail(name(stopping)) : ""}
        confirm={STOP_MIRRORING}
        open={stopping !== null}
        onOpenChange={(next) => { if (!next) setStopping(null) }}
        onConfirm={() => {
          if (stopping) void settle(() => stopMirror(node, template.id, stopping))
          setStopping(null)
        }}
        testId="template-stop-mirror-confirm"
      />
    </ListCard>
  )
}

/** `node`'s templates, read while it is linked, or why it shows none. */
function MachineTemplates({ node, tools }: { node: NodeId; tools: RowTools | null }) {
  const offline = useApp((state) => nodeOffline(state, node))
  const { listing, error } = useNodeComputers(node, !offline)
  useWatchTemplates(node, !offline)
  const catalog = useApp((state) => nodeComputers(state, node).templates)
  const templatesError = useApp((state) => nodeComputers(state, node).templatesError)
  const refresh = useApp((state) => state.refreshComputers)
  const machine = useApp((state) => machineLabel(state, node)) ?? node
  const retry = () => void refresh(node)
  const newTemplate = useNewTemplate()
  const makeable = useApp((state) => canMakeTemplate(state, node))
  if (offline) return <Notice tone="warning" data-testid="templates-offline">{OFFLINE_UNLISTED}</Notice>
  if (templatesError) return <FailedRead refusal={templatesError} retry={retry} data-testid="templates-failed" />
  if (error) return <FailedRead refusal={error} retry={retry} data-testid="computers-failed" />
  if (catalog === null || listing === null) return <p role="status" className="text-sm text-muted-foreground">{LOADING_TEMPLATES}</p>
  switch (catalog.state) {
    case "outdated":
      return <Notice tone="warning" data-testid="templates-outdated">{templateOutdated(machine)}</Notice>
    case "unsupported":
      return <Notice tone="info" data-testid="templates-unsupported">{TEMPLATES_UNSUPPORTED}</Notice>
    case "ready": {
      if (catalog.templates.length === 0) {
        return makeable
          ? <ActionCard title={NEW_TEMPLATE} detail={NO_TEMPLATES} onClick={() => newTemplate(node)} data-testid="templates-empty" />
          : <EmptyState icon={LayersIcon} data-testid="templates-empty">{NO_TEMPLATES}</EmptyState>
      }
      const section = sectionOf(node, catalog.templates)
      return (
        <>
          {tools && section.length > 0 && (
            <MachineBar
              label={selectAllTemplates(machine)}
              section={section}
              selection={tools.selection.selection}
              chooseAll={(on) => tools.selection.chooseAll(section, on)}
              testId="templates"
            />
          )}
          <ul className="flex flex-col gap-2" data-testid="templates" onKeyDown={tools ? selectionKeys(tools.selection, section) : undefined}>
            {catalog.templates.map((template) => <TemplateRow key={template.id} node={node} template={template} listing={listing} section={section} tools={tools} />)}
          </ul>
        </>
      )
    }
  }
}

function MachineSection({ node, tools }: { node: NodeId; tools: RowTools }) {
  const label = useApp((state) => machineLabel(state, node))
  const offline = useApp((state) => nodeOffline(state, node))
  return (
    <section className="flex min-w-0 flex-col gap-2" data-testid="templates-machine" data-node={node}>
      <StickyStack
        className="-mx-4 -mt-1.5 -mb-1.25 px-4 pt-1.5 pb-1"
        header={
          <h2 className="flex items-center gap-1.5 text-sm font-medium">
            <MachineMark node={node} className="size-3.5" />
            {label}
            {offline && <StatusPill size="sm" tone="warn" label={OFFLINE} />}
          </h2>
        }
      >
        <MachineTemplates node={node} tools={tools} />
      </StickyStack>
    </section>
  )
}

/** The templates each machine made, mirrors and all, that can be chosen once another machine is linked. */
function shownTemplates(machines: readonly NodeId[]) {
  return (state: AppState) => machines.flatMap((node) => {
    const catalog = nodeComputers(state, node).templates
    return nodeOffline(state, node) || catalog?.state !== "ready" ? [] : sectionOf(node, catalog.templates)
  })
}

/** The templates of each machine, grouped by machine once any is linked, with one selection across them all and the
 * bar that copies what it chose to another machine. */
export function TemplatesTab({ machines }: { machines: NodeId[] }) {
  const shown = useApp(useShallow(shownTemplates(machines)))
  const selection = useMachineSelection(shown)
  const [transfer, setTransfer] = useState<TransferRequest | null>(null)
  if (machines.length === 1) return <MachineTemplates node={machines[0]!} tools={null} />
  const chosen = [...selection.selection.keys].map(chosenOf)
  const copy = (picks: { node: NodeId; id: string }[], mode: TemplateMode) => setTransfer({ mode: "copy", picks: picks.map((pick) => ({ ...pick, kind: "template", template_mode: mode })) })
  const tools: RowTools = { selection, copy: (node, id, mode) => copy([{ node, id }], mode) }
  return (
    <>
      <div className="flex flex-col gap-6">{machines.map((node) => <MachineSection key={node} node={node} tools={tools} />)}</div>
      {chosen.length > 0 && <TemplatesBulkBar chosen={chosen} copy={() => copy(chosen, "mirror")} fork={() => copy(chosen, "fork")} clear={selection.clear} />}
      {transfer && <TransferSheet request={transfer} started={selection.clear} close={() => setTransfer(null)} />}
    </>
  )
}
