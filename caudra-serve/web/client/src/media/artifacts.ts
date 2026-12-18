import type { ChatItem } from "@/chat/types"
import type { Turn } from "@/chat/turns"
import { HTML_TITLE, isInline, itemMedia, mediaKey, type MediaItem, type PreviewKind } from "./model"

/** One version of an artifact: the media an item of the transcript showed. */
export interface ArtifactVersion {
  item: MediaItem
  /** The stored media's content hash, which a link pins the version by. Null for a project file,
   * which shows the file as it is now. */
  hash: string | null
  /** The scopes of the cards that showed it while it was the latest, the one that made it first: a
   * transcript item's key, or the nested scope of a call that a batch or snippet there ran. */
  origins: string[]
}

/** What a session made or was given, once however often it was shown, with its versions oldest
 * first. Pages that `render.html` titled alike are versions of one page: the model renders the
 * same title again when it revises a page. The versions `sheet` calls stored of one workbook, and
 * `drawing` calls of one drawing, are versions of it. An untitled page, an image, and any other
 * stored media stand alone. A project file is one artifact that always shows the file as it is now. */
export interface Artifact {
  id: string
  kind: PreviewKind
  title: string
  versions: ArtifactVersion[]
}

/** Which artifact and version a panel shows: a `media` hash pins a version, of `artifact` when it
 * names one, and among versions alike the one the card drawn under the scope `origin` showed. An
 * `artifact` id alone follows that artifact's latest version, and neither follows the artifact
 * changed last. */
export interface ArtifactChoice {
  artifact?: string
  media?: string
  origin?: string
}

export interface ArtifactSelection {
  artifact: Artifact
  version: number
  pinned: boolean
}

/** The media of the last turn seen so far, which tells a new artifact from one a load replayed. */
export interface ArtifactWatch {
  session: string
  /** Whether the session's replay was in when the watch was taken. */
  ready: boolean
  turn: string | null
  seen: ReadonlySet<string>
}

/** Whether a new artifact opens the panel: while the setting allows, never over a phone's chat,
 * never in place of another panel, never under the reader of the panel or a version they pinned,
 * and not again in a turn whose artifacts they closed. */
export interface AutoOpen {
  enabled: boolean
  phone: boolean
  panel: string
  /** The reader has the panel's keyboard focus or pinned a version. */
  busy: boolean
  /** The reader closed the panel during the turn the artifact came from. */
  dismissed: boolean
}

export const ARTIFACTS_PANEL = "preview"
/** Spread under a new choice, so that nothing of the address's choice before it stays. */
export const CLEARED_ARTIFACT_CHOICE: Record<keyof ArtifactChoice, undefined> = { artifact: undefined, media: undefined, origin: undefined }
const CLOSED_PANEL = "chat"
const PAGE_PREFIX = "page:"
const SVG_PREFIX = "svg:"
const SHEET_PREFIX = "sheet:"
const DRAWING_PREFIX = "drawing:"
const MEDIA_PREFIX = "media:"
const FILE_PREFIX = "file:"
const EXTENSIONS: Partial<Record<PreviewKind, string>> = {
  html: "html",
  svg: "svg",
  pdf: "pdf",
  csv: "csv",
  tsv: "tsv",
  markdown: "md",
  sheet: "xlsx",
  drawing: "excalidraw"
}
/** The extensions of the types the media store serves images, audio and video as. */
const SERVED_EXTENSIONS: Record<string, string> = {
  "image/png": "png",
  "image/jpeg": "jpg",
  "image/gif": "gif",
  "image/webp": "webp",
  "image/avif": "avif",
  "image/bmp": "bmp",
  "audio/wav": "wav",
  "audio/ogg": "ogg",
  "audio/flac": "flac",
  "audio/mpeg": "mp3",
  "video/mp4": "mp4",
  "video/webm": "webm"
}
const UNSAFE_NAME = /[\\/:*?"<>|\u0000-\u001f]+/g
const FALLBACK_NAME = "artifact"

/** The artifact `item` is a version of, or null for media no link can name. */
export function artifactId(item: MediaItem): string | null {
  const source = item.source
  if (source?.type === "media" && item.kind === "sheet" && item.path) return `${SHEET_PREFIX}${item.path}`
  if (source?.type === "media" && item.kind === "drawing" && item.path) return `${DRAWING_PREFIX}${item.path}`
  if (source?.type === "media") {
    if (item.kind === "svg" && item.render?.title) return `${SVG_PREFIX}${item.title}`
    if (item.kind === "html" && (item.render?.title || item.title !== HTML_TITLE)) return `${PAGE_PREFIX}${item.title}`
    return `${MEDIA_PREFIX}${source.sha256}`
  }
  if (source?.type === "file") return `${FILE_PREFIX}${mediaKey(item)}`
  return null
}

/** The session's artifacts, the one changed last first. */
export function sessionArtifacts(items: readonly ChatItem[]): Artifact[] {
  const byId = new Map<string, Artifact>()
  const changed = new Map<string, number>()
  items.forEach((entry, position) => {
    for (const { media: item, scope } of itemMedia(entry)) {
      const id = artifactId(item)
      if (id === null) continue
      const hash = item.source?.type === "media" ? item.source.sha256 : null
      const version = { item, hash, origins: [scope] }
      const known = byId.get(id)
      const latest = known?.versions.at(-1)
      if (!known) byId.set(id, { id, kind: item.kind, title: item.title, versions: [version] })
      else if (hash !== null && latest?.hash !== hash) known.versions.push(version)
      else if (latest?.origins.at(-1) !== scope) latest?.origins.push(scope)
      changed.set(id, position)
    }
  })
  return [...byId.values()].sort((first, second) => changed.get(second.id)! - changed.get(first.id)!)
}

export function selectArtifact(artifacts: readonly Artifact[], { artifact, media, origin }: ArtifactChoice): ArtifactSelection | null {
  const candidates = artifact === undefined ? artifacts : artifacts.filter((candidate) => candidate.id === artifact)
  if (media === undefined) {
    const chosen = candidates[0]
    return chosen ? { artifact: chosen, version: chosen.versions.length - 1, pinned: false } : null
  }
  for (const candidate of candidates) {
    const shown = candidate.versions.findLastIndex((entry) => entry.hash === media && origin !== undefined && entry.origins.includes(origin))
    const version = shown >= 0 ? shown : candidate.versions.findLastIndex((entry) => entry.hash === media)
    if (version >= 0) return { artifact: candidate, version, pinned: true }
  }
  return null
}

/** The choice that shows the version of `item` that the card drawn under the scope `origin` showed. */
export function shownChoice(item: MediaItem, origin: string): ArtifactChoice {
  return { artifact: artifactId(item) ?? undefined, media: item.source?.type === "media" ? item.source.sha256 : undefined, origin }
}

/** The choice that shows `artifact` at its `version`th version: the latest follows the artifact, and
 * an earlier one stays pinned. */
export function versionChoice({ id, versions }: Artifact, version: number): ArtifactChoice {
  const { hash, origins } = versions[version]
  return version === versions.length - 1 || hash === null
    ? { ...CLEARED_ARTIFACT_CHOICE, artifact: id }
    : { artifact: id, media: hash, origin: origins[0] }
}

/** The watch after the session's last turn reads as `turn`, and the media its tool calls showed
 * since the watch before. Until the session's replay is in, everything it shows counts as seen, and
 * so does what the step that makes it ready brings: a load hands over its replay in that step. */
export function watchArtifacts(
  watch: ArtifactWatch | null,
  session: string,
  ready: boolean,
  turn: Turn | null,
  entities: Readonly<Record<string, ChatItem>>
): { watch: ArtifactWatch; fresh: MediaItem[]; choice?: ArtifactChoice } {
  const shown = new Map<string, { media: MediaItem; scope: string }>()
  const latest = new Map<string, MediaItem>()
  for (const key of turn?.items ?? []) {
    const entry = entities[key]
    if (entry?.type !== "tool") continue
    for (const publication of itemMedia(entry)) {
      const { media } = publication
      const id = artifactId(media)
      if (id === null) continue
      latest.set(id, media)
      if (!isInline(media)) shown.set(mediaKey(media), publication)
    }
  }
  const next = { session, ready, turn: turn?.id ?? null, seen: new Set(shown.keys()) }
  const known = watch?.session === session && watch.ready && ready ? (watch.turn === next.turn ? watch.seen : new Set<string>()) : null
  if (known === null) return { watch: next, fresh: [] }
  const fresh = [...shown].filter(([key]) => !known.has(key)).map(([, item]) => item)
  const last = fresh.at(-1)
  if (!last) return { watch: next, fresh: [] }
  const id = artifactId(last.media)!
  // An inline revision later in the same update must not replace the deliverable on open.
  const choice = latest.get(id) === last.media ? { ...CLEARED_ARTIFACT_CHOICE, artifact: id } : shownChoice(last.media, last.scope)
  return { watch: next, fresh: fresh.map(({ media }) => media), choice }
}

export function autoOpens({ enabled, phone, panel, busy, dismissed }: AutoOpen): boolean {
  if (!enabled || phone || dismissed) return false
  return panel === CLOSED_PANEL || (panel === ARTIFACTS_PANEL && !busy)
}

/** A file name for a copy of `item`, from its title and, for an image, audio or video, the type it
 * was served as. */
export function artifactFileName(item: MediaItem, contentType?: string | null): string {
  const extension = EXTENSIONS[item.kind] ?? SERVED_EXTENSIONS[contentType?.split(";")[0].trim().toLowerCase() ?? ""]
  const base = item.title.split("/").at(-1)?.replace(UNSAFE_NAME, " ").trim() || FALLBACK_NAME
  return !extension || base.toLowerCase().endsWith(`.${extension}`) ? base : `${base}.${extension}`
}
