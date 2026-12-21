import { lazy, Suspense, useCallback, useEffect, useId, useMemo, useRef, useState, type ChangeEvent, type FormEvent, type ReactNode } from "react"
import { cn } from "cn"
import {
  ArrowLeftIcon,
  ChevronRightIcon,
  DownloadIcon,
  FilePlusIcon,
  FolderInputIcon,
  FolderPlusIcon,
  LoaderCircleIcon,
  PencilIcon,
  RefreshCwIcon,
  SaveIcon,
  Trash2Icon,
  TriangleAlertIcon,
  UploadIcon,
} from "lucide-react"
import { toast } from "sonner"

import type { ComputerRefusal, Template } from "@/computers/api"
import {
  ATTENTION,
  attentionOf,
  attentionText,
  BACK_TO_FILES,
  blockedUpload,
  CANCEL,
  childPath,
  childrenOf,
  CREATE,
  DELETE,
  deleteDetail,
  deleteTitle,
  DISCARD,
  DISCARD_EDITS,
  discardDetail,
  DOWNLOAD,
  EMPTY_FOLDER,
  encodeText,
  entryLabel,
  EXECUTABLE,
  FILES,
  IMPORT_FROM_DRAFT,
  INITIAL_HOME_ADMIN,
  INITIAL_HOME_DETAIL,
  initialHomeOf,
  MAX_FILE_BYTES,
  MOVE,
  nameOf,
  nearestFolder,
  NEW_FILE,
  NEW_FOLDER,
  NO_FILE_OPEN,
  NOT_TEXT,
  oversized,
  parentOf,
  PATH,
  PATH_HINT,
  pathProblem,
  READ_ONLY,
  READING_FILES,
  REFRESH,
  RENAME,
  REPLACE,
  replaceDetail,
  replaceTitle,
  SAVE,
  savedText,
  SAVING,
  SEALED_READ,
  sealedSummary,
  SKIP_EXISTING,
  textOf,
  tooLarge,
  uploadedText,
  UPLOAD,
  UPLOADING,
  type HomeEntry,
  type HomeSource,
  type InitialHome,
} from "@/computers/initial-home"
import type { NodeId } from "@/lib/node"
import { isComputerRefusal, useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "#web/components/ui/alert-dialog"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogContent, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { Field } from "#web/env/env-sections"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { mediaQueryHook } from "#web/hooks/use-mobile"
import { downloadBlob } from "#web/media/client"
import { InitialHomeImport } from "./initial-home-import"
import { Breadcrumbs, EntryIcon, EntryText, Warning } from "./initial-home-parts"
import { FailedRead } from "./parts"
import { refusalText } from "./template-dialogs"

const PasteEditorBody = lazy(() => import("#web/composer/paste-editor-body").then((module) => ({ default: module.PasteEditorBody })))

const REASON_CHANGED = "changed"
const IMAGE_TYPES: Record<string, string> = { png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp" }
const useStacked = mediaQueryHook("(max-width: 1023.98px)")

type Opened = { entry: HomeEntry; bytes: Uint8Array | null; failure: string | null }
type Naming = { title: string; confirm: string; initial: string; current?: string; submit: (path: string) => Promise<boolean> }
type Upload = { files: { name: string; path: string; bytes: Uint8Array }[]; replacing: HomeEntry[] }

function download(path: string, bytes: Uint8Array) {
  downloadBlob(new Blob([bytes as BlobPart]), nameOf(path))
}

function imageType(path: string): string | undefined {
  return IMAGE_TYPES[nameOf(path).split(".").pop()?.toLowerCase() ?? ""]
}

function PathDialog({ naming, entries, close }: { naming: Naming; entries: HomeEntry[]; close: () => void }) {
  const id = useId()
  const returnFocus = useFocusReturn(true)
  const [path, setPath] = useState(naming.initial)
  const [busy, setBusy] = useState(false)
  const problem = pathProblem(path.trim(), entries, naming.current)
  const unchanged = path.trim() === naming.current
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (busy || problem !== null || unchanged) return
    setBusy(true)
    const done = await naming.submit(path.trim())
    setBusy(false)
    if (done) close()
  }
  const shown = path.trim() === "" || path.endsWith("/") ? null : problem
  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) close() }}>
      <DialogContent onCloseAutoFocus={returnFocus} className="sm:max-w-md" data-testid="initial-home-path-dialog">
        <DialogHeader>
          <DialogTitle>{naming.title}</DialogTitle>
        </DialogHeader>
        <DialogForm onSubmit={(event) => void submit(event)} noValidate>
          <DialogBody>
            <Field id={`${id}-path`} label={PATH} hint={PATH_HINT} problem={shown}>
              <Input
                id={`${id}-path`}
                autoFocus
                value={path}
                disabled={busy}
                autoComplete="off"
                autoCapitalize="none"
                spellCheck={false}
                aria-invalid={shown !== null}
                aria-describedby={`${id}-path-hint`}
                onChange={(event) => setPath(event.target.value)}
                className="font-mono pointer-coarse:min-h-11"
                data-testid="initial-home-path"
              />
            </Field>
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" disabled={busy} onClick={close} className="pointer-coarse:min-h-11">{CANCEL}</Button>
            <Button type="submit" disabled={busy || problem !== null || unchanged} aria-busy={busy} className="pointer-coarse:min-h-11" data-testid="initial-home-path-submit">
              {busy && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
              {naming.confirm}
            </Button>
          </DialogFooter>
        </DialogForm>
      </DialogContent>
    </Dialog>
  )
}

function ReplaceDialog({ upload, decide }: { upload: Upload; decide: (replace: boolean | null) => void }) {
  const names = upload.replacing.map((entry) => entry.path)
  return (
    <AlertDialog open onOpenChange={(open) => { if (!open) decide(null) }}>
      <AlertDialogContent data-testid="initial-home-replace">
        <AlertDialogHeader>
          <AlertDialogTitle>{replaceTitle(names.length)}</AlertDialogTitle>
          <AlertDialogDescription>{replaceDetail(names)}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{CANCEL}</AlertDialogCancel>
          <AlertDialogAction variant="outline" onClick={() => decide(false)} data-testid="initial-home-skip-existing">{SKIP_EXISTING}</AlertDialogAction>
          <AlertDialogAction variant="destructive" onClick={() => decide(true)} data-testid="initial-home-replace-confirm">{REPLACE}</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

function ImagePreview({ path, bytes }: { path: string; bytes: Uint8Array }) {
  const url = useMemo(() => URL.createObjectURL(new Blob([bytes as BlobPart], { type: imageType(path) })), [path, bytes])
  useEffect(() => () => URL.revokeObjectURL(url), [url])
  return <img src={url} alt={nameOf(path)} className="max-h-full max-w-full self-start rounded-md border object-contain" />
}

function FileView({ opened, editable, saving, save, back, dirty, stacked }: {
  opened: Opened
  editable: boolean
  saving: boolean
  save: (bytes: Uint8Array, executable: boolean) => void
  back: () => void
  dirty: (dirty: boolean) => void
  stacked: boolean
}) {
  const { entry, bytes, failure } = opened
  const text = useMemo(() => (bytes ? textOf(bytes) : null), [bytes])
  const [edited, setEdited] = useState(text)
  const [executable, setExecutable] = useState(entry.executable)
  const heading = useRef<HTMLHeadingElement>(null)
  const changed = edited !== text || executable !== entry.executable
  useEffect(() => dirty(changed), [dirty, changed])
  useEffect(() => {
    if (stacked) heading.current?.focus()
  }, [stacked])
  const submit = () => {
    if (!bytes) return
    const next = edited !== null && edited !== text ? encodeText(edited) : bytes
    if (next.length > MAX_FILE_BYTES) {
      toast.error(tooLarge([entry.path]))
      return
    }
    save(next, executable)
  }
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2" data-testid="initial-home-file" data-path={entry.path}>
      <div className="flex flex-wrap items-center gap-2">
        <Button type="button" variant="ghost" size="sm" className="lg:hidden pointer-coarse:min-h-11" onClick={back} data-testid="initial-home-back">
          <ArrowLeftIcon aria-hidden />
          {BACK_TO_FILES}
        </Button>
        <h3 ref={heading} tabIndex={-1} className="min-w-0 flex-1 font-mono text-sm font-medium break-all outline-none">{entry.path}</h3>
        {bytes && (
          <Button type="button" variant="outline" size="sm" className="pointer-coarse:min-h-11" onClick={() => download(entry.path, bytes)} data-testid="initial-home-download">
            <DownloadIcon aria-hidden />
            {DOWNLOAD}
          </Button>
        )}
      </div>
      {failure && <Notice tone="danger" role="alert"><ServerText message={failure} /></Notice>}
      {!bytes && !failure && <p role="status" className="text-sm text-muted-foreground">{READING_FILES}</p>}
      {entry.warning && <Warning text={entry.warning} />}
      {bytes && text === null && (imageType(entry.path) ? <ImagePreview path={entry.path} bytes={bytes} /> : <Notice tone="info" data-testid="initial-home-not-text">{NOT_TEXT}</Notice>)}
      {bytes && text !== null && (
        <Suspense fallback={<p role="status" className="text-sm text-muted-foreground">{READING_FILES}</p>}>
          <div inert={saving} className="flex min-h-40 flex-1 flex-col" data-testid="initial-home-editor">
            <PasteEditorBody value={text} onChange={editable ? setEdited : undefined} label={entry.path} path={entry.path} autoFocus={false} />
          </div>
        </Suspense>
      )}
      {editable && bytes && (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <label className="flex min-h-9 items-center gap-2 text-sm pointer-coarse:min-h-11">
            <Checkbox checked={executable} disabled={saving} onCheckedChange={(checked) => setExecutable(checked === true)} data-testid="initial-home-executable" />
            {EXECUTABLE}
          </label>
          <Button type="button" disabled={!changed || saving} aria-busy={saving} className="pointer-coarse:min-h-11" onClick={submit} data-testid="initial-home-save">
            {saving ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <SaveIcon aria-hidden />}
            {saving ? SAVING : SAVE}
          </Button>
        </div>
      )}
    </div>
  )
}

function useInventory(home: InitialHome) {
  const [entries, setEntries] = useState<HomeEntry[] | null>(null)
  const [failure, setFailure] = useState<ComputerRefusal | null>(null)
  const [reading, setReading] = useState(false)
  const latest = useRef(0)
  const load = useCallback(async () => {
    const asked = ++latest.current
    setReading(true)
    const answer = await home.list("initial")
    if (asked !== latest.current) return
    setReading(false)
    if (isComputerRefusal(answer)) setFailure(answer)
    else {
      setFailure(null)
      setEntries(answer)
    }
  }, [home])
  const show = useCallback((shown: HomeEntry[]) => {
    latest.current++
    setReading(false)
    setFailure(null)
    setEntries(shown)
  }, [])
  useEffect(() => void load(), [load])
  return { entries, failure, reading, load, show }
}

export function InitialHomeSheet({ node, template, source, title, close }: { node: NodeId; template: Template; source: HomeSource; title: string; close: (summary?: string) => void }) {
  const returnFocus = useFocusReturn(true)
  const api = useApp((state) => state.computersApi)
  const refresh = useApp((state) => state.refreshComputers)
  const editable = "boot" in source
  const [home] = useState(() => initialHomeOf(api(node).initialHome, { template: template.id, revision: template.revision, ...source }))
  const { entries, failure, reading, load, show } = useInventory(home)
  const stacked = useStacked()
  const [folder, setFolder] = useState("")
  const [opened, setOpened] = useState<Opened | null>(null)
  const [importing, setImporting] = useState(false)
  const [busy, setBusy] = useState<string | null>(null)
  const [naming, setNaming] = useState<Naming | null>(null)
  const [deleting, setDeleting] = useState<HomeEntry | null>(null)
  const [upload, setUpload] = useState<Upload | null>(null)
  const [leaving, setLeaving] = useState<(() => void) | null>(null)
  const dirty = useRef(false)
  const openedNow = useRef(opened)
  openedNow.current = opened
  const picker = useRef<HTMLInputElement>(null)
  const list = useRef<HTMLDivElement>(null)
  const [attending, setAttending] = useState(!editable)
  const shown = entries ? nearestFolder(entries, folder) : ""
  const attention = entries ? attentionOf(entries) : []
  const listed = entries ? childrenOf(entries, shown) : []
  const markDirty = useCallback((changed: boolean) => {
    dirty.current = changed
  }, [])

  const guard = (next: () => void) => {
    if (busy !== null) return
    if (dirty.current) setLeaving(() => next)
    else next()
  }

  const mutate = async (key: string, call: () => Promise<HomeEntry[] | ComputerRefusal>): Promise<HomeEntry[] | null> => {
    setBusy(key)
    const answer = await call()
    setBusy(null)
    if (isComputerRefusal(answer)) {
      toast.error(refusalText(answer))
      if (answer.reason === REASON_CHANGED) {
        void refresh(node)
        void load()
      }
      return null
    }
    show(answer)
    const current = openedNow.current
    const fresh = current && answer.find((entry) => entry.path === current.entry.path && entry.kind === "file")
    if (current && !fresh) {
      dirty.current = false
      setOpened(null)
    } else if (current && fresh && fresh.token !== current.entry.token && !dirty.current) open(fresh)
    return answer
  }

  const read = async (entry: HomeEntry) => {
    const bytes = await home.read("initial", entry)
    setOpened((current) => (current?.entry !== entry ? current : isComputerRefusal(bytes) ? { entry, bytes: null, failure: refusalText(bytes) } : { entry, bytes, failure: null }))
  }

  const showFile = (entry: HomeEntry) => {
    dirty.current = false
    setOpened({ entry, bytes: null, failure: null })
    void read(entry)
  }

  const open = (entry: HomeEntry) => guard(() => showFile(entry))

  const back = () => guard(() => {
    const path = opened?.entry.path
    dirty.current = false
    setOpened(null)
    requestAnimationFrame(() => list.current?.querySelector<HTMLElement>(`[data-path="${CSS.escape(path ?? "")}"] button`)?.focus())
  })

  const saveFile = async (bytes: Uint8Array, executable: boolean) => {
    if (!opened) return
    const { entry } = opened
    const after = await mutate("save", () => home.write(entry.path, bytes, entry.token, executable))
    const saved = after?.find((candidate) => candidate.path === entry.path)
    if (!saved) return
    dirty.current = false
    setOpened({ entry: saved, bytes, failure: null })
    toast.success(savedText(entry.path))
  }

  const downloadEntry = async (entry: HomeEntry) => {
    const bytes = await home.read("initial", entry)
    if (isComputerRefusal(bytes)) toast.error(refusalText(bytes))
    else download(entry.path, bytes)
  }

  const newFile = () => setNaming({
    title: NEW_FILE,
    confirm: CREATE,
    initial: childPath(shown, ""),
    submit: async (path) => {
      const after = await mutate("create", () => home.write(path, new Uint8Array(), null, false))
      const created = after?.find((candidate) => candidate.path === path)
      if (created) open(created)
      return after !== null
    },
  })

  const newFolder = () => setNaming({
    title: NEW_FOLDER,
    confirm: CREATE,
    initial: childPath(shown, ""),
    submit: async (path) => {
      const after = await mutate("create", () => home.mkdir(path))
      if (after) setFolder(path)
      return after !== null
    },
  })

  const rename = (entry: HomeEntry) => guard(() => setNaming({
    title: `${MOVE} ${entry.path}`,
    confirm: MOVE,
    initial: entry.path,
    current: entry.path,
    submit: async (to) => (await mutate("rename", () => home.rename(entry, to))) !== null,
  }))

  const remove = (entry: HomeEntry) => mutate("remove", () => home.remove(entry))

  const write = async (files: Upload["files"], replacing: HomeEntry[]) => {
    let written = 0
    for (const file of files) {
      const existing = replacing.find((entry) => entry.path === file.path)
      const after = await mutate("upload", () => home.write(file.path, file.bytes, existing?.token ?? null, existing?.executable ?? false))
      if (!after) break
      written++
    }
    if (written > 0) toast.success(uploadedText(written))
  }

  const uploadChosen = async (event: ChangeEvent<HTMLInputElement>) => {
    const picked = [...(event.target.files ?? [])]
    event.target.value = ""
    if (!entries || picked.length === 0) return
    const large = oversized(picked)
    if (large.length > 0) toast.error(tooLarge(large))
    const fitting = picked.filter((file) => !large.includes(file.name))
    const files = await Promise.all(fitting.map(async (file) => ({ name: file.name, path: childPath(shown, file.name), bytes: new Uint8Array(await file.arrayBuffer()) })))
    const existing = files.flatMap((file) => entries.filter((entry) => entry.path === file.path))
    const blocked = existing.filter((entry) => entry.kind !== "file")
    if (blocked.length > 0) toast.error(blockedUpload(blocked.map((entry) => entry.path)))
    const allowed = files.filter((file) => !blocked.some((entry) => entry.path === file.path))
    const replacing = existing.filter((entry) => entry.kind === "file")
    if (replacing.length > 0) setUpload({ files: allowed, replacing })
    else if (allowed.length > 0) void write(allowed, [])
  }

  const decide = (replace: boolean | null) => {
    const pending = upload
    setUpload(null)
    if (!pending || replace === null) return
    const files = replace ? pending.files : pending.files.filter((file) => !pending.replacing.some((entry) => entry.path === file.path))
    if (files.length > 0) void write(files, replace ? pending.replacing : [])
  }

  const actions = (entry: HomeEntry): RowAction[] => {
    if (entry.kind === "excluded") return []
    const file = entry.kind === "file"
    return [
      ...(file ? [{ label: DOWNLOAD, icon: DownloadIcon, onSelect: () => void downloadEntry(entry), testId: "initial-home-entry-download" }] : []),
      ...(editable
        ? [
            { label: RENAME, icon: PencilIcon, movesFocus: true, disabled: busy !== null, onSelect: () => rename(entry), testId: "initial-home-entry-rename" },
            { label: `${DELETE}…`, icon: Trash2Icon, destructive: true, movesFocus: true, disabled: busy !== null, onSelect: () => guard(() => setDeleting(entry)), testId: "initial-home-entry-delete" },
          ]
        : []),
    ]
  }

  const goTo = (next: string) => guard(() => {
    dirty.current = false
    setOpened(null)
    setFolder(next)
  })

  const reveal = (entry: HomeEntry) => {
    if (entry.kind !== "file") return goTo(parentOf(entry.path))
    guard(() => {
      setFolder(parentOf(entry.path))
      showFile(entry)
    })
  }

  const row = (entry: HomeEntry): ReactNode => {
    const menu = actions(entry)
    const current = opened?.entry.path === entry.path
    return (
      <li key={entry.path} className={cn("flex items-center gap-1 rounded-md", current && "bg-accent")} data-testid="initial-home-entry" data-path={entry.path} data-kind={entry.kind}>
        {entry.kind === "excluded" ? (
          <div className="flex min-h-9 min-w-0 flex-1 items-start gap-2 px-2 py-1.5 pointer-coarse:min-h-11">
            <EntryIcon entry={entry} />
            <EntryText entry={entry} area="initial" />
          </div>
        ) : (
          <button
            type="button"
            aria-current={current ? "true" : undefined}
            onClick={() => (entry.kind === "directory" ? goTo(entry.path) : open(entry))}
            className="flex min-h-9 min-w-0 flex-1 items-start gap-2 rounded-md px-2 py-1.5 text-left hover:bg-accent/60 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none pointer-coarse:min-h-11"
          >
            <EntryIcon entry={entry} />
            <EntryText entry={entry} area="initial" />
          </button>
        )}
        {menu.length > 0 && <RowMenu label={entryLabel(entry)} actions={menu} testId="initial-home-entry-menu" />}
      </li>
    )
  }

  return (
    <Sheet open onOpenChange={(next) => { if (!next) guard(() => close(!editable && entries ? sealedSummary(entries) : undefined)) }}>
      <SheetContent onCloseAutoFocus={returnFocus} className="gap-0 pt-[env(safe-area-inset-top)] data-[side=right]:w-full data-[side=right]:sm:max-w-5xl" data-testid="initial-home-sheet" data-editable={editable}>
        <SheetHeader className="border-b">
          <SheetTitle>{title}</SheetTitle>
          <SheetDescription>{editable ? INITIAL_HOME_DETAIL : READ_ONLY}</SheetDescription>
        </SheetHeader>
        {importing ? (
          <InitialHomeImport home={home} back={() => setImporting(false)} imported={(after) => { show(after); setImporting(false) }} />
        ) : (
          <div className="flex min-h-0 flex-1 flex-col lg:flex-row">
            <div ref={list} className={cn("flex min-h-0 flex-col gap-3 overflow-y-auto p-4 pb-[max(1rem,env(safe-area-inset-bottom))] lg:w-96 lg:shrink-0 lg:border-r", opened ? "max-lg:hidden" : "flex-1")}>
              <Notice tone="info" data-testid="initial-home-about">{editable ? INITIAL_HOME_ADMIN : SEALED_READ}</Notice>
              <div className="flex flex-wrap gap-2">
                {editable && (
                  <>
                    <Button type="button" size="sm" variant="outline" disabled={!entries || busy !== null} className="pointer-coarse:min-h-11" onClick={newFile} data-testid="initial-home-new-file">
                      <FilePlusIcon aria-hidden />
                      {NEW_FILE}
                    </Button>
                    <Button type="button" size="sm" variant="outline" disabled={!entries || busy !== null} className="pointer-coarse:min-h-11" onClick={newFolder} data-testid="initial-home-new-folder">
                      <FolderPlusIcon aria-hidden />
                      {NEW_FOLDER}
                    </Button>
                    <Button type="button" size="sm" variant="outline" disabled={!entries || busy !== null} aria-busy={busy === "upload"} className="pointer-coarse:min-h-11" onClick={() => picker.current?.click()} data-testid="initial-home-upload">
                      {busy === "upload" ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <UploadIcon aria-hidden />}
                      {busy === "upload" ? UPLOADING : UPLOAD}
                    </Button>
                    <input ref={picker} type="file" multiple hidden onChange={(event) => void uploadChosen(event)} data-testid="initial-home-upload-input" />
                    <Button type="button" size="sm" variant="outline" disabled={!entries || busy !== null} className="pointer-coarse:min-h-11" onClick={() => guard(() => { dirty.current = false; setOpened(null); setImporting(true) })} data-testid="initial-home-import">
                      <FolderInputIcon aria-hidden />
                      {IMPORT_FROM_DRAFT}
                    </Button>
                  </>
                )}
                <Button type="button" size="sm" variant="ghost" disabled={reading || busy !== null} aria-busy={reading} className="pointer-coarse:min-h-11" onClick={() => void load()} data-testid="initial-home-refresh">
                  <RefreshCwIcon aria-hidden className={cn(reading && "animate-spin motion-reduce:animate-none")} />
                  {REFRESH}
                </Button>
              </div>
              {attention.length > 0 && (
                <section aria-label={ATTENTION} className="flex flex-col gap-1 rounded-md border p-1" data-testid="initial-home-attention">
                  <Button type="button" variant="ghost" size="sm" aria-expanded={attending} className="justify-start pointer-coarse:min-h-11" onClick={() => setAttending(!attending)}>
                    <ChevronRightIcon aria-hidden className={cn("transition-transform motion-reduce:transition-none", attending && "rotate-90")} />
                    <TriangleAlertIcon aria-hidden className="text-amber-700 dark:text-amber-400" />
                    {attentionText(attention.length)}
                  </Button>
                  {attending && (
                    <ul className="flex flex-col gap-0.5">
                      {attention.map((entry) => (
                        <li key={entry.path} data-testid="initial-home-attention-entry" data-path={entry.path}>
                          <button type="button" onClick={() => reveal(entry)} className="flex min-h-9 w-full min-w-0 items-start gap-2 rounded-md px-2 py-1.5 text-left hover:bg-accent/60 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none pointer-coarse:min-h-11">
                            <EntryIcon entry={entry} />
                            <EntryText entry={entry} area="initial" whole />
                          </button>
                        </li>
                      ))}
                    </ul>
                  )}
                </section>
              )}
              <Breadcrumbs folder={shown} go={goTo} />
              {failure && <FailedRead refusal={failure} retry={() => void load()} data-testid="initial-home-failed" />}
              {!entries && !failure && <p role="status" className="text-sm text-muted-foreground">{READING_FILES}</p>}
              {entries && listed.length === 0 && <p className="text-sm text-muted-foreground" data-testid="initial-home-empty">{EMPTY_FOLDER}</p>}
              {listed.length > 0 && <ul aria-label={FILES} className="flex flex-col gap-0.5" data-testid="initial-home-entries">{listed.map(row)}</ul>}
            </div>
            <div className={cn("flex min-h-0 min-w-0 flex-1 flex-col overflow-y-auto p-4 pb-[max(1rem,env(safe-area-inset-bottom))]", !opened && "max-lg:hidden")}>
              {opened ? (
                <FileView key={`${opened.entry.path}:${opened.entry.token}:${opened.bytes === null}`} opened={opened} editable={editable} saving={busy !== null} save={(bytes, executable) => void saveFile(bytes, executable)} back={back} dirty={markDirty} stacked={stacked} />
              ) : (
                <p className="text-sm text-muted-foreground">{NO_FILE_OPEN}</p>
              )}
            </div>
          </div>
        )}
        {naming && entries && <PathDialog naming={naming} entries={entries} close={() => setNaming(null)} />}
        {upload && <ReplaceDialog upload={upload} decide={decide} />}
        <ConfirmAction
          title={deleting ? deleteTitle(deleting.path) : ""}
          detail={deleting ? deleteDetail(deleting.kind) : ""}
          confirm={DELETE}
          open={deleting !== null}
          onOpenChange={(next) => { if (!next) setDeleting(null) }}
          onConfirm={() => { if (deleting) void remove(deleting) }}
          testId="initial-home-delete-confirm"
        />
        <ConfirmAction
          title={DISCARD_EDITS}
          detail={opened ? discardDetail(opened.entry.path) : ""}
          confirm={DISCARD}
          open={leaving !== null}
          onOpenChange={(next) => { if (!next) setLeaving(null) }}
          onConfirm={() => {
            const next = leaving
            setLeaving(null)
            dirty.current = false
            setOpened(null)
            next?.()
          }}
          testId="initial-home-discard-confirm"
        />
      </SheetContent>
    </Sheet>
  )
}
