import { useState, type ReactNode } from "react"
import { Link, useRouterState } from "@tanstack/react-router"
import { BrainIcon, HistoryIcon, PlusIcon, RefreshCwIcon, Trash2Icon, UsersIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Section } from "#web/env/env-sections"
import { PageHeader } from "#web/fleet/layout"
import { useNodeLabel } from "#web/hub-provider-accounts/provider-accounts-page"
import { ActivitySection, HubActivity } from "#web/memory/activity"
import { NewCollectionDialog } from "#web/memory/collection-fields"
import { ACTIVITY_VIEW, MemoryLink } from "#web/memory/links"
import { MembersDialog } from "#web/memory/members-dialog"
import { DeleteCollectionDialog } from "#web/memory/delete-collection-dialog"
import { MemoryQuickSearch } from "#web/memory/quick-search"
import { Dotted, WhereShown } from "#web/memory/where-shown"
import { useMemoryProjects, type MemoryProjects } from "@/headless/use-memory-collection"
import { useMemoryCollections, type MemoryCollections } from "@/headless/use-memory-collections"
import { DEFAULT_COLLECTION, HUB_MEMORY, type MemoryCollection, type MemoryNode, type MemoryOwner } from "@/memory/api"
import {
  ACTIVITY,
  actionsFor,
  createdBy,
  DELETE,
  HUB_MEMORY_DETAIL,
  HIDDEN_HERE,
  LOADING_MEMORY,
  localName,
  LOCAL_DETAIL,
  LOCAL_SECTION,
  MANAGE_NODES,
  MEMORY_READ_ONLY,
  MEMORY_TITLE,
  MEMORY_UNSUPPORTED,
  NEW_COLLECTION,
  NO_LOCAL,
  NO_MEMORY_GRANT,
  NO_SHARED,
  NODE_MEMORY_DETAIL,
  noteCount,
  OFFLINE_MEMBER,
  REFRESH,
  SENSITIVE,
  SHARED_DETAIL,
  SHARED_SECTION,
  SYNCED_DETAIL,
  SYNCED_FROM_HUB,
  tokenCount,
} from "@/memory/text"

const firstLine = (text: string) => text.split("\n", 1)[0] ?? ""

function memberLabel(member: MemoryNode) {
  const notes = [!member.online && OFFLINE_MEMBER, !member.memory_allowed && NO_MEMORY_GRANT].filter(Boolean)
  return notes.length === 0 ? member.label : `${member.label} (${notes.join(", ")})`
}

function Members({ members }: { members: readonly MemoryNode[] }) {
  if (members.length === 0) return null
  return (
    <div className="flex flex-wrap gap-1" data-testid="memory-members-list">
      {members.map((member) => (
        <StatusPill key={member.id} size="sm" tone={!member.memory_allowed ? "warn" : member.online ? "ok" : "muted"} label={memberLabel(member)} data-testid="memory-member" data-node={member.id} data-online={member.online} />
      ))}
    </div>
  )
}

/** A shared collection's actions on the hub: which nodes sync it, and deleting it unless it is `default`. Both open a
 * dialog, which keeps the keyboard. */
function CollectionActions({ collection, onManage, onDelete }: { collection: MemoryCollection; onManage: () => void; onDelete: () => void }) {
  const actions: RowAction[] = [{ label: MANAGE_NODES, icon: UsersIcon, movesFocus: true, onSelect: onManage, testId: "memory-manage-nodes" }]
  if (collection.id !== DEFAULT_COLLECTION) actions.push({ label: DELETE, icon: Trash2Icon, destructive: true, movesFocus: true, onSelect: onDelete, testId: "memory-delete-collection" })
  return <RowMenu label={actionsFor(collection.id)} actions={actions} />
}

/** One collection's row: its name linking to its page, its first line of description, how many notes it holds and
 * where it shows, who made it, and the nodes that sync it. */
function CollectionRow({ memory, projects, collection, title, project, actions }: { memory: MemoryCollections; projects: MemoryProjects; collection: MemoryCollection; title: string; project?: string; actions?: ReactNode }) {
  const nodeLabel = useNodeLabel()
  const shared = collection.kind === "shared"
  return (
    <li className="flex items-start gap-2 py-2.5" data-testid="memory-collection" data-collection={collection.id} data-kind={collection.kind} data-project={project}>
      <div className="flex min-w-0 flex-1 flex-col gap-1.5">
        <div className="flex flex-wrap items-center gap-2">
          <MemoryLink owner={memory.owner} collection={collection.id} testId="memory-collection-link"><span className="font-mono text-sm break-all">{title}</span></MemoryLink>
          {collection.sensitive && <StatusPill size="sm" tone="warn" label={SENSITIVE} data-testid="memory-sensitive" />}
          {shared && collection.used_here === false && <StatusPill size="sm" tone="muted" label={HIDDEN_HERE} />}
          {collection.mirrored_from !== undefined && <StatusPill size="sm" tone="busy" label={SYNCED_FROM_HUB} title={SYNCED_DETAIL} data-testid="memory-mirrored" />}
        </div>
        {collection.description && <span className="text-xs text-muted-foreground" data-testid="memory-collection-description">{firstLine(collection.description)}</span>}
        <span className="text-xs text-muted-foreground" data-testid="memory-collection-meta">
          <Dotted parts={[noteCount(collection.note_count), tokenCount(collection.tokens), shared && <WhereShown collection={collection} projects={projects} />, shared && createdBy(collection, nodeLabel)]} />
        </span>
        <Members members={collection.members} />
      </div>
      {actions}
    </li>
  )
}

/** Every collection of one machine's memory: the shared ones, then each project's own. On the hub, shared ones are
 * created, deleted, and given to nodes here. */
function MemoryCollectionsBody({ memory, projects }: { memory: MemoryCollections; projects: MemoryProjects }) {
  const hub = memory.owner === HUB_MEMORY
  const [managing, setManaging] = useState<string | null>(null)
  const [deleting, setDeleting] = useState<string | null>(null)
  const [deleteError, setDeleteError] = useState("")
  const { view } = memory
  const managedCollection = memory.shared.find((collection) => collection.id === managing)
  const selected = memory.shared.find((collection) => collection.id === deleting)
  const manageable = (collection: MemoryCollection) => hub && collection.mirrored_from === undefined
  return (
    <>
      {memory.notice && <p role="status" className="text-sm text-muted-foreground" data-testid="memory-notice">{memory.notice}</p>}
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_MEMORY}</p>}
      {view.state === "unsupported" && <Notice tone="info" data-testid="memory-unsupported">{MEMORY_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="memory-unreadable">{view.message}</Notice>}
      {view.state === "ready" && (
        <div className="flex flex-col gap-6">
          {!view.canWrite && <Notice tone="info" data-testid="memory-read-only">{MEMORY_READ_ONLY}</Notice>}
          <Section title={SHARED_SECTION} detail={SHARED_DETAIL} testId="memory-shared">
            {memory.shared.length === 0 ? <EmptyState compact icon={BrainIcon}>{NO_SHARED}</EmptyState> : (
              <ul className="flex flex-col divide-y">
                {memory.shared.map((collection) => (
                  <CollectionRow
                    key={collection.id}
                    memory={memory}
                    projects={projects}
                    collection={collection}
                    title={collection.id}
                    actions={manageable(collection) && view.canWrite && (
                      <CollectionActions collection={collection} onManage={() => setManaging(collection.id)} onDelete={() => { setDeleteError(""); setDeleting(collection.id) }} />
                    )}
                  />
                ))}
              </ul>
            )}
          </Section>
          <Section title={LOCAL_SECTION} detail={LOCAL_DETAIL} testId="memory-local">
            {memory.local.length === 0 ? <EmptyState compact icon={BrainIcon}>{NO_LOCAL}</EmptyState> : (
              <ul className="flex flex-col divide-y">
                {memory.local.map((group) => group.collections.map((collection) => (
                  <CollectionRow key={collection.id} memory={memory} projects={projects} collection={collection} title={localName(collection, memory.collections)} project={group.project} />
                )))}
              </ul>
            )}
          </Section>
          {!hub && <ActivitySection owner={memory.owner} collection={null} collections={memory.collections} />}
        </div>
      )}
      {managedCollection && <MembersDialog collection={managedCollection} onClose={() => setManaging(null)} onChanged={(notice) => (notice === null ? memory.reload() : memory.changed(notice))} />}
      {selected && manageable(selected) && view.state === "ready" && view.canWrite && (
        <DeleteCollectionDialog
          key={JSON.stringify([view.read.revision, selected])}
          catalog={view.read}
          collection={selected}
          projects={projects}
          error={deleteError}
          setError={setDeleteError}
          onClose={() => setDeleting(null)}
          onDeleted={(notice) => { setDeleting(null); memory.changed(notice) }}
          onRefused={memory.reload}
        />
      )}
    </>
  )
}

/** The hub's memory: what its learners and dreamers filed, for auditing and correcting by hand. */
export function HubMemoryPage() {
  const notice = useRouterState({ select: (state) => state.location.state.memoryNotice })
  const view = useRouterState({ select: (state) => state.location.search.view })
  const memory = useMemoryCollections(HUB_MEMORY, notice ?? null)
  const projects = useMemoryProjects(HUB_MEMORY)
  const [creating, setCreating] = useState(false)
  if (view === ACTIVITY_VIEW) return <HubActivity memory={memory} />
  return (
    <>
      <PageHeader
        title={MEMORY_TITLE}
        topic="memory"
        description={HUB_MEMORY_DETAIL}
        actions={
          <>
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" asChild>
              <Link to="/hub/memory" search={{ view: ACTIVITY_VIEW }} title={ACTIVITY} data-testid="memory-activity-open">
                <HistoryIcon />
                <span className="max-sm:sr-only">{ACTIVITY}</span>
              </Link>
            </Button>
            {memory.view.state === "ready" && (
              <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setCreating(true)} title={NEW_COLLECTION} data-testid="memory-new-collection-open">
                <PlusIcon />
                <span className="max-sm:sr-only">{NEW_COLLECTION}</span>
              </Button>
            )}
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={memory.reload} title={REFRESH} data-testid="memory-refresh">
              <RefreshCwIcon />
              <span className="max-sm:sr-only">{REFRESH}</span>
            </Button>
          </>
        }
      />
      <MemoryQuickSearch owner={HUB_MEMORY} collections={memory.collections} />
      <MemoryCollectionsBody memory={memory} projects={projects} />
      {creating && <NewCollectionDialog memory={memory} projects={projects} onClose={() => setCreating(false)} />}
    </>
  )
}

/** A node's memory, under its page's tabs. */
export function NodeMemoryPage({ node }: { node: MemoryOwner }) {
  const memory = useMemoryCollections(node)
  const projects = useMemoryProjects(node)
  return (
    <div className="flex flex-col gap-3" data-testid="node-memory">
      <p className="text-sm text-muted-foreground">{NODE_MEMORY_DETAIL}</p>
      {memory.view.state !== "unsupported" && <MemoryQuickSearch owner={node} collections={memory.collections} />}
      <MemoryCollectionsBody memory={memory} projects={projects} />
    </div>
  )
}
