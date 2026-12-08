import { Suspense, useId, useMemo, useState, type FormEvent } from "react"
import { DownloadIcon, PlusIcon, RefreshCwIcon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field, Section } from "#web/env/env-sections"
import { PageHeader } from "#web/fleet/layout"
import { ManageNodes, useNodeLabel } from "#web/hub-credentials/credentials-page"
import { EntryEditor } from "#web/library/node-library-page"
import { useHubLibrary, type HubLibrary } from "@/headless/use-hub-library"
import { hubSource, type EditorSource } from "@/headless/use-library-editor"
import { useNodeLibrary } from "@/headless/use-node-library"
import { HUB_KIND, LIBRARY_KINDS, type Holder, type HubLibraryEntry, type LibraryKind } from "@/library/api"
import {
  CANCEL,
  CHOOSE_ENTRY,
  DELETE,
  deleteHubDetail,
  deleteTitle,
  EDIT,
  editEntryTitle,
  ENTRY_LABEL,
  HOLDER_LABELS,
  holderText,
  HUB_LIBRARY_DETAIL,
  HUB_NAME_LABEL,
  hubLibraryWords,
  IMPORT,
  IMPORT_DETAIL,
  IMPORT_FROM_NODE,
  KIND_DETAILS,
  KIND_LABEL,
  KIND_TITLES,
  LIBRARY_TITLE,
  LOADING_LIBRARY,
  nameProblem,
  NEW,
  newEntryTitle,
  NO_HUB_ENTRIES,
  NODE_LABEL,
  NOTHING_TO_IMPORT,
  REFRESH,
  SAVING,
  THIS_HUB,
} from "@/library/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { hubName, listedNodes, useApp } from "@/store"

const HOLDER_TONES: Record<Holder["status"], PillTone> = { current: "ok", pending: "busy", failed: "error", offline: "muted" }

/** The entries of `node` the import offers, of the kind chosen, and the name the hub keeps the chosen one under. */
function ImportChoices({ node, kind, entry, onEntry }: { node: NodeId; kind: LibraryKind; entry: string; onEntry: (name: string) => void }) {
  const id = useId()
  const { view } = useNodeLibrary(node)
  if (view.state === "loading") return <p role="status" className="text-muted-foreground">{LOADING_LIBRARY}</p>
  if (view.state === "failed") return <Notice tone="danger">{view.message}</Notice>
  if (view.state === "unsupported") return <Notice tone="info">{NOTHING_TO_IMPORT}</Notice>
  const own = view.reply[kind].own
  if (own.length === 0) return <p className="text-sm text-muted-foreground" data-testid="hub-library-import-none">{NOTHING_TO_IMPORT}</p>
  return (
    <div className="flex flex-col gap-1 text-sm">
      <span id={`${id}-entry`} className="font-medium">{ENTRY_LABEL}</span>
      <Select value={entry} onValueChange={onEntry}>
        <SelectTrigger aria-labelledby={`${id}-entry`} className="pointer-coarse:min-h-11" data-testid="hub-library-import-entry"><SelectValue placeholder={CHOOSE_ENTRY} /></SelectTrigger>
        <SelectContent>
          {own.map((listed) => <SelectItem key={listed.name} value={listed.name}>{listed.name}</SelectItem>)}
        </SelectContent>
      </Select>
    </div>
  )
}

/** Copies one of a node's own entries into the hub library: the node, the kind, the entry, and the name it keeps. */
function ImportDialog({ library, onClose }: { library: HubLibrary; onClose: () => void }) {
  const id = useId()
  const hub = useApp(hubName)
  const nodes = useApp(listedNodes).filter((node) => node.kind === "remote" && node.revoked_at === null)
  const [node, setNode] = useState<NodeId>(SELF_NODE)
  const [kind, setKind] = useState<LibraryKind>("skills")
  const [entry, setEntry] = useState("")
  const [named, setNamed] = useState("")
  const [refusal, setRefusal] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const name = named.trim() || entry
  const choose = (next: string) => {
    setEntry(next)
    setNamed(next)
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (entry === "") return setRefusal(CHOOSE_ENTRY)
    const problem = nameProblem(kind, name)
    if (problem !== null) return setRefusal(problem)
    setSaving(true)
    const outcome = await library.importEntry(node, kind, entry, name === entry ? undefined : name)
    setSaving(false)
    if (outcome.done) onClose()
    else setRefusal(outcome.message)
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <DialogContent className="sm:max-w-md" data-testid="hub-library-import">
        <form className="contents" onSubmit={(event) => void submit(event)} noValidate>
          <DialogHeader>
            <DialogTitle>{IMPORT_FROM_NODE}</DialogTitle>
            <DialogDescription>{IMPORT_DETAIL}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <div className="flex flex-col gap-1 text-sm">
              <span id={`${id}-node`} className="font-medium">{NODE_LABEL}</span>
              <Select value={node} onValueChange={(next) => { setNode(next as NodeId); choose("") }}>
                <SelectTrigger aria-labelledby={`${id}-node`} className="pointer-coarse:min-h-11" data-testid="hub-library-import-node"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value={SELF_NODE}>{hub}</SelectItem>
                  {nodes.map((listed) => <SelectItem key={listed.id} value={listed.id}>{listed.label}</SelectItem>)}
                </SelectContent>
              </Select>
            </div>
            <div className="flex flex-col gap-1 text-sm">
              <span id={`${id}-kind`} className="font-medium">{KIND_LABEL}</span>
              <Select value={kind} onValueChange={(next) => { setKind(next as LibraryKind); choose("") }}>
                <SelectTrigger aria-labelledby={`${id}-kind`} className="pointer-coarse:min-h-11" data-testid="hub-library-import-kind"><SelectValue /></SelectTrigger>
                <SelectContent>
                  {LIBRARY_KINDS.map((option) => <SelectItem key={option} value={option}>{KIND_TITLES[option]}</SelectItem>)}
                </SelectContent>
              </Select>
            </div>
            <ImportChoices key={`${node}:${kind}`} node={node} kind={kind} entry={entry} onEntry={choose} />
            {entry !== "" && (
              <Field id={`${id}-name`} label={HUB_NAME_LABEL} problem={null}>
                <Input id={`${id}-name`} autoComplete="off" spellCheck={false} value={named} onChange={(event) => setNamed(event.target.value)} className="font-mono pointer-coarse:min-h-11" data-testid="hub-library-import-name" />
              </Field>
            )}
            {refusal && <Notice tone="danger" role="alert" data-testid="hub-library-import-failed">{refusal}</Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            <Button type="submit" disabled={saving} className="pointer-coarse:min-h-11" data-testid="hub-library-import-save">{saving ? SAVING : IMPORT}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

function EntryRow({ library, kind, entry, label, onEdit, onDelete }: { library: HubLibrary; kind: LibraryKind; entry: HubLibraryEntry; label: (holder: string) => string; onEdit: () => void; onDelete: () => void }) {
  return (
    <li id={`entry-${entry.id}`} className="flex scroll-mt-16 flex-col gap-1.5 py-2.5" data-testid="hub-library-entry" data-entry={entry.id} data-name={entry.name}>
      <div className="flex min-w-0 flex-col">
        <span className="font-mono text-sm break-all" data-testid="hub-library-entry-name">{entry.name}</span>
        {entry.description && <span className="text-xs text-muted-foreground" data-testid="hub-library-entry-description">{entry.description}</span>}
      </div>
      {entry.holders.length > 0 && (
        <div className="flex flex-wrap gap-1">
          {entry.holders.map((holder) => (
            <StatusPill
              key={holder.holder}
              size="sm"
              tone={HOLDER_TONES[holder.status]}
              label={`${label(holder.holder)}: ${HOLDER_LABELS[holder.status]}`}
              title={holderText(label(holder.holder), holder)}
              data-testid="hub-library-holder"
              data-holder={holder.holder}
              data-status={holder.status}
            />
          ))}
        </div>
      )}
      {entry.holders.filter((holder) => holder.error).map((holder) => (
        <p key={holder.holder} className="text-xs text-destructive" data-testid="hub-library-holder-error">{holderText(label(holder.holder), holder)}</p>
      ))}
      <div className="flex flex-wrap gap-2">
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={onEdit} data-testid="hub-library-edit">{EDIT}</Button>
        <ManageNodes
          resource={{ kind: HUB_KIND[kind], id: entry.id }}
          name={entry.name}
          lendable
          hub={{ on: entry.holders.some((holder) => holder.holder === SELF_NODE), changeable: true, ...hubLibraryWords(entry.name) }}
          onChanged={() => void library.reload()}
          onOpened={() => undefined}
        />
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={onDelete} data-testid="hub-library-delete">{DELETE}</Button>
      </div>
    </li>
  )
}

/** The hub library: its skills, system prompts and commands by kind, each with who holds it and how far each holder
 * is, to edit, give to nodes and to this hub, or delete, and new ones written here or imported from a node. */
export function HubLibraryPage() {
  const library = useHubLibrary()
  const client = useApp((state) => state.libraryClient)
  const nodeLabel = useNodeLabel()
  const label = (holder: string) => (holder === SELF_NODE ? THIS_HUB : nodeLabel(holder))
  const [editing, setEditing] = useState<{ kind: LibraryKind; entry: HubLibraryEntry | null } | null>(null)
  const [importing, setImporting] = useState(false)
  const [deleting, setDeleting] = useState<HubLibraryEntry | null>(null)
  const source = useMemo<EditorSource | null>(() => (editing === null ? null : hubSource(client, editing.kind, editing.entry)), [client, editing])
  return (
    <>
      <PageHeader
        title={LIBRARY_TITLE}
        topic="library"
        description={HUB_LIBRARY_DETAIL}
        actions={
          <>
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setImporting(true)} data-testid="hub-library-import-open">
              <DownloadIcon />
              <span className="max-sm:sr-only">{IMPORT_FROM_NODE}</span>
            </Button>
            <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => void library.reload()} title={REFRESH} data-testid="hub-library-refresh">
              <RefreshCwIcon />
              <span className="max-sm:sr-only">{REFRESH}</span>
            </Button>
          </>
        }
      />
      {library.notice && <p role="status" className="text-sm text-muted-foreground" data-testid="hub-library-notice">{library.notice}</p>}
      {library.failure && <Notice tone="danger" role="alert" data-testid="hub-library-failed">{library.failure}</Notice>}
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
                <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setEditing({ kind, entry: null })} data-testid={`hub-library-new-${kind}`}>
                  <PlusIcon />{NEW}
                </Button>
              }
            >
              {library.groups[kind].length === 0 ? <p className="text-sm text-muted-foreground">{NO_HUB_ENTRIES}</p> : (
                <ul className="flex flex-col divide-y">
                  {library.groups[kind].map((entry) => (
                    <EntryRow key={entry.id} library={library} kind={kind} entry={entry} label={label} onEdit={() => setEditing({ kind, entry })} onDelete={() => setDeleting(entry)} />
                  ))}
                </ul>
              )}
            </Section>
          ))}
        </div>
      )}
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
      {importing && <ImportDialog library={library} onClose={() => setImporting(false)} />}
      <ConfirmAction
        open={deleting !== null}
        onOpenChange={(open) => { if (!open) setDeleting(null) }}
        title={deleteTitle(deleting?.name ?? "")}
        detail={deleteHubDetail((deleting?.holders ?? []).map((holder) => label(holder.holder)))}
        confirm={DELETE}
        onConfirm={() => { if (deleting !== null) void library.remove(deleting) }}
        testId="hub-library-delete-confirm"
      />
    </>
  )
}
