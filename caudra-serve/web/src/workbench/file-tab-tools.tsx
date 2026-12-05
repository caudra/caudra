import { lazy, Suspense } from "react"
import { worktreeKey, type TabId, type WorktreeRef } from "@/center/model"
import { Button } from "#web/components/ui/button"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import type { TextView } from "@/store/center"
import { useChooseTextView, useTextView, useTextViews, viewFamily, type ViewFamily } from "./text-view-setting"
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
export const SPLIT = "Split"
export const VIEW = "View"
export const HEX = "Hex"
export const FIND = "Find"
export const SAVE_AS = "Save…"
export const VIEW_LABELS: Record<TextView, string> = { preview: PREVIEW, split: SPLIT, source: SOURCE }
const VIEW_TITLES: Record<TextView, string> = { preview: "Show the preview", split: "Show the editor and the preview side by side", source: "Show the editor" }
const TEXT_PREVIEWS: ReadonlySet<PreviewKind> = new Set(["csv", "tsv", "svg", "markdown", "html", "drawing"])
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
 * Save while it has unsaved edits, Preview, Split and Source for Markdown, HTML, CSV and TSV, and
 * Source or Preview for another text format with a viewer. A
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
  const view = useTextView(id, media)
  const toggle = (label: string) => <Button variant="ghost" size="sm" className={TOOL} aria-pressed={sourceOpen} onClick={() => setSourceOpen(id, !sourceOpen)}>{sourceOpen ? PREVIEW : label}</Button>
  const graph = isGraphFile(path)
  if (document?.snapshot?.kind === "binary") return media && toggle(HEX)
  if (document?.snapshot?.kind !== "text") return graph && toggle(SOURCE)
  const textPreview = hasTextPreview(media) || graph
  const family = viewFamily(media)
  const editing = (media === null && !graph) || (textPreview && (view === null ? sourceOpen : view !== "preview"))
  return <>
    {editing && <Suspense fallback={null}><IntelStatus worktree={worktree} path={path} /></Suspense>}
    {editing && <LanguageButton id={id} />}
    {editing && <Button variant="ghost" size="sm" className={`${TOOL} pointer-fine:hidden`} onClick={() => openFind(id)}>{FIND}</Button>}
    {(document.saving || dirty(document)) && <Button variant="ghost" size="sm" className={TOOL} disabled={document.saving} onClick={() => { void save() }}>{document.saving ? SAVING : SAVE}</Button>}
    {family !== null && view !== null ? <TextViewChoice id={id} family={family} view={view} /> : textPreview && toggle(SOURCE)}
    {isTypst(path) && <Button variant="ghost" size="sm" className={TOOL} aria-pressed={!typstHidden} onClick={() => setTypstHidden(id, !typstHidden)}>{PREVIEW}</Button>}
  </>
}

/** Preview, Split or Source for tab `id`, the one picked also how files of `family` open next.
 * A small screen offers no Split. */
function TextViewChoice({ id, family, view }: { id: TabId; family: ViewFamily; view: TextView }) {
  const views = useTextViews()
  const choose = useChooseTextView(id, family)
  return <ToggleGroup type="single" size="sm" spacing={0} aria-label={VIEW} value={view} onValueChange={(next: string) => { if (isTextView(next)) choose(next) }}>
    {views.map(option => <ToggleGroupItem key={option} value={option} className={TOOL} title={VIEW_TITLES[option]}>{VIEW_LABELS[option]}</ToggleGroupItem>)}
  </ToggleGroup>
}

const isTextView = (value: string): value is TextView => Object.hasOwn(VIEW_LABELS, value)

/** The language the editor of tab `id` shows, which opens the language picker. */
function LanguageButton({ id }: { id: TabId }) {
  const shown = useApp(state => state.shownLanguage[id])
  const choose = useApp(state => state.setChoosingLanguage)
  if (shown === undefined) return null
  return <Button variant="ghost" size="sm" className={TOOL} title={CHANGE_LANGUAGE} aria-label={`${CHANGE_LANGUAGE}, now ${shown}`} data-testid="language-button" onClick={() => choose(id)}>{shown}</Button>
}
