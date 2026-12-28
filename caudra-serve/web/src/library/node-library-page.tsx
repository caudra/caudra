import { lazy, Suspense, useId, useMemo, useState, type FormEvent, type ReactNode } from "react"
import { Link } from "@tanstack/react-router"
import { CopyIcon, DownloadIcon, EyeIcon, PencilIcon, PlusIcon, SearchIcon, Trash2Icon, UploadIcon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { RefreshButton, ResourceHeader } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Field, Section } from "#web/env/env-sections"
import { CopyDialog } from "#web/library/copy-dialog"
import { ImportWizard } from "#web/library/import-wizard"
import { UploadWizard } from "#web/library/upload-wizard"
import { nodeSource, type EditorSource } from "@/headless/use-library-editor"
import { entryMatches, useNodeLibrary, type NodeLibrary } from "@/headless/use-node-library"
import { LIBRARY_KINDS, type LibraryEntry, type LibraryKind, type LibraryListing } from "@/library/api"
import {
  actionsFor,
  ADD,
  ADD_ALL_TO_HUB,
  ADD_TO_HUB,
  ADD_TO_HUB_DETAIL,
  BUILTIN_SECTION,
  CANCEL,
  CONTINUE,
  COPY_TO_NODES,
  DELETE,
  DELETE_OWN_DETAIL,
  deleteTitle,
  EDIT,
  editEntryTitle,
  FIRST_SKILL_TITLE,
  firstSkillDetail,
  HUB_NAME_LABEL,
  HUB_SECTION,
  KIND_DETAILS,
  KIND_TITLES,
  LIBRARY_READ_ONLY,
  LIBRARY_UNSUPPORTED,
  LOADING_LIBRARY,
  nameProblem,
  newEntryTitle,
  NO_BUILTIN,
  NO_HUB,
  NO_MATCH,
  NO_OWN,
  NODE_LIBRARY_DETAIL,
  OWN_SECTION,
  PROBLEM,
  SAVING,
  SEARCH_LIBRARY,
  SYMLINK,
  SYMLINK_DETAIL,
  UPLOAD_ENTRIES,
  VIEW,
  VIEW_ON_HUB,
} from "@/library/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { useApp } from "@/store"

/** The editor, loaded the first time one opens, as it brings CodeMirror. */
export const EntryEditor = lazy(() => import("#web/library/entry-editor").then((module) => ({ default: module.EntryEditor })))
const ROW = "flex flex-wrap items-center gap-x-3 gap-y-1 py-2.5"

/** An entry the editor shows: a new one of `kind` while `name` is null, or a hub copy read-only. */
interface Editing {
  kind: LibraryKind
  name: string | null
  readOnly: boolean
}

/** A part of a kind's section: the node's own, the hub's copies, or the builtin names, with what it says when empty. */
function Group({ title, empty, testId, children }: { title: string; empty: string | null; testId: string; children: ReactNode }) {
  return (
    <div className="flex flex-col" data-testid={testId}>
      <Sticky className="-mx-4 mt-1 -mb-1 px-4 pt-1 pb-0.75 max-sm:static max-sm:data-stuck:border-transparent">
        <h3 className="text-sm font-medium text-muted-foreground">{title}</h3>
      </Sticky>
      {empty === null ? children : <p className="py-1 text-sm text-muted-foreground">{empty}</p>}
    </div>
  )
}

function EntryText({ entry }: { entry: LibraryEntry }) {
  return (
    <div className="flex min-w-0 flex-1 flex-col">
      <span className="font-mono text-sm break-all" data-testid="library-entry-name">{entry.name}</span>
      {entry.description && <span className="text-xs text-muted-foreground" data-testid="library-entry-description">{entry.description}</span>}
      {entry.problem && <span className="text-xs text-destructive" data-testid="library-entry-problem">{entry.problem}</span>}
    </div>
  )
}

interface KindActions {
  edit: (kind: LibraryKind, name: string | null, readOnly?: boolean) => void
  copy: (kind: LibraryKind, name: string) => void
  addToHub: (kind: LibraryKind, name: string) => void
  remove: (kind: LibraryKind, entry: LibraryEntry) => void
}

function KindSection({ kind, listing, canWrite, query, actions, onNew }: { kind: LibraryKind; listing: LibraryListing; canWrite: boolean; query: string; actions: KindActions; onNew: () => void }) {
  const searching = query.trim() !== ""
  const own = listing.own.filter((entry) => entryMatches(entry, query))
  const hub = listing.hub.filter((entry) => entryMatches(entry, query))
  const builtin = listing.builtin.filter((name) => entryMatches({ name }, query))
  const empty = (shown: number, none: string) => (shown > 0 ? null : searching ? NO_MATCH : none)
  const rowActions = (entry: LibraryEntry): RowAction[] => [
    canWrite && !entry.symlink
      ? { label: EDIT, icon: PencilIcon, onSelect: () => actions.edit(kind, entry.name), movesFocus: true, testId: "library-edit" }
      : { label: VIEW, icon: EyeIcon, onSelect: () => actions.edit(kind, entry.name, true), movesFocus: true, testId: "library-view" },
    { label: COPY_TO_NODES, icon: CopyIcon, onSelect: () => actions.copy(kind, entry.name), movesFocus: true, testId: "library-copy-open" },
    { label: ADD_TO_HUB, icon: DownloadIcon, onSelect: () => actions.addToHub(kind, entry.name), movesFocus: true, testId: "library-add-to-hub" },
    ...(canWrite && !entry.symlink ? [{ label: DELETE, icon: Trash2Icon, onSelect: () => actions.remove(kind, entry), destructive: true, movesFocus: true, testId: "library-delete" }] : []),
  ]
  return (
    <Section
      title={KIND_TITLES[kind]}
      detail={KIND_DETAILS[kind]}
      testId={`library-${kind}`}
      actions={canWrite && (
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={onNew} data-testid={`library-new-${kind}`}>
          <PlusIcon />{newEntryTitle(kind)}
        </Button>
      )}
    >
      <Group title={OWN_SECTION} empty={empty(own.length, NO_OWN)} testId={`library-${kind}-own`}>
        <ul className="flex flex-col divide-y">
          {own.map((entry) => (
            <li key={entry.name} className={ROW} data-testid="library-own" data-name={entry.name}>
              <EntryText entry={entry} />
              {entry.problem && <StatusPill size="sm" tone="warn" label={PROBLEM} />}
              {entry.symlink && <StatusPill size="sm" label={SYMLINK} title={SYMLINK_DETAIL} />}
              <RowMenu label={actionsFor(entry.name)} actions={rowActions(entry)} testId="library-menu" />
            </li>
          ))}
        </ul>
      </Group>
      <Group title={HUB_SECTION} empty={empty(hub.length, NO_HUB)} testId={`library-${kind}-hub`}>
        <ul className="flex flex-col divide-y">
          {hub.map((entry) => (
            <li key={entry.name} className={ROW} data-testid="library-hub" data-name={entry.name}>
              <EntryText entry={entry} />
              {entry.problem && <StatusPill size="sm" tone="warn" label={PROBLEM} />}
              <Button size="sm" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => actions.edit(kind, entry.name, true)} data-testid="library-hub-view"><EyeIcon />{VIEW}</Button>
              {entry.id && <Link to="/hub/library" hash={`entry-${entry.id}`} className="text-xs text-primary underline-offset-2 hover:underline" data-testid="library-hub-link">{VIEW_ON_HUB}</Link>}
            </li>
          ))}
        </ul>
      </Group>
      <Group title={BUILTIN_SECTION} empty={empty(builtin.length, NO_BUILTIN)} testId={`library-${kind}-builtin`}>
        <p className="flex flex-wrap gap-1 py-1">
          {builtin.map((name) => <StatusPill key={name} size="sm" label={name} className="h-auto max-w-full whitespace-normal wrap-anywhere" />)}
        </p>
      </Group>
    </Section>
  )
}

/** Copies one of the node's own entries into the hub library, under a name the user may change. */
function AddToHubDialog({ library, kind, name, onClose }: { library: NodeLibrary; kind: LibraryKind; name: string; onClose: () => void }) {
  const id = useId()
  const [named, setNamed] = useState(name)
  const [refusal, setRefusal] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const problem = nameProblem(kind, named.trim())
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (problem !== null) return setRefusal(problem)
    setSaving(true)
    const outcome = await library.addToHub(kind, name, named.trim() === name ? undefined : named.trim())
    setSaving(false)
    if (outcome.done) onClose()
    else setRefusal(outcome.message)
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <DialogContent className="sm:max-w-md" data-testid="library-add-to-hub-form">
        <form className="contents" onSubmit={(event) => void submit(event)} noValidate>
          <DialogHeader>
            <DialogTitle>{ADD_TO_HUB}</DialogTitle>
            <DialogDescription>{ADD_TO_HUB_DETAIL}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Field id={`${id}-name`} label={HUB_NAME_LABEL} problem={null}>
              <Input id={`${id}-name`} autoComplete="off" spellCheck={false} value={named} onChange={(event) => setNamed(event.target.value)} className="font-mono pointer-coarse:min-h-11" data-testid="library-add-to-hub-name" />
            </Field>
            {refusal && <Notice tone="danger" role="alert" data-testid="library-add-to-hub-failed">{refusal}</Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            <Button type="submit" disabled={saving} className="pointer-coarse:min-h-11" data-testid="library-add-to-hub-save">{saving ? SAVING : ADD}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/** A node's skills, system prompts and commands, each kind with the node's own, the hub's copies and the builtin
 * names, under one search. The node's own open in the editor, copy to other nodes, and go into the hub library. */
export function NodeLibraryPage({ node }: { node: NodeId }) {
  const library = useNodeLibrary(node)
  const client = useApp((state) => state.libraryClient)
  const { view } = library
  const [query, setQuery] = useState("")
  const [editing, setEditing] = useState<Editing | null>(null)
  const [startingFolder, setStartingFolder] = useState(false)
  const [copying, setCopying] = useState<{ kind: LibraryKind; name: string } | null>(null)
  const [adding, setAdding] = useState<{ kind: LibraryKind; name: string } | null>(null)
  const [deleting, setDeleting] = useState<{ kind: LibraryKind; entry: LibraryEntry } | null>(null)
  const [importing, setImporting] = useState(false)
  const [uploading, setUploading] = useState(false)
  const importPreset = useMemo(() => ({ node, all: true }), [node])
  const source = useMemo<EditorSource | null>(() => (editing === null ? null : nodeSource(client, node, editing.kind, editing.name)), [client, node, editing])
  const actions: KindActions = {
    edit: (kind, name, readOnly = false) => setEditing({ kind, name, readOnly }),
    copy: (kind, name) => setCopying({ kind, name }),
    addToHub: (kind, name) => setAdding({ kind, name }),
    remove: (kind, entry) => setDeleting({ kind, entry }),
  }
  const startNew = (kind: LibraryKind) => {
    if (kind === "skills" && view.state === "ready" && !view.reply.directories.skills.exists) setStartingFolder(true)
    else setEditing({ kind, name: null, readOnly: false })
  }
  return (
    <div className="flex flex-col gap-3" data-testid="node-library">
      <ResourceHeader description={NODE_LIBRARY_DETAIL}>
        <RefreshButton refresh={library.reread} busy={view.state === "loading"} testId="library-refresh" />
        {view.state === "ready" && node !== SELF_NODE && LIBRARY_KINDS.some((kind) => view.reply[kind].own.length > 0) && (
          <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => setImporting(true)} data-testid="library-add-all-to-hub">
            <DownloadIcon />{ADD_ALL_TO_HUB}
          </Button>
        )}
        {library.canWrite && (
          <Button size="sm" className="pointer-coarse:min-h-11" onClick={() => setUploading(true)} data-testid="library-upload-open">
            <UploadIcon />{UPLOAD_ENTRIES}
          </Button>
        )}
      </ResourceHeader>
      {library.notice && <p role="status" className="text-sm text-muted-foreground" data-testid="library-notice">{library.notice}</p>}
      {library.failure && <Notice tone="danger" role="alert" data-testid="library-failed">{library.failure}</Notice>}
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_LIBRARY}</p>}
      {view.state === "unsupported" && <Notice tone="info" data-testid="library-unsupported">{LIBRARY_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="library-unreadable">{view.message}</Notice>}
      {view.state === "ready" && (
        <StickyStack
          className="-mx-4 px-4 py-2"
          header={
            <div className="relative">
              <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
              <Input type="search" aria-label={SEARCH_LIBRARY} placeholder={SEARCH_LIBRARY} value={query} onChange={(event) => setQuery(event.target.value)} className="pl-8 pointer-coarse:min-h-11" data-testid="library-search" />
            </div>
          }
        >
          {!view.canWrite && <Notice tone="info" data-testid="library-read-only">{LIBRARY_READ_ONLY}</Notice>}
          <div className="flex flex-col gap-6">
            {LIBRARY_KINDS.map((kind) => (
              <KindSection key={kind} kind={kind} listing={view.reply[kind]} canWrite={view.canWrite} query={query} actions={actions} onNew={() => startNew(kind)} />
            ))}
          </div>
        </StickyStack>
      )}
      {editing !== null && source !== null && (
        <Suspense fallback={null}>
          <EntryEditor
            source={source}
            title={editing.name === null ? newEntryTitle(editing.kind) : editEntryTitle(editing.name)}
            readOnly={editing.readOnly}
            onClose={() => setEditing(null)}
            onSaved={library.changed}
          />
        </Suspense>
      )}
      <ConfirmAction
        open={startingFolder}
        onOpenChange={setStartingFolder}
        title={FIRST_SKILL_TITLE}
        detail={firstSkillDetail(view.state === "ready" ? view.reply.directories.skills.path : null)}
        confirm={CONTINUE}
        destructive={false}
        onConfirm={() => setEditing({ kind: "skills", name: null, readOnly: false })}
        testId="library-first-skill-confirm"
      />
      {copying && <CopyDialog source={node} kind={copying.kind} name={copying.name} open onOpenChange={(open) => { if (!open) setCopying(null) }} />}
      {importing && <ImportWizard open preset={importPreset} onOpenChange={(open) => setImporting(open)} />}
      {uploading && <UploadWizard open node={node} onOpenChange={(open) => { setUploading(open); if (!open) library.reread() }} />}
      {adding && <AddToHubDialog library={library} kind={adding.kind} name={adding.name} onClose={() => setAdding(null)} />}
      <ConfirmAction
        open={deleting !== null}
        onOpenChange={(open) => { if (!open) setDeleting(null) }}
        title={deleteTitle(deleting?.entry.name ?? "")}
        detail={DELETE_OWN_DETAIL}
        confirm={DELETE}
        onConfirm={() => { if (deleting !== null) void library.remove(deleting.kind, deleting.entry) }}
        testId="library-delete-confirm"
      />
    </div>
  )
}
