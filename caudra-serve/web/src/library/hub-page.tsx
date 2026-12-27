import { Suspense, useId, useMemo, useState } from "react"
import { DownloadIcon, PencilIcon, PlusIcon, Trash2Icon, UploadIcon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { RefreshButton } from "#web/components/surfaces/panel-header"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Label } from "#web/components/ui/label"
import { Switch } from "#web/components/ui/switch"
import { Section } from "#web/env/env-sections"
import { PageHeader } from "#web/fleet/layout"
import { ManageNodes, ResourceActions, useNodeLabel } from "#web/hub-provider-accounts/providers-page"
import { BulkDialog } from "#web/library/bulk-dialog"
import { ImportWizard } from "#web/library/import-wizard"
import { EntryEditor } from "#web/library/node-library-page"
import { UploadWizard } from "#web/library/upload-wizard"
import { AccessFailure, ItemAccess, useItemAccess, type AccessList } from "#web/spaces/item-access"
import { useHubLibrary, type HubLibrary } from "@/headless/use-hub-library"
import { useLibraryBulk, type LibraryBulk } from "@/headless/use-library-bulk"
import { hubSource, type EditorSource } from "@/headless/use-library-editor"
import { BULK_ACTIONS, HUB_KIND, LIBRARY_KINDS, type Holder, type HubLibraryEntry, type LibraryKind } from "@/library/api"
import {
  actionsFor,
  ALL_NODES,
  ALL_NODES_DETAIL,
  ALL_NODES_ON,
  BULK_WORDS,
  CLEAR_SELECTION,
  DELETE,
  deleteHubDetail,
  deleteOwnHubDetail,
  deleteTitle,
  EDIT,
  editEntryTitle,
  HOLDER_LABELS,
  holderText,
  HUB_LIBRARY_DETAIL,
  hubLibraryWords,
  hubName,
  IMPORT_FROM_NODES,
  KIND_DETAILS,
  KIND_TITLES,
  LIBRARY_TITLE,
  LOADING_LIBRARY,
  newEntryTitle,
  NO_HUB_ENTRIES,
  problemWords,
  sameNameWarning,
  selectAllOf,
  selectedCount,
  selectEntry,
  SHARE_OWN_DETAIL,
  shareOwnTitle,
  SHOW_CLASH,
  SOURCE_DETAILS,
  SOURCE_LABELS,
  THIS_HUB,
  THROUGH_ALL_NODES,
  UPLOAD_ENTRIES,
} from "@/library/text"
import { SELF_NODE } from "@/lib/node"

const HOLDER_TONES: Record<Holder["status"], PillTone> = { current: "ok", pending: "busy", failed: "error", offline: "muted", withheld: "warn" }
const entryName = ({ source, kind, name }: HubLibraryEntry) => source === "library" && kind !== "command" ? hubName(name) : name

function HolderPills({ holders, label }: { holders: readonly Holder[]; label: (holder: string) => string }) {
  return holders.map((holder) => (
    <StatusPill
      key={holder.holder}
      size="sm"
      tone={HOLDER_TONES[holder.status]}
      label={`${label(holder.holder)}: ${HOLDER_LABELS[holder.status]}`}
      title={holderText(label(holder.holder), holder)}
      data-testid="hub-library-holder"
      data-holder={holder.holder}
      data-status={holder.status}
      data-via={holder.via}
    />
  ))
}

/** Who holds an entry: those given it, then those that hold it only as nodes this hub manages while it goes to all. */
function Holders({ entry, label }: { entry: HubLibraryEntry; label: (holder: string) => string }) {
  const assigned = entry.holders.filter((holder) => holder.via === "assigned")
  const implied = entry.holders.filter((holder) => holder.via === "all_nodes")
  if (entry.holders.length === 0) return null
  return (
    <div className="flex flex-wrap items-center gap-1">
      <HolderPills holders={assigned} label={label} />
      {implied.length > 0 && <span className="text-xs text-muted-foreground">{THROUGH_ALL_NODES}</span>}
      <HolderPills holders={implied} label={label} />
    </div>
  )
}

function EntryRow({ library, bulk, kind, entry, access, label, onEdit, onDelete }: { library: HubLibrary; bulk: LibraryBulk; kind: LibraryKind; entry: HubLibraryEntry; access: AccessList | null; label: (holder: string) => string; onEdit: () => void; onDelete: () => void }) {
  const id = useId()
  const own = entry.source === "own"
  const name = entryName(entry)
  const [confirmShare, setConfirmShare] = useState(false)
  return (
    <li id={`entry-${entry.id}`} className="flex scroll-mt-16 items-start gap-3 py-2.5" data-testid="hub-library-entry" data-entry={entry.id} data-name={entry.name} data-source={entry.source}>
      <Checkbox checked={bulk.chosen.has(entry.id)} onCheckedChange={(checked) => bulk.choose([entry.id], checked === true)} aria-label={selectEntry(name)} className="mt-1 pointer-coarse:size-5" data-testid="hub-library-select" />
      <div className="flex min-w-0 flex-1 flex-col gap-1.5">
        <div className="flex flex-wrap items-center gap-2">
          <span className="font-mono text-sm break-all" data-testid="hub-library-entry-name">{name}</span>
          <StatusPill size="sm" tone={own ? "busy" : "muted"} label={SOURCE_LABELS[entry.source]} title={SOURCE_DETAILS[entry.source]} data-testid="hub-library-source" />
          <ResourceActions>
            <div className="flex items-center gap-2">
              <Switch
                id={`${id}-all`}
                checked={entry.all_nodes}
                disabled={library.switching || (entry.problem !== undefined && !entry.all_nodes)}
                onCheckedChange={(on) => { if (own && on) setConfirmShare(true); else void library.setAllNodes(entry, on) }}
                aria-describedby={`${id}-all-detail`}
                data-testid="hub-library-all-nodes"
              />
              <Label htmlFor={`${id}-all`} className="text-sm">{ALL_NODES}</Label>
              <span id={`${id}-all-detail`} className="sr-only">{ALL_NODES_DETAIL}</span>
              {confirmShare && <ConfirmAction open onOpenChange={setConfirmShare} title={shareOwnTitle(entry.name)} detail={SHARE_OWN_DETAIL} confirm={BULK_WORDS.all_nodes_on.run} destructive={false} onConfirm={() => void library.setAllNodes(entry, true)} testId="hub-library-share-confirm" />}
            </div>
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={onEdit} data-testid="hub-library-edit"><PencilIcon />{EDIT}</Button>
            <ManageNodes
              resource={{ kind: HUB_KIND[kind], id: entry.id }}
              name={entry.name}
              lendable={entry.problem === undefined}
              {...(own ? {} : { hub: { on: entry.holders.some((holder) => holder.holder === SELF_NODE), changeable: true, ...hubLibraryWords(entry.name) } })}
              {...(entry.all_nodes ? { allNodes: ALL_NODES_ON } : {})}
              onChanged={() => void library.reload()}
              onOpened={() => undefined}
            />
            <RowMenu label={actionsFor(name)} testId="hub-library-menu" actions={[
              { label: DELETE, icon: Trash2Icon, destructive: true, movesFocus: true, onSelect: onDelete, testId: "hub-library-delete" },
            ]} />
          </ResourceActions>
        </div>
        <div className="flex min-w-0 flex-col empty:hidden">
          {entry.description && <span className="text-xs text-muted-foreground" data-testid="hub-library-entry-description">{entry.description}</span>}
          {entry.problem && (
            <p className="text-xs text-destructive" data-testid="hub-library-problem" data-kind={entry.problem.kind}>
              {problemWords(entry.problem)}
              {entry.problem.id && <> <a href={`#entry-${entry.problem.id}`} className="text-primary underline-offset-2 hover:underline" data-testid="hub-library-problem-link">{SHOW_CLASH}</a></>}
            </p>
          )}
        </div>
        <Holders entry={entry} label={label} />
        {access && <ItemAccess access={access} item={name} />}
        {entry.holders.filter((holder) => holder.error).map((holder) => (
          <p key={holder.holder} className="text-xs text-destructive" data-testid="hub-library-holder-error">{holderText(label(holder.holder), holder)}</p>
        ))}
      </div>
    </li>
  )
}

/** A box choosing every entry of a kind, or none once all are chosen. */
function SelectKind({ bulk, kind, entries }: { bulk: LibraryBulk; kind: LibraryKind; entries: readonly HubLibraryEntry[] }) {
  const id = useId()
  if (entries.length === 0) return null
  const ids = entries.map((entry) => entry.id)
  const count = ids.filter((entry) => bulk.chosen.has(entry)).length
  return (
    <div className="flex items-center gap-2">
      <Checkbox
        id={id}
        checked={count === 0 ? false : count === ids.length ? true : "indeterminate"}
        onCheckedChange={() => bulk.choose(ids, count < ids.length)}
        className="pointer-coarse:size-5"
        data-testid={`hub-library-select-${kind}`}
      />
      <Label htmlFor={id} className="sr-only">{selectAllOf(KIND_TITLES[kind])}</Label>
    </div>
  )
}

/** What the chosen entries can have done to them at once, stuck to the bottom while any is chosen. */
function SelectionBar({ bulk, switching }: { bulk: LibraryBulk; switching: boolean }) {
  const count = bulk.entries.length
  if (count === 0) return null
  return (
    <div role="region" aria-label={selectedCount(count)} className="sticky bottom-0 z-10 -mx-1 bg-background/95 px-1 pt-2 pb-[max(0.5rem,env(safe-area-inset-bottom))] backdrop-blur supports-backdrop-filter:bg-background/80" data-testid="hub-library-selection-bar">
      <div className="flex flex-wrap items-center gap-2 rounded-xl border bg-card p-2 pl-3 shadow-sm">
        <span role="status" className="text-sm font-medium">{selectedCount(count)}</span>
        <Button size="sm" variant="ghost" onClick={bulk.clear} className="pointer-coarse:min-h-11" data-testid="hub-library-clear-selection">{CLEAR_SELECTION}</Button>
        <div className="ml-auto flex flex-wrap gap-2">
          {BULK_ACTIONS.map((action) => (
            <Button key={action} size="sm" variant={action === "delete" ? "destructive" : "outline"} disabled={switching} onClick={() => bulk.start(action)} className="pointer-coarse:min-h-11" data-testid={`hub-library-bulk-${action}`}>
              {BULK_WORDS[action].button}
            </Button>
          ))}
        </div>
      </div>
    </div>
  )
}

/** The hub library: its skills, system prompts and commands by kind, the hub's own files among them, each with who
 * holds it and how far each holder is, whether it goes to every managed node, and what keeps it from any. Entries can
 * be edited, given to nodes and to this hub, deleted, chosen many at a time for one action, written here, imported from
 * nodes, or uploaded. */
export function HubLibraryPage() {
  const library = useHubLibrary()
  const skills = useItemAccess("skill", library.groups.skills.map(entryName))
  const profiles = useItemAccess("profile", library.groups.profiles.map(entryName))
  const access = { skills, profiles, commands: null }
  const bulk = useLibraryBulk(library)
  const nodeLabel = useNodeLabel()
  const label = (holder: string) => (holder === SELF_NODE ? THIS_HUB : nodeLabel(holder))
  const [editing, setEditing] = useState<{ kind: LibraryKind; entry: HubLibraryEntry | null } | null>(null)
  const [importing, setImporting] = useState(false)
  const [uploading, setUploading] = useState(false)
  const [deleting, setDeleting] = useState<HubLibraryEntry | null>(null)
  const source = useMemo<EditorSource | null>(() => (editing === null ? null : hubSource(library.client, editing.kind, editing.entry)), [library.client, editing])
  const deletingHolders = (deleting?.holders ?? []).map((holder) => label(holder.holder))
  const closeWizards = () => {
    setImporting(false)
    setUploading(false)
    void library.reload()
  }
  return (
    <>
      <PageHeader
        title={LIBRARY_TITLE}
        topic="library"
        description={HUB_LIBRARY_DETAIL}
        actions={
          <>
            <RefreshButton refresh={library.reload} busy={library.reply === null && !library.failure} testId="hub-library-refresh" />
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setImporting(true)} data-testid="hub-library-import-open">
              <DownloadIcon />{IMPORT_FROM_NODES}
            </Button>
            <Button size="sm" className="pointer-coarse:min-h-11" onClick={() => setUploading(true)} data-testid="hub-library-upload-open">
              <UploadIcon />{UPLOAD_ENTRIES}
            </Button>
          </>
        }
      />
      {library.notice && <p role="status" className="text-sm text-muted-foreground" data-testid="hub-library-notice">{library.notice}</p>}
      {library.failure && <Notice tone="danger" role="alert" data-testid="hub-library-failed">{library.failure}</Notice>}
      <AccessFailure lists={[skills, profiles]} />
      {library.sameNames.length > 0 && (
        <Notice tone="warning" data-testid="hub-library-same-name">
          {library.sameNames.flatMap((same) => same.nodes.map((node) => <p key={`${same.id}-${node}`}>{sameNameWarning(label(node), same.name)}</p>))}
        </Notice>
      )}
      {library.reply === null && !library.failure && <p role="status" className="text-muted-foreground">{LOADING_LIBRARY}</p>}
      {library.reply !== null && (
        <div className="flex flex-col gap-6">
          {LIBRARY_KINDS.map((kind) => (
            <Section
              key={kind}
              title={KIND_TITLES[kind]}
              detail={KIND_DETAILS[kind]}
              testId={`hub-library-${kind}`}
              actions={
                <>
                  <SelectKind bulk={bulk} kind={kind} entries={library.groups[kind]} />
                  <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setEditing({ kind, entry: null })} data-testid={`hub-library-new-${kind}`}>
                    <PlusIcon />{newEntryTitle(kind)}
                  </Button>
                </>
              }
            >
              {library.groups[kind].length === 0 ? <p className="text-sm text-muted-foreground">{NO_HUB_ENTRIES}</p> : (
                <ul className="flex flex-col divide-y">
                  {library.groups[kind].map((entry) => (
                    <EntryRow key={entry.id} library={library} bulk={bulk} kind={kind} entry={entry} access={access[kind]} label={label} onEdit={() => setEditing({ kind, entry })} onDelete={() => setDeleting(entry)} />
                  ))}
                </ul>
              )}
            </Section>
          ))}
        </div>
      )}
      <SelectionBar bulk={bulk} switching={library.switching} />
      <BulkDialog bulk={bulk} label={label} />
      {editing !== null && source !== null && (
        <Suspense fallback={null}>
          <EntryEditor
            source={source}
            title={editing.entry === null ? newEntryTitle(editing.kind) : editEntryTitle(editing.entry.name)}
            onClose={() => setEditing(null)}
            onSaved={library.changed}
          />
        </Suspense>
      )}
      {importing && <ImportWizard open onOpenChange={(open) => { if (!open) closeWizards() }} />}
      {uploading && <UploadWizard open onOpenChange={(open) => { if (!open) closeWizards() }} />}
      <ConfirmAction
        open={deleting !== null}
        onOpenChange={(open) => { if (!open) setDeleting(null) }}
        title={deleteTitle(deleting?.name ?? "")}
        detail={deleting?.source === "own" ? deleteOwnHubDetail(deletingHolders) : deleteHubDetail(deletingHolders)}
        confirm={DELETE}
        onConfirm={() => { if (deleting !== null) void library.remove(deleting) }}
        testId="hub-library-delete-confirm"
      />
    </>
  )
}
