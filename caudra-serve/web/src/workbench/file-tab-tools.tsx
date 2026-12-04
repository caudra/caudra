import { lazy, Suspense } from "react"
import { worktreeKey, type TabId, type WorktreeRef } from "@/center/model"
import { Button } from "#web/components/ui/button"
import { fileMedia, MEDIA_CAPABILITIES, type MediaItem, type PreviewKind } from "@/media/model"
import { useApp } from "@/store"
import { useHostedWorkbench, type HostedWorkbench } from "./editors"
import { CHANGE_LANGUAGE } from "./language-names"
import { dirty, type Document } from "@/workbench/model"
import { isTypst } from "@/workbench/typst"
import { isGraphFile } from "@/graph/link"
import type { Workbench } from "./use-workbench"

const IntelStatus = lazy(() => import("#web/intel/status"))

export const SAVE = "Save"
export const SAVING = "Saving…"
export const SOURCE = "Source"
export const PREVIEW = "Preview"
export const HEX = "Hex"
export const FIND = "Find"
export const SAVE_AS = "Save…"
const TEXT_PREVIEWS: ReadonlySet<PreviewKind> = new Set(["csv", "tsv", "svg", "markdown", "drawing"])
const TOOL = "min-h-9 text-xs pointer-coarse:min-h-11"

/** The viewer a file tab's document opens in, if any. */
export function documentMedia(path: string, document: Document | null, client: Pick<HostedWorkbench["client"], "worktreeId" | "node" | "instance">): MediaItem | null {
  const snapshot = document?.snapshot
  if (!snapshot) return null
  return fileMedia(path, {
    contentType: snapshot.kind === "text" ? undefined : snapshot.contentType,
    version: snapshot.kind === "stream" ? snapshot.version : undefined,
    worktreeId: client.worktreeId, node: client.node, instance: client.instance,
  })
}

/** Whether `media` is a text format whose source the editor also opens. */
export function hasTextPreview(media: MediaItem | null): media is MediaItem {
  return media !== null && TEXT_PREVIEWS.has(media.kind)
}

/** Whether `media` is of one of `kinds` and its tab keeps notes on it. */
export function takesNotes<Kind extends PreviewKind>(media: MediaItem, ...kinds: Kind[]): media is MediaItem & { kind: Kind } {
  return kinds.some(kind => media.kind === kind) && MEDIA_CAPABILITIES[media.kind].annotate !== null
}

/** Saves the file a tab shows, and keeps the tab open. */
export function useSaveFile(id: TabId, path: string, workbench: Workbench) {
  const keep = useApp(state => state.keepCenterTab)
  return (overwrite = false) => { keep(id); return workbench.save(path, overwrite) }
}

/** A file tab's actions in the tab bar: Find on touch screens while the editor shows,
 * Save while it has unsaved edits, and Source or Preview for a text format with a viewer. A
 * binary file with a viewer has Hex or Preview: its bytes are its source. A `.cgraph` file has
 * Source or Preview like a text format with a viewer. A `.typ` file has
 * Preview, which shows or hides its compiled PDF beside the editor. */
export function FileTabTools({ id }: { id: TabId }) {
  const tab = useApp(state => state.center.tabs[id])
  const setSavingAs = useApp(state => state.setSavingAs)
  const file = tab?.kind === "file" ? tab : null
  const hosted = useHostedWorkbench(file && worktreeKey(file))
  if (tab?.kind === "untitled") return <>
    <LanguageButton id={id} />
    <Button variant="ghost" size="sm" className={TOOL} onClick={() => setSavingAs({ id })}>{SAVE_AS}</Button>
  </>
  if (!file || !hosted) return null
  return <Tools id={id} path={file.path} worktree={file} workbench={hosted.workbench} client={hosted.client} />
}

function Tools({ id, path, worktree, workbench, client }: { id: TabId; path: string; worktree: WorktreeRef; workbench: Workbench; client: HostedWorkbench["client"] }) {
  const sourceOpen = useApp(state => state.sourceOpen[id] ?? false)
  const setSourceOpen = useApp(state => state.setSourceOpen)
  const typstHidden = useApp(state => state.typstPreviewHidden[id] ?? false)
  const setTypstHidden = useApp(state => state.setTypstPreviewHidden)
  const openFind = useApp(state => state.openFind)
  const save = useSaveFile(id, path, workbench)
  const document = Object.hasOwn(workbench.documents, path) ? workbench.documents[path] : null
  const media = documentMedia(path, document, client)
  const toggle = (label: string) => <Button variant="ghost" size="sm" className={TOOL} aria-pressed={sourceOpen} onClick={() => setSourceOpen(id, !sourceOpen)}>{sourceOpen ? PREVIEW : label}</Button>
  const graph = isGraphFile(path)
  if (document?.snapshot?.kind === "binary") return media && toggle(HEX)
  if (document?.snapshot?.kind !== "text") return graph && toggle(SOURCE)
  const textPreview = hasTextPreview(media) || graph
  const editing = (media === null && !graph) || (textPreview && sourceOpen)
  return <>
    {editing && <Suspense fallback={null}><IntelStatus worktree={worktree} path={path} /></Suspense>}
    {editing && <LanguageButton id={id} />}
    {editing && <Button variant="ghost" size="sm" className={`${TOOL} pointer-fine:hidden`} onClick={() => openFind(id)}>{FIND}</Button>}
    {(document.saving || dirty(document)) && <Button variant="ghost" size="sm" className={TOOL} disabled={document.saving} onClick={() => { void save() }}>{document.saving ? SAVING : SAVE}</Button>}
    {textPreview && toggle(SOURCE)}
    {isTypst(path) && <Button variant="ghost" size="sm" className={TOOL} aria-pressed={!typstHidden} onClick={() => setTypstHidden(id, !typstHidden)}>{PREVIEW}</Button>}
  </>
}

/** The language the editor of tab `id` shows, which opens the language picker. */
function LanguageButton({ id }: { id: TabId }) {
  const shown = useApp(state => state.shownLanguage[id])
  const choose = useApp(state => state.setChoosingLanguage)
  if (shown === undefined) return null
  return <Button variant="ghost" size="sm" className={TOOL} title={CHANGE_LANGUAGE} aria-label={`${CHANGE_LANGUAGE}, now ${shown}`} data-testid="language-button" onClick={() => choose(id)}>{shown}</Button>
}
