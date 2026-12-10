import { useId, useState } from "react"
import { BrainIcon, PlusIcon, RefreshCwIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "#web/components/ui/alert-dialog"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Label } from "#web/components/ui/label"
import { Section } from "#web/env/env-sections"
import { PageHeader } from "#web/fleet/layout"
import { useNodeLabel } from "#web/hub-credentials/credentials-page"
import { NewCollectionDialog } from "#web/memory/collection-fields"
import { MemoryLink } from "#web/memory/links"
import { MembersDialog } from "#web/memory/members-dialog"
import { useMemoryCollections, type MemoryCollections } from "@/headless/use-memory-collections"
import { DEFAULT_COLLECTION, HUB_MEMORY, type MemoryCollection, type MemoryNode, type MemoryOwner } from "@/memory/api"
import {
  byteSize,
  CANCEL,
  CONTINUE,
  createdBy,
  DELETE,
  deleteCollectionDetail,
  deleteNotesToo,
  deleteTitle,
  HUB_MEMORY_DETAIL,
  LOADING_MEMORY,
  LOCAL_BADGE,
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
  SHARE_DEFAULT_DETAIL,
  SHARE_DEFAULT_TITLE,
  SHARED_DETAIL,
  SHARED_SECTION,
  SYNCED_DETAIL,
  SYNCED_FROM_HUB,
  UNDELETABLE,
  whereShown,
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

/** One collection's row: its name linking to its page, its first line of description, how many notes it holds and
 * where it shows, who made it, and the nodes that sync it. */
function CollectionRow({ memory, collection, title, onManage, onDelete }: { memory: MemoryCollections; collection: MemoryCollection; title: string; onManage?: () => void; onDelete?: () => void }) {
  const nodeLabel = useNodeLabel()
  const shared = collection.kind === "shared"
  return (
    <li className="flex flex-col gap-1.5 py-2.5" data-testid="memory-collection" data-collection={collection.id} data-kind={collection.kind}>
      <div className="flex flex-wrap items-center gap-2">
        <MemoryLink owner={memory.owner} collection={collection.id} testId="memory-collection-link"><span className="font-mono text-sm break-all">{title}</span></MemoryLink>
        {collection.sensitive && <StatusPill size="sm" tone="warn" label={SENSITIVE} data-testid="memory-sensitive" />}
        {!shared && <StatusPill size="sm" label={LOCAL_BADGE} />}
        {collection.mirrored_from !== undefined && <StatusPill size="sm" tone="busy" label={SYNCED_FROM_HUB} title={SYNCED_DETAIL} data-testid="memory-mirrored" />}
      </div>
      {collection.description && <span className="text-xs text-muted-foreground" data-testid="memory-collection-description">{firstLine(collection.description)}</span>}
      <span className="text-xs text-muted-foreground" data-testid="memory-collection-meta">
        {[noteCount(collection.note_count), byteSize(collection.bytes), shared && whereShown(collection), shared && createdBy(collection, nodeLabel)].filter(Boolean).join(" · ")}
      </span>
      <Members members={collection.members} />
      {(onManage || onDelete) && (
        <div className="flex flex-wrap gap-2">
          {onManage && <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={onManage} data-testid="memory-manage-nodes">{MANAGE_NODES}</Button>}
          {onDelete && (
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={collection.id === DEFAULT_COLLECTION} title={collection.id === DEFAULT_COLLECTION ? UNDELETABLE : undefined} onClick={onDelete} data-testid="memory-delete-collection">
              {DELETE}
            </Button>
          )}
        </div>
      )}
    </li>
  )
}

/** Asks before deleting a shared collection, and for one with notes asks again that its notes go too. */
function DeleteCollection({ collection, onDelete, onClose }: { collection: MemoryCollection; onDelete: (withNotes: boolean) => void; onClose: () => void }) {
  const id = useId()
  const [withNotes, setWithNotes] = useState(false)
  const holdsNotes = collection.note_count > 0
  return (
    <AlertDialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{deleteTitle(collection.id)}</AlertDialogTitle>
          <AlertDialogDescription>{deleteCollectionDetail(collection.members.map((member) => member.label))}</AlertDialogDescription>
        </AlertDialogHeader>
        {holdsNotes && (
          <div className="flex items-center gap-2 text-sm">
            <Checkbox id={id} checked={withNotes} onCheckedChange={(checked) => setWithNotes(checked === true)} data-testid="memory-delete-notes-too" />
            <Label htmlFor={id}>{deleteNotesToo(collection.note_count)}</Label>
          </div>
        )}
        <AlertDialogFooter>
          <AlertDialogCancel>{CANCEL}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" disabled={holdsNotes && !withNotes} onClick={() => onDelete(holdsNotes)} data-testid="memory-delete-confirm">{DELETE}</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

/** Asks before managing the nodes of `default`, since each node added merges its own default notes into it. */
function ShareDefault({ onContinue, onClose }: { onContinue: () => void; onClose: () => void }) {
  return (
    <AlertDialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{SHARE_DEFAULT_TITLE}</AlertDialogTitle>
          <AlertDialogDescription>{SHARE_DEFAULT_DETAIL}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{CANCEL}</AlertDialogCancel>
          <AlertDialogAction onClick={onContinue} data-testid="memory-share-default-confirm">{CONTINUE}</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

/** Every collection of one machine's memory: the shared ones, then each project's own by project. On the hub, shared
 * ones are created, deleted, and given to nodes here. */
function MemoryCollectionsBody({ memory }: { memory: MemoryCollections }) {
  const hub = memory.owner === HUB_MEMORY
  const [managing, setManaging] = useState<string | null>(null)
  const [confirmingDefault, setConfirmingDefault] = useState(false)
  const [deleting, setDeleting] = useState<MemoryCollection | null>(null)
  const { view } = memory
  const manageable = (collection: MemoryCollection) => hub && collection.mirrored_from === undefined
  return (
    <>
      {memory.notice && <p role="status" className="text-sm text-muted-foreground" data-testid="memory-notice">{memory.notice}</p>}
      {memory.failure && <Notice tone="danger" role="alert" data-testid="memory-failed">{memory.failure}</Notice>}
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
                    collection={collection}
                    title={collection.id}
                    {...(manageable(collection) ? { onManage: () => (collection.id === DEFAULT_COLLECTION ? setConfirmingDefault(true) : setManaging(collection.id)), onDelete: () => setDeleting(collection) } : {})}
                  />
                ))}
              </ul>
            )}
          </Section>
          <Section title={LOCAL_SECTION} detail={LOCAL_DETAIL} testId="memory-local">
            {memory.local.length === 0 ? <EmptyState compact icon={BrainIcon}>{NO_LOCAL}</EmptyState> : memory.local.map((group) => (
              <div key={group.project} className="flex flex-col" data-testid="memory-project" data-project={group.project}>
                <h3 className="pt-2 text-sm font-medium text-muted-foreground">{group.project}</h3>
                <ul className="flex flex-col divide-y">
                  {group.collections.map((collection) => <CollectionRow key={collection.id} memory={memory} collection={collection} title={collection.project ?? collection.id} />)}
                </ul>
              </div>
            ))}
          </Section>
        </div>
      )}
      {confirmingDefault && <ShareDefault onClose={() => setConfirmingDefault(false)} onContinue={() => { setConfirmingDefault(false); setManaging(DEFAULT_COLLECTION) }} />}
      {managing !== null && <MembersDialog collection={managing} onClose={() => setManaging(null)} onChanged={memory.reload} />}
      {deleting !== null && <DeleteCollection collection={deleting} onClose={() => setDeleting(null)} onDelete={(withNotes) => void memory.remove(deleting, withNotes)} />}
    </>
  )
}

/** The hub's memory: what its learners and dreamers filed, for auditing and correcting by hand. */
export function HubMemoryPage() {
  const memory = useMemoryCollections(HUB_MEMORY)
  const [creating, setCreating] = useState(false)
  return (
    <>
      <PageHeader
        title={MEMORY_TITLE}
        topic="memory"
        description={HUB_MEMORY_DETAIL}
        actions={
          <>
            {memory.view.state === "ready" && (
              <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setCreating(true)} data-testid="memory-new-collection-open">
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
      <MemoryCollectionsBody memory={memory} />
      {creating && <NewCollectionDialog memory={memory} onClose={() => setCreating(false)} />}
    </>
  )
}

/** A node's memory, under its page's tabs. */
export function NodeMemoryPage({ node }: { node: MemoryOwner }) {
  const memory = useMemoryCollections(node)
  return (
    <div className="flex flex-col gap-3" data-testid="node-memory">
      <p className="text-sm text-muted-foreground">{NODE_MEMORY_DETAIL}</p>
      <MemoryCollectionsBody memory={memory} />
    </div>
  )
}
