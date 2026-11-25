import type { ChatItem } from "@/chat/types"
import type { Turn } from "@/chat/turns"
import { HTML_TITLE, itemMedia, mediaKey, type MediaItem, type PreviewKind } from "./model"

/** One version of an artifact: the media an item of the transcript showed. */
export interface ArtifactVersion {
  item: MediaItem
  /** The stored media's content hash, which a link pins the version by. Null for a project file,
   * which shows the file as it is now. */
  hash: string | null
  /** The transcript item that showed it. */
  origin: string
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

/** Which artifact and version a panel shows: a `media` hash pins a version, an `artifact` id
 * follows that artifact's latest version, and neither follows the artifact changed last. */
export interface ArtifactChoice {
  artifact?: string
  media?: string
}

export interface ArtifactSelection {
  artifact: Artifact
  version: number
  pinned: boolean
}

/** The media of the last turn seen so far, which tells a new artifact from one a load replayed. */
export interface ArtifactWatch {
  session: string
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
const CLOSED_PANEL = "chat"
const PAGE_PREFIX = "page:"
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
  if (source?.type === "media")
    return item.kind === "html" && item.title !== HTML_TITLE ? `${PAGE_PREFIX}${item.title}` : `${MEDIA_PREFIX}${source.sha256}`
  if (source?.type === "file") return `${FILE_PREFIX}${mediaKey(item)}`
  return null
}

/** The session's artifacts, the one changed last first. */
export function sessionArtifacts(items: readonly ChatItem[]): Artifact[] {
  const byId = new Map<string, Artifact>()
  const changed = new Map<string, number>()
  items.forEach((entry, position) => {
    for (const item of itemMedia(entry)) {
      const id = artifactId(item)
      if (id === null) continue
      const hash = item.source?.type === "media" ? item.source.sha256 : null
      const version = { item, hash, origin: entry.key }
      const known = byId.get(id)
      if (!known) byId.set(id, { id, kind: item.kind, title: item.title, versions: [version] })
      else if (hash !== null && known.versions.at(-1)?.hash !== hash) known.versions.push(version)
      changed.set(id, position)
    }
  })
  return [...byId.values()].sort((first, second) => changed.get(second.id)! - changed.get(first.id)!)
}

export function selectArtifact(artifacts: readonly Artifact[], { artifact, media }: ArtifactChoice): ArtifactSelection | null {
  if (media !== undefined) {
    for (const candidate of artifacts) {
      const version = candidate.versions.findLastIndex((entry) => entry.hash === media)
      if (version >= 0) return { artifact: candidate, version, pinned: true }
    }
    return null
  }
  const chosen = artifact === undefined ? artifacts[0] : artifacts.find((candidate) => candidate.id === artifact)
  return chosen ? { artifact: chosen, version: chosen.versions.length - 1, pinned: false } : null
}

/** The watch after the session's last turn reads as `turn`, and the media its tool calls showed
 * since the watch before. Until the session's replay is in, everything it shows counts as seen. */
export function watchArtifacts(
  watch: ArtifactWatch | null,
  session: string,
  ready: boolean,
  turn: Turn | null,
  entities: Readonly<Record<string, ChatItem>>
): { watch: ArtifactWatch; fresh: MediaItem[] } {
  const shown = new Map<string, MediaItem>()
  for (const key of turn?.items ?? []) {
    const entry = entities[key]
    if (entry?.type === "tool") for (const item of itemMedia(entry)) if (artifactId(item) !== null) shown.set(mediaKey(item), item)
  }
  const next = { session, turn: turn?.id ?? null, seen: new Set(shown.keys()) }
  const known = watch?.session === session && ready ? (watch.turn === next.turn ? watch.seen : new Set<string>()) : null
  if (known === null) return { watch: next, fresh: [] }
  return { watch: next, fresh: [...shown].filter(([key]) => !known.has(key)).map(([, item]) => item) }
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
