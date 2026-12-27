import { useState, type ReactNode } from "react"
import { Link, useRouterState } from "@tanstack/react-router"
import { BrainIcon, FolderIcon, HistoryIcon, PlusIcon, RefreshCwIcon, Trash2Icon, UsersIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, pressedOutsideControls, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { PageHeader } from "#web/fleet/layout"
import { NodePicker } from "#web/fleet/node-picker"
import { useNodeLabel } from "#web/hub-provider-accounts/providers-page"
import { ActivitySection, HubActivity } from "#web/memory/activity"
import { NewCollectionDialog } from "#web/memory/collection-fields"
import { ACTIVITY_VIEW, MemoryLink, useMemoryNavigate, useMemoryTab } from "#web/memory/links"
import { MembersDialog } from "#web/memory/members-dialog"
import { DeleteCollectionDialog } from "#web/memory/delete-collection-dialog"
import { MemoryQuickSearch } from "#web/memory/quick-search"
import { Dotted, WhereShown } from "#web/memory/where-shown"
import { ItemPlace, PageFoot, ScopedPage, useHeld, useItemMenu, useSpacesOf } from "#web/spaces/page-scope"
import { collectionItem, useMemoryProjects, type MemoryProjects } from "@/headless/use-memory-collection"
import { useMemoryCollections, type MemoryCollections } from "@/headless/use-memory-collections"
import { DEFAULT_COLLECTION, HUB_MEMORY, type MemoryCollection, type MemoryNode, type MemoryOwner } from "@/memory/api"
import {
  ACTIVITY,
  actionsFor,
  createdBy,
  DELETE,
  HIDDEN_HERE,
  LOADING_MEMORY,
  localName,
  LOCAL_DETAIL,
  LOCAL_SECTION,
  LOCAL_UNPLACED,
  MANAGE_NODES,
  MEMORY_READ_ONLY,
  MEMORY_TITLE,
  MEMORY_UNSUPPORTED,
  NEW_COLLECTION,
  NO_LOCAL,
  NO_MEMORY_GRANT,
  NO_SHARED,
  noteCount,
  OFFLINE_MEMBER,
  projectName,
  REFRESH,
  SENSITIVE,
  SHARED_DETAIL,
  SHARED_SECTION,
  SYNCED_DETAIL,
  SYNCED_FROM_HUB,
  tokenCount,
} from "@/memory/text"

const firstLine = (text: string) => text.split("\n", 1)[0] ?? ""
/** The project whose own notes `collection` holds. */
const projectOf = (collection: MemoryCollection, projects: MemoryProjects) => collectionItem(collection, projects)?.item ?? ""

function memberLabel(member: MemoryNode) {
  const notes = [!member.online && OFFLINE_MEMBER, !member.memory_allowed && NO_MEMORY_GRANT].filter(Boolean)
  return notes.length === 0 ? member.label : `${member.label} (${notes.join(", ")})`
}

function Members({ members }: { members: readonly MemoryNode[] }) {
  if (members.length === 0) return null
  return (
    <div className="flex flex-wrap gap-1 pt-1" data-testid="memory-members-list">
      {members.map((member) => (
        <StatusPill key={member.id} size="sm" tone={!member.memory_allowed ? "warn" : member.online ? "ok" : "muted"} label={memberLabel(member)} data-testid="memory-member" data-node={member.id} data-online={member.online} />
      ))}
    </div>
  )
}

/** A shared collection's actions on the hub: which nodes sync it, which spaces have it, and deleting it unless it is
 * `default`. Each opens a dialog, which keeps the keyboard. One of another space only leaves this one. */
function CollectionActions({ collection, inSpaces, sharedIn, onManage, onDelete }: { collection: MemoryCollection; inSpaces: RowAction[]; sharedIn: boolean; onManage: () => void; onDelete: () => void }) {
  if (sharedIn) return inSpaces.length > 0 && <RowMenu label={actionsFor(collection.id)} actions={inSpaces} />
  const actions: RowAction[] = [{ label: MANAGE_NODES, icon: UsersIcon, movesFocus: true, onSelect: onManage, testId: "memory-manage-nodes" }, ...inSpaces]
  if (collection.id !== DEFAULT_COLLECTION) actions.push({ label: DELETE, icon: Trash2Icon, destructive: true, movesFocus: true, onSelect: onDelete, testId: "memory-delete-collection" })
  return <RowMenu label={actionsFor(collection.id)} actions={actions} />
}

function CollectionRow({ memory, projects, collection, title, place, project, creator, actions }: { memory: MemoryCollections; projects: MemoryProjects; collection: MemoryCollection; title: string; place: ReactNode; project?: string; creator?: string; actions?: ReactNode }) {
  const go = useMemoryNavigate(memory.owner)
  const shared = collection.kind === "shared"
  return (
    <ListCard
      icon={shared ? BrainIcon : FolderIcon}
      title={<MemoryLink owner={memory.owner} collection={collection.id} testId="memory-collection-link"><span className="font-mono text-sm break-all">{title}</span></MemoryLink>}
      pills={
        <>
          {place}
          {collection.sensitive && <StatusPill size="sm" tone="warn" label={SENSITIVE} data-testid="memory-sensitive" />}
          {shared && collection.used_here === false && <StatusPill size="sm" tone="muted" label={HIDDEN_HERE} />}
          {collection.mirrored_from !== undefined && <StatusPill size="sm" tone="busy" label={SYNCED_FROM_HUB} title={SYNCED_DETAIL} data-testid="memory-mirrored" />}
        </>
      }
      meta={collection.description && <span data-testid="memory-collection-description">{firstLine(collection.description)}</span>}
      menu={actions}
      className="cursor-pointer hover:bg-accent/40"
      onClick={(event) => { if (pressedOutsideControls(event)) go.collection(collection.id) }}
      data-testid="memory-collection"
      data-collection={collection.id}
      data-kind={collection.kind}
      data-project={project}
    >
      <span className="text-xs wrap-anywhere text-muted-foreground" data-testid="memory-collection-meta">
        <Dotted parts={[noteCount(collection.note_count), tokenCount(collection.tokens), shared && <WhereShown collection={collection} projects={projects} />, creator]} />
      </span>
      <Members members={collection.members} />
    </ListCard>
  )
}

/** The collections `memory` lists, by kind. `unplaced` tells that they leave out all project notes, as the page of a space
 * cannot tell which ones it has. */
function MemoryCollectionsBody({ memory, projects, unplaced = false }: { memory: MemoryCollections; projects: MemoryProjects; unplaced?: boolean }) {
  const hub = memory.owner === HUB_MEMORY
  const nodeLabel = useNodeLabel()
  const tab = useMemoryTab(memory.owner)
  const navigate = useMemoryNavigate(memory.owner)
  const held = useHeld()
  const inSpaces = useItemMenu()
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
        <Tabs value={tab} onValueChange={(value) => navigate.list(value === "local" ? "local" : "shared")} className="gap-4">
          {!view.canWrite && <Notice tone="info" data-testid="memory-read-only">{MEMORY_READ_ONLY}</Notice>}
          <TabsList aria-label="Memory collections" variant="line" className="pointer-coarse:min-h-11">
            <TabsTrigger value="local" data-testid="memory-tab-local">{LOCAL_SECTION}{!unplaced && ` · ${memory.local.length}`}</TabsTrigger>
            <TabsTrigger value="shared" data-testid="memory-tab-shared">{SHARED_SECTION} · {memory.shared.length}</TabsTrigger>
          </TabsList>
          <TabsContent value="shared" onFocus={inSpaces.keepFocus} className="space-y-3" data-testid="memory-shared">
            <p className="text-muted-foreground">{SHARED_DETAIL}</p>
            {memory.shared.length === 0 ? <EmptyState compact icon={BrainIcon}>{NO_SHARED}</EmptyState> : (
              <ul className="flex flex-col gap-2">
                {memory.shared.map((collection) => (
                  <CollectionRow
                    key={collection.id}
                    memory={memory}
                    projects={projects}
                    collection={collection}
                    title={collection.id}
                    place={hub && <ItemPlace kind="memory" id={collection.id} />}
                    creator={createdBy(collection, nodeLabel)}
                    actions={manageable(collection) && view.canWrite && (
                      <CollectionActions collection={collection} inSpaces={inSpaces.actions("memory", collection.id)} sharedIn={held.sharedIn("memory", collection.id)} onManage={() => setManaging(collection.id)} onDelete={() => { setDeleteError(""); setDeleting(collection.id) }} />
                    )}
                  />
                ))}
              </ul>
            )}
          </TabsContent>
          <TabsContent value="local" className="space-y-3" data-testid="memory-local">
            <p className="text-muted-foreground">{LOCAL_DETAIL}</p>
            {unplaced && <Notice tone="warning" data-testid="memory-unplaced">{LOCAL_UNPLACED}</Notice>}
            {!unplaced && memory.local.length === 0 && <EmptyState compact icon={BrainIcon}>{NO_LOCAL}</EmptyState>}
            {memory.local.length > 0 && (
              <ul className="flex flex-col gap-2">
                {memory.local.map((collection) => (
                  <CollectionRow key={collection.id} memory={memory} projects={projects} collection={collection} title={localName(collection, memory.collections)} place={hub && <ItemPlace kind="project" id={projectOf(collection, projects)} />} project={projectName(collection.project ?? collection.id)} />
                ))}
              </ul>
            )}
          </TabsContent>
        </Tabs>
      )}
      {!hub && view.state === "ready" && <ActivitySection owner={memory.owner} collection={null} collections={memory.collections} />}
      {inSpaces.dialogs}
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

/** What the page lists of `everything`: the collections of its space, those shared with it, and the notes of its projects.
 * `rows` gives the spaces of all collections of the tab `kind`. */
function useMemoryHere(everything: MemoryCollections, projects: MemoryProjects, kind: MemoryCollection["kind"]) {
  const { space, pick, spacesOf } = useHeld()
  const held = useSpacesOf("memory", everything.shared.map(({ id }) => id))
  const unread = space !== null && projects.projects === null
  const notes = unread ? [] : everything.local
  const memory: MemoryCollections = {
    ...everything,
    view: unread && !projects.failed && everything.view.state === "ready" ? { state: "loading" } : everything.view,
    shared: pick("memory", everything.shared, ({ id }) => id),
    local: pick("project", notes, (collection) => projectOf(collection, projects)),
  }
  return { memory, unplaced: unread, rows: kind === "shared" ? held : notes.map((collection) => spacesOf("project", projectOf(collection, projects))) }
}

/** The hub's memory: what its learners and dreamers filed, for auditing and correcting by hand. */
export function HubMemoryPage() {
  const tab = useMemoryTab(HUB_MEMORY)
  const notice = useRouterState({ select: (state) => state.location.state.memoryNotice })
  const view = useRouterState({ select: (state) => state.location.search.view })
  const projects = useMemoryProjects(HUB_MEMORY)
  const { memory, unplaced, rows } = useMemoryHere(useMemoryCollections(HUB_MEMORY, notice ?? null), projects, tab)
  const { space } = useHeld()
  const [creating, setCreating] = useState(false)
  if (view === ACTIVITY_VIEW && space === null) return <HubActivity memory={memory} projects={projects} />
  return (
    <ScopedPage id="memory">
      <PageHeader
        title={MEMORY_TITLE}
        topic="memory"
        actions={
          <>
            {space === null && (
              <>
                <NodePicker current={HUB_MEMORY} section="memory" />
                <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" asChild>
                  <Link to="/hub/memory" search={{ view: ACTIVITY_VIEW, tab: tab === "local" ? tab : undefined }} title={ACTIVITY} data-testid="memory-activity-open">
                    <HistoryIcon />
                    <span className="max-sm:sr-only">{ACTIVITY}</span>
                  </Link>
                </Button>
              </>
            )}
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={memory.reload} title={REFRESH} data-testid="memory-refresh">
              <RefreshCwIcon />
              <span className="max-sm:sr-only">{REFRESH}</span>
            </Button>
            {tab === "shared" && memory.canWrite && (
              <Button size="sm" className="pointer-coarse:min-h-11" onClick={() => setCreating(true)} title={NEW_COLLECTION} data-testid="memory-new-collection-open">
                <PlusIcon />
                <span className="max-sm:sr-only">{NEW_COLLECTION}</span>
              </Button>
            )}
          </>
        }
      />
      <MemoryQuickSearch owner={HUB_MEMORY} collections={memory.collections} projects={projects} />
      <MemoryCollectionsBody memory={memory} projects={projects} unplaced={unplaced} />
      <PageFoot rows={rows} />
      {creating && <NewCollectionDialog memory={memory} projects={projects} onClose={() => setCreating(false)} />}
    </ScopedPage>
  )
}

/** A node's memory, under its page's tabs. */
export function NodeMemoryPage({ node }: { node: MemoryOwner }) {
  const memory = useMemoryCollections(node)
  const projects = useMemoryProjects(node)
  return (
    <div className="flex flex-col gap-3" data-testid="node-memory">
      {memory.view.state === "ready" && <MemoryQuickSearch owner={node} collections={memory.collections} projects={projects} />}
      <MemoryCollectionsBody memory={memory} projects={projects} />
    </div>
  )
}
