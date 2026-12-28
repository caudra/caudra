import { useState, type ReactNode } from "react"
import { Link, useNavigate, useParams } from "@tanstack/react-router"
import { ArrowLeftIcon, FlaskConicalIcon, FolderOpenIcon, HistoryIcon, HouseIcon, LayersIcon, LoaderCircleIcon, PackageCheckIcon, PlusIcon, RotateCcwIcon, ShieldIcon, ShieldOffIcon, TimerIcon, Trash2Icon, UploadIcon } from "lucide-react"
import { toast } from "sonner"

import { ADMIN_ACCESS, ADMIN_RESTRICTED_PILL, adminSupported, adminText, CHANGE } from "@/computers/admin"
import type { Computer, Template, TemplateSystem } from "@/computers/api"
import { EDIT_INITIAL_HOME, hasInitialHome, INITIAL_HOME, INITIAL_HOME_DETAIL, INITIAL_HOME_STOPPED, initialHomeTitle, systemHomeTitle, VIEW_INITIAL_HOME } from "@/computers/initial-home"
import { launchesOf, sourceKey, START_DISPOSABLE, START_DISPOSABLE_ITEM } from "@/computers/launches"
import {
  ALL_TEMPLATES,
  blockedBy,
  candidateActions,
  CANDIDATES,
  candidatesOf,
  capacityText,
  computersOf,
  CURRENT,
  DELETE,
  DELETE_VERSION,
  DELETE_VERSION_DETAIL,
  deleteVersionDetail,
  deleteVersionTitle,
  DISCARD,
  DRAFT,
  DRAFT_MISSING,
  FINISH_DELETING,
  LINKED_COMPUTERS,
  LOADING_TEMPLATES,
  MAKE_CURRENT,
  makeCurrentDetail,
  makeCurrentTitle,
  NEEDS_PREVIEW,
  NEW_LINKED,
  NO_CANDIDATES,
  NO_LINKED,
  NO_VERSION_PILL,
  NO_VERSIONS,
  NOT_DELETED,
  PENDING_DELETION,
  pendingDeletionOf,
  PREVIEW,
  PREVIEWS,
  PUBLISH,
  SEAL,
  sealDetail,
  SEALING,
  sealTitle,
  STALE_DETAIL,
  STOP_AND_SEAL,
  systemState,
  TEMPLATE_NOT_FOUND,
  TEMPLATES_UNSUPPORTED,
  templateOutdated,
  templatesOf,
  VERSIONS,
  versionsOf,
  versionText,
} from "@/computers/templates"
import { isUp } from "@/computers/text"
import { useNodeComputers, useWatchTemplates } from "@/headless/use-computers"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import { isComputerRefusal, machineLabel, nodeComputers, nodeOffline, useApp } from "@/store"
import { When } from "#web/apps/manage/parts"
import { ActionCard } from "#web/components/surfaces/action-card"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { PageHeader } from "#web/fleet/layout"
import { ResourceActions } from "#web/hub-provider-accounts/providers-page"
import { useItemMenu, type ItemMenu } from "#web/spaces/page-scope"
import { COMPUTERS_PATH, TEMPLATES_TAB, useOpenComputerDesktop } from "./address"
import { AdminDialog } from "./admin-dialog"
import { ComputerCard, OFFLINE_LISTED, OFFLINE_UNLISTED } from "./computer-card"
import { InitialHomeSheet } from "./initial-home-sheet"
import { DraftNotice } from "./lifecycle"
import { FailedRead, sentence } from "./parts"
import { StartDisposableSheet } from "./start-disposable"
import { LinkedComputerDialog, PublishDialog, refusalText } from "./template-dialogs"

export const SEALED = "Sealed"

/** Runs one template change at a time, toasting why the node refused it, and tells which runs. */
function useChange(node: NodeId) {
  const change = useApp((state) => state.changeTemplates)
  const [busy, setBusy] = useState<string | null>(null)
  const run = async (key: string, action: Parameters<typeof change>[1]) => {
    setBusy(key)
    const answer = await change(node, action)
    setBusy(null)
    if (isComputerRefusal(answer)) {
      toast.error(refusalText(answer))
      return null
    }
    return answer
  }
  return { busy, run }
}

function Section({ title, count, children, testId }: { title: string; count?: number; children: ReactNode; testId: string }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2" data-testid={testId}>
      <Sticky className="-mx-4 -mt-1.5 -mb-1.75 px-4 py-1.5">
        <h2 className="flex items-center gap-1.5 text-sm font-medium">
          {title}
          {count !== undefined && count > 0 && <span className="text-xs font-normal text-muted-foreground tabular-nums">{count}</span>}
        </h2>
      </Sticky>
      {children}
    </section>
  )
}

/** The draft as a computer row, with sealing its system as a candidate, which stops it first after saying what that
 * ends. Confirming seals the draft and template as they were when asked. */
function DraftSection({ node, template, draft: listed, inSpaces, editHome }: { node: NodeId; template: Template; draft: Computer | undefined; inSpaces: ItemMenu["actions"]; editHome?: () => void }) {
  const stop = useApp((state) => state.stopComputer)
  const { busy, run } = useChange(node)
  const [asking, setAsking] = useState<{ draft: Computer; revision: number } | null>(null)
  const [stopping, setStopping] = useState(false)
  const [changingAdmin, setChangingAdmin] = useState(false)
  const restricts = useApp((state) => adminSupported(nodeComputers(state, node).templates))
  const draft = asking?.draft ?? listed
  if (!draft) return <Section title={DRAFT} testId="template-draft"><Notice tone="warning">{DRAFT_MISSING}</Notice></Section>
  const up = isUp(draft)
  const sealing = busy === "seal" || stopping
  const seal = async ({ draft, revision }: { draft: Computer; revision: number }) => {
    if (isUp(draft)) {
      setStopping(true)
      const refused = await stop(node, draft)
      setStopping(false)
      if (refused) {
        toast.error(sentence(refused.error))
        return
      }
    }
    await run("seal", { action: "seal", template: template.id, revision })
  }
  return (
    <Section title={DRAFT} testId="template-draft">
      <DraftNotice node={node} computer={draft} onTemplatePage />
      <ul className="flex flex-col gap-2">
        <ComputerCard node={node} computer={draft} images={null} reachable inSpaces={inSpaces("computer", draft.id)} />
      </ul>
      <div className="flex flex-wrap items-center gap-2">
        <ConfirmAction
          title={sealTitle(template.name)}
          detail={sealDetail(up)}
          confirm={up ? STOP_AND_SEAL : SEAL}
          destructive={false}
          open={asking !== null}
          onOpenChange={(open) => setAsking(open ? { draft, revision: template.revision } : null)}
          onConfirm={() => { if (asking) void seal(asking) }}
          testId="template-seal-confirm"
        >
          <Button size="sm" disabled={sealing || draft.state === "creating"} aria-busy={sealing} className="pointer-coarse:min-h-11" data-testid="template-seal">
            {sealing ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <PackageCheckIcon aria-hidden />}
            {sealing ? SEALING : up ? `${STOP_AND_SEAL}…` : `${SEAL}…`}
          </Button>
        </ConfirmAction>
      </div>
      {editHome && (
        <ListCard
          as="div"
          icon={HouseIcon}
          title={INITIAL_HOME}
          meta={draft.state === "running" ? INITIAL_HOME_DETAIL : INITIAL_HOME_STOPPED}
          aside={
            <Button size="sm" variant="outline" disabled={draft.state !== "running" || sealing} className="pointer-coarse:min-h-11" onClick={editHome} data-testid="template-initial-home">
              <FolderOpenIcon aria-hidden />
              {EDIT_INITIAL_HOME}
            </Button>
          }
          data-testid="template-initial-home-card"
        />
      )}
      {restricts && draft.admin !== undefined && (
        <ListCard
          as="div"
          icon={ShieldIcon}
          title={ADMIN_ACCESS}
          meta={adminText(draft)}
          aside={
            <Button size="sm" variant="outline" disabled={sealing || draft.state === "creating"} className="pointer-coarse:min-h-11" onClick={() => setChangingAdmin(true)} data-testid="template-admin">
              <ShieldIcon aria-hidden />
              {CHANGE}
            </Button>
          }
          data-testid="template-admin-card"
        />
      )}
      {changingAdmin && <AdminDialog node={node} computer={draft} close={() => setChangingAdmin(false)} />}
    </Section>
  )
}

/** Says computers that start from `system` run with administrator access restricted. */
function SystemAdminPill({ system }: { system: TemplateSystem }) {
  return system.admin === "restricted" && <StatusPill size="sm" tone="muted" icon={ShieldOffIcon} label={ADMIN_RESTRICTED_PILL} data-testid="template-system-admin" />
}

/** A sealed system that is no version yet: try it in a preview, publish it once tried, or discard it. */
function CandidateRow({ node, template, system, publish, viewHome }: { node: NodeId; template: Template; system: TemplateSystem; publish: () => void; viewHome?: () => void }) {
  const { busy, run } = useChange(node)
  const openDesktop = useOpenComputerDesktop()
  const navigate = useNavigate()
  const [discarding, setDiscarding] = useState(false)
  const { label, tone } = systemState(system)
  const tryable = system.state === "candidate" || system.state === "tested"
  const used = system.references.length > 0
  const preview = async () => {
    const answer = await run("preview", { action: "preview", template: template.id, revision: template.revision, system: system.id })
    const computer = answer?.computer
    if (!computer) return
    if (computer.capabilities.desktop) openDesktop(node, computer.name)
    else void navigate({ to: "/hub/computers/$node/$name", params: { node, name: computer.name } })
  }
  return (
    <ListCard
      icon={FlaskConicalIcon}
      title={<span>{SEALED} <When at={system.sealed_ms} /></span>}
      pills={
        <>
          <StatusPill size="sm" tone={tone} label={label} data-testid="template-system-state" data-state={system.state} />
          <SystemAdminPill system={system} />
          <ResourceActions>
            {tryable && (
              <Button size="sm" variant="outline" disabled={busy !== null} aria-busy={busy === "preview"} className="pointer-coarse:min-h-11" onClick={() => void preview()} data-testid="template-preview">
                {busy === "preview" ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <FlaskConicalIcon aria-hidden />}
                {PREVIEW}
              </Button>
            )}
            {system.state === "tested" && (
              <Button size="sm" disabled={busy !== null} className="pointer-coarse:min-h-11" onClick={publish} data-testid="template-publish">
                <UploadIcon aria-hidden />
                {PUBLISH}
              </Button>
            )}
            <RowMenu label={candidateActions(system.sealed_ms)} testId="template-system-menu" actions={[
              ...(viewHome ? [{ label: VIEW_INITIAL_HOME, icon: HouseIcon, movesFocus: true, onSelect: viewHome, testId: "template-initial-home-view" }] : []),
              { label: DISCARD, icon: Trash2Icon, destructive: true, movesFocus: true, disabled: busy !== null || used, onSelect: () => setDiscarding(true), testId: "template-discard" },
            ]} />
          </ResourceActions>
        </>
      }
      meta={
        <span className="flex flex-wrap gap-x-3 gap-y-0.5">
          <span>{capacityText(system.size_bytes)}</span>
          {system.state === "candidate" && <span>{NEEDS_PREVIEW}</span>}
          {system.state === "stale" && <span>{STALE_DETAIL}</span>}
          {used && <span data-testid="template-blocked">{blockedBy(system.references)}</span>}
        </span>
      }
      data-testid="template-candidate"
      data-system={system.id}
    >
      <ConfirmAction
        title={deleteVersionTitle(null)}
        detail={DELETE_VERSION_DETAIL}
        confirm={DISCARD}
        open={discarding}
        onOpenChange={setDiscarding}
        onConfirm={() => void run("retire", { action: "retire", template: template.id, revision: template.revision, system: system.id })}
        testId="template-discard-confirm"
      />
    </ListCard>
  )
}

/** A published version: whether computers start from it now, who needs it, and making it current, starting a computer
 * from it, or deleting it once nothing needs it. */
function VersionRow({ node, template, system, others, link, dispose, viewHome }: { node: NodeId; template: Template; system: TemplateSystem & { version: number }; others: number; link: (version: number) => void; dispose?: (version: number) => void; viewHome?: () => void }) {
  const { busy, run } = useChange(node)
  const [asking, setAsking] = useState<"current" | "delete" | null>(null)
  const current = template.current === system.version
  const used = system.references.length > 0
  return (
    <ListCard
      icon={<span className="text-xs font-medium tabular-nums">{versionText(system.version)}</span>}
      title={system.notes.trim() || versionText(system.version)}
      pills={
        <>
          {current && <StatusPill size="sm" tone="ok" label={CURRENT} data-testid="template-current" />}
          <SystemAdminPill system={system} />
          <ResourceActions>
            <RowMenu label={`Actions for ${versionText(system.version)}`} testId="template-version-menu" actions={[
              { label: NEW_LINKED, icon: PlusIcon, movesFocus: true, onSelect: () => link(system.version), testId: "template-version-link" },
              ...(dispose ? [{ label: START_DISPOSABLE_ITEM, icon: TimerIcon, movesFocus: true, onSelect: () => dispose(system.version), testId: "template-version-disposable" }] : []),
              ...(viewHome ? [{ label: VIEW_INITIAL_HOME, icon: HouseIcon, movesFocus: true, onSelect: viewHome, testId: "template-initial-home-view" }] : []),
              ...(current ? [] : [{ label: `${MAKE_CURRENT}…`, icon: HistoryIcon, movesFocus: true, disabled: busy !== null, onSelect: () => setAsking("current"), testId: "template-make-current" }]),
              { label: DELETE_VERSION, icon: Trash2Icon, destructive: true, movesFocus: true, disabled: busy !== null || used, onSelect: () => setAsking("delete"), testId: "template-delete-version" },
            ]} />
          </ResourceActions>
        </>
      }
      meta={
        <span className="flex flex-wrap gap-x-3 gap-y-0.5">
          {system.published_ms !== null && <span>Published <When at={system.published_ms} /></span>}
          <span>{capacityText(system.size_bytes)}</span>
          {used && <span data-testid="template-blocked">{blockedBy(system.references)}</span>}
        </span>
      }
      data-testid="template-version"
      data-version={system.version}
    >
      <ConfirmAction
        title={makeCurrentTitle(system.version)}
        detail={makeCurrentDetail(template.name, system.version)}
        confirm={MAKE_CURRENT}
        destructive={false}
        open={asking === "current"}
        onOpenChange={(open) => setAsking(open ? "current" : null)}
        onConfirm={() => void run("revert", { action: "revert", template: template.id, revision: template.revision, version: system.version })}
        testId="template-make-current-confirm"
      />
      <ConfirmAction
        title={deleteVersionTitle(system.version)}
        detail={deleteVersionDetail(template, system.version, others)}
        confirm={DELETE}
        open={asking === "delete"}
        onOpenChange={(open) => setAsking(open ? "delete" : null)}
        onConfirm={() => void run("retire", { action: "retire", template: template.id, revision: template.revision, system: system.id })}
        testId="template-delete-version-confirm"
      />
    </ListCard>
  )
}

/** A system whose deletion did not finish: what it still takes, and deleting it again, which nothing else offers. */
function PendingDeletionRow({ node, template, system }: { node: NodeId; template: Template; system: TemplateSystem }) {
  const { busy, run } = useChange(node)
  const used = system.references.length > 0
  return (
    <ListCard
      icon={Trash2Icon}
      title={system.version === null ? <span>{SEALED} <When at={system.sealed_ms} /></span> : versionText(system.version)}
      pills={
        <>
          <StatusPill size="sm" tone="warn" label={PENDING_DELETION} data-testid="template-system-state" data-state={system.state} />
          <ResourceActions>
            <Button size="sm" variant="outline" disabled={busy !== null || used} aria-busy={busy !== null} className="pointer-coarse:min-h-11" onClick={() => void run("retire", { action: "retire", template: template.id, revision: template.revision, system: system.id })} data-testid="template-finish-deleting">
              {busy === null ? <RotateCcwIcon aria-hidden /> : <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
              {FINISH_DELETING}
            </Button>
          </ResourceActions>
        </>
      }
      meta={
        <span className="flex flex-wrap gap-x-3 gap-y-0.5">
          <span>{capacityText(system.size_bytes)}</span>
          <span>{NOT_DELETED}</span>
          {used && <span data-testid="template-blocked">{blockedBy(system.references)}</span>}
        </span>
      }
      data-testid="template-pending-deletion"
      data-system={system.id}
    />
  )
}

function TemplateView({ node, template, listing }: { node: NodeId; template: Template; listing: Computer[] }) {
  const machine = useApp((state) => machineLabel(state, node))
  const [linking, setLinking] = useState<number | null | undefined>(undefined)
  const [publishing, setPublishing] = useState<number | null>(null)
  const [disposing, setDisposing] = useState<number | null>(null)
  const launches = useApp((state) => launchesOf(nodeComputers(state, node).templates))
  const initialHome = useApp((state) => hasInitialHome(nodeComputers(state, node).templates))
  const [home, setHome] = useState<TemplateSystem | "draft" | null>(null)
  const [reviewed, setReviewed] = useState<{ system: number; summary: string } | null>(null)
  const inSpaces = useItemMenu()
  const { draft, linked, previews } = computersOf(template, listing)
  const viewHome = (system: TemplateSystem | undefined) => (initialHome && system ? () => setHome(system) : undefined)
  const draftBoot = draft?.lifecycle?.boot
  const candidates = candidatesOf(template)
  const versions = versionsOf(template)
  const deleting = pendingDeletionOf(template)
  const description = [machine, template.current === null ? NO_VERSION_PILL : `${CURRENT} ${versionText(template.current)}`].filter(Boolean).join(" · ")
  return (
    <>
      <PageHeader
        title={template.name}
        topic="computers"
        description={description}
        actions={
          <>
            {launches && (
              <Button size="sm" variant="outline" disabled={versions.length === 0} title={versions.length === 0 ? NO_VERSIONS : undefined} className="pointer-coarse:min-h-11" onClick={() => setDisposing(template.current ?? versions[0]?.version ?? null)} data-testid="template-disposable">
                <TimerIcon aria-hidden />
                {START_DISPOSABLE}
              </Button>
            )}
            <Button size="sm" disabled={versions.length === 0} title={versions.length === 0 ? NO_VERSIONS : undefined} className="pointer-coarse:min-h-11" onClick={() => setLinking(null)} data-testid="template-link">
              <PlusIcon aria-hidden />
              {NEW_LINKED}
            </Button>
          </>
        }
      />
      <DraftSection node={node} template={template} draft={draft} inSpaces={inSpaces.actions} editHome={initialHome && draftBoot !== undefined ? () => setHome("draft") : undefined} />
      <Section title={CANDIDATES} count={candidates.length} testId="template-candidates">
        {candidates.length === 0 ? <EmptyState compact>{NO_CANDIDATES}</EmptyState> : (
          <ul className="flex flex-col gap-2">
            {candidates.map((system) => <CandidateRow key={system.id} node={node} template={template} system={system} publish={() => setPublishing(system.id)} viewHome={viewHome(system)} />)}
          </ul>
        )}
      </Section>
      {previews.length > 0 && (
        <Section title={PREVIEWS} count={previews.length} testId="template-previews">
          <ul className="flex flex-col gap-2">{previews.map((computer) => <ComputerCard key={computer.name} node={node} computer={computer} images={null} reachable inSpaces={inSpaces.actions("computer", computer.id)} />)}</ul>
        </Section>
      )}
      <Section title={VERSIONS} count={versions.length} testId="template-versions">
        {versions.length === 0 ? <EmptyState compact>{NO_VERSIONS}</EmptyState> : (
          <ul className="flex flex-col gap-2">
            {versions.map((system) => <VersionRow key={system.id} node={node} template={template} system={system} others={versions.length - 1} link={setLinking} dispose={launches ? setDisposing : undefined} viewHome={viewHome(system)} />)}
          </ul>
        )}
      </Section>
      {deleting.length > 0 && (
        <Section title={PENDING_DELETION} count={deleting.length} testId="template-deleting">
          <ul className="flex flex-col gap-2">{deleting.map((system) => <PendingDeletionRow key={system.id} node={node} template={template} system={system} />)}</ul>
        </Section>
      )}
      <Section title={LINKED_COMPUTERS} count={linked.length} testId="template-linked">
        {linked.length === 0 ? (
          versions.length === 0
            ? <EmptyState compact>{NO_LINKED}</EmptyState>
            : <ActionCard title={NEW_LINKED} detail={NO_LINKED} onClick={() => setLinking(null)} data-testid="template-linked-new" />
        ) : (
          <ul className="flex flex-col gap-2">{linked.map((computer) => <ComputerCard key={computer.name} node={node} computer={computer} images={null} reachable inSpaces={inSpaces.actions("computer", computer.id)} />)}</ul>
        )}
      </Section>
      {linking !== undefined && <LinkedComputerDialog node={node} template={template} draft={draft} version={linking ?? undefined} close={() => setLinking(undefined)} />}
      {disposing !== null && <StartDisposableSheet machines={[node]} start={{ node, source: sourceKey({ kind: "template", template: template.id, version: disposing }) }} close={() => setDisposing(null)} />}
      {publishing !== null && <PublishDialog node={node} template={template} system={publishing} linked={linked} close={() => setPublishing(null)} viewHome={viewHome(template.systems.find((system) => system.id === publishing))} summary={reviewed?.system === publishing ? reviewed.summary : undefined} />}
      {home === "draft" && draftBoot !== undefined && <InitialHomeSheet node={node} template={template} source={{ boot: draftBoot }} title={initialHomeTitle(template.name)} close={() => setHome(null)} />}
      {home !== null && home !== "draft" && <InitialHomeSheet node={node} template={template} source={{ system: home.id }} title={systemHomeTitle(template.name, home.version)} close={(summary) => {
        if (summary) setReviewed({ system: home.id, summary })
        setHome(null)
      }} />}
      {inSpaces.dialogs}
    </>
  )
}

/** Template `id` of `node`: its draft and sealing it, its candidates and previews, its versions, and the computers linked
 * to it. Says why there is none to show while the node is offline, predates templates, or cannot make them. */
export function TemplatePage({ node, id }: { node: NodeId; id: string }) {
  const offline = useApp((state) => nodeOffline(state, node))
  const { listing, error } = useNodeComputers(node, !offline)
  useWatchTemplates(node, !offline)
  const catalog = useApp((state) => nodeComputers(state, node).templates)
  const templatesError = useApp((state) => nodeComputers(state, node).templatesError)
  const refresh = useApp((state) => state.refreshComputers)
  const machine = useApp((state) => machineLabel(state, node)) ?? node
  const template = templatesOf(catalog).find((candidate) => candidate.id === id)
  const retry = () => void refresh(node)
  return (
    <>
      <Link to={COMPUTERS_PATH} search={{ tab: TEMPLATES_TAB }} className="flex items-center gap-1 self-start text-sm text-muted-foreground hover:text-foreground pointer-coarse:min-h-11" data-testid="all-templates">
        <ArrowLeftIcon aria-hidden className="size-4" />
        {ALL_TEMPLATES}
      </Link>
      {offline && <Notice tone="warning" data-testid="template-offline">{listing === null ? OFFLINE_UNLISTED : OFFLINE_LISTED}</Notice>}
      {!offline && error && <FailedRead refusal={error} retry={retry} />}
      {!offline && templatesError && <FailedRead refusal={templatesError} retry={retry} data-testid="templates-failed" />}
      {!offline && catalog === null && !templatesError && <p role="status" className="text-sm text-muted-foreground">{LOADING_TEMPLATES}</p>}
      {catalog?.state === "outdated" && <Notice tone="warning" data-testid="templates-outdated">{templateOutdated(machine)}</Notice>}
      {catalog?.state === "unsupported" && <Notice tone="warning" data-testid="templates-unsupported">{TEMPLATES_UNSUPPORTED}</Notice>}
      {catalog?.state === "ready" && !template && <EmptyState icon={LayersIcon} data-testid="template-missing">{TEMPLATE_NOT_FOUND}</EmptyState>}
      {template && listing && !offline && <TemplateView node={node} template={template} listing={listing} />}
      {template && offline && <PageHeader title={template.name} topic="computers" description={machine} />}
    </>
  )
}

export function TemplateRoute() {
  const params = useParams({ strict: false }) as { node?: string; template?: string }
  const node = nodeIdSchema.safeParse(params.node)
  const id = params.template ?? ""
  if (!node.success) return <EmptyState data-testid="template-missing">{TEMPLATE_NOT_FOUND}</EmptyState>
  return <TemplatePage key={`${node.data}/${id}`} node={node.data} id={id} />
}
