import type { ChatItem } from "@/chat/types"
import type { Turn } from "@/chat/turns"
import { HTML_TITLE, isInline, itemMedia, mediaKey, type MediaItem, type MediaRole, type PreviewKind, type ShownMedia } from "./model"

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
  /** The strongest of the roles it was shown in. */
  role: MediaRole
  versions: ArtifactVersion[]
}

/** Which artifact and version a panel shows: a `media` hash pins a version, of `artifact` when it
 * names one, and among versions alike the one the card drawn under the scope `origin` showed. An
 * `artifact` id alone follows that artifact's latest version, and neither shows the gallery. */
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

export const ARTIFACT_GROUPS = ["made", "attached", "viewed"] as const
export type ArtifactGroup = (typeof ARTIFACT_GROUPS)[number]
/** Which artifacts the gallery shows. */
export type ArtifactFilter = { groups: readonly ArtifactGroup[]; query: string }

/** What the agent made in the last turn so far, which tells a new artifact from one a load replayed. */
export interface ArtifactWatch {
  session: string
  /** Whether the session's replay was in when the watch was taken. */
  ready: boolean
  turn: string | null
  seen: ReadonlySet<string>
}

/** Whether a finished artifact opens the panel: while the setting allows, never over a phone's
 * chat, only while no panel is open, and not again in a session whose artifacts the reader closed. */
export interface AutoOpen {
  enabled: boolean
  phone: boolean
  panel: string
  /** A dialog or a fleet page covers the chat. */
  busy: boolean
  /** The reader closed the panel in this session and has not opened it since. */
  dismissed: boolean
}

export const ARTIFACTS_PANEL = "preview"
/** Spread under a new choice, so that nothing of the address's choice before it stays. */
export const CLEARED_ARTIFACT_CHOICE: Record<keyof ArtifactChoice, undefined> = { artifact: undefined, media: undefined, origin: undefined }
const CLOSED_PANEL = "chat"
const ROLE_RANK: Readonly<Record<MediaRole, number>> = { result: 3, made: 2, attached: 1, viewed: 0 }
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
  let shown = 0
  for (const entry of items) {
    for (const { media: item, scope, role } of itemMedia(entry)) {
      const id = artifactId(item)
      if (id === null) continue
      const hash = item.source?.type === "media" ? item.source.sha256 : null
      const version = { item, hash, origins: [scope] }
      const known = byId.get(id)
      const latest = known?.versions.at(-1)
      if (!known) byId.set(id, { id, kind: item.kind, title: item.title, role, versions: [version] })
      else if (hash !== null && latest?.hash !== hash) known.versions.push(version)
      else if (latest?.origins.at(-1) !== scope) latest?.origins.push(scope)
      // A replay repeats the images a tool showed as the user's, so only what the user showed first is attached.
      if (known && role !== "attached" && ROLE_RANK[role] > ROLE_RANK[known.role]) known.role = role
      changed.set(id, ++shown)
    }
  }
  return [...byId.values()].sort((first, second) => changed.get(second.id)! - changed.get(first.id)!)
}

/** The group of the gallery `artifact` shows in: what the agent made, finished or not, is one. */
export function groupOf({ role }: Artifact): ArtifactGroup {
  return role === "result" ? "made" : role
}

/** The artifacts in the groups `filter` shows whose title holds its query, in their order. */
export function filterArtifacts(artifacts: readonly Artifact[], { groups, query }: ArtifactFilter): Artifact[] {
  const sought = query.trim().toLowerCase()
  return artifacts.filter((artifact) => groups.includes(groupOf(artifact)) && artifact.title.toLowerCase().includes(sought))
}

/** The artifact and version a choice names, or null when it names none, as the gallery's does. */
export function selectArtifact(artifacts: readonly Artifact[], { artifact, media, origin }: ArtifactChoice): ArtifactSelection | null {
  if (artifact === undefined && media === undefined) return null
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

/** The watch after the session's last turn reads as `turn`, the ids of the artifacts its tool calls
 * made or changed since the watch before, and the choice that opens the last finished result among
 * them. Until the session's replay is in, everything it shows counts as seen, and so does what the
 * step that makes it ready brings: a load hands over its replay in that step. */
export function watchArtifacts(
  watch: ArtifactWatch | null,
  session: string,
  ready: boolean,
  turn: Turn | null,
  entities: Readonly<Record<string, ChatItem>>
): { watch: ArtifactWatch; fresh: string[]; choice?: ArtifactChoice } {
  const made = new Map<string, ShownMedia>()
  const latest = new Map<string, MediaItem>()
  for (const key of turn?.items ?? []) {
    const entry = entities[key]
    if (entry?.type !== "tool") continue
    for (const publication of itemMedia(entry)) {
      const { media, role } = publication
      const id = artifactId(media)
      if (id === null) continue
      latest.set(id, media)
      if (ROLE_RANK[role] >= ROLE_RANK.made) made.set(`${role}:${id}:${mediaKey(media)}`, publication)
    }
  }
  const next = { session, ready, turn: turn?.id ?? null, seen: new Set(made.keys()) }
  const known = watch?.session === session && watch.ready && ready ? (watch.turn === next.turn ? watch.seen : new Set<string>()) : null
  if (known === null) return { watch: next, fresh: [] }
  const publications = [...made].filter(([key]) => !known.has(key)).map(([, publication]) => publication)
  const fresh = [...new Set(publications.map(({ media }) => artifactId(media)!))]
  const last = publications.findLast(({ role }) => role === "result")
  if (!last) return { watch: next, fresh }
  const id = artifactId(last.media)!
  // An inline revision later in the same update must not replace the deliverable on open.
  const choice = isInline(latest.get(id)!) ? shownChoice(last.media, last.scope) : { ...CLEARED_ARTIFACT_CHOICE, artifact: id }
  return { watch: next, fresh, choice }
}

export function autoOpens({ enabled, phone, panel, busy, dismissed }: AutoOpen): boolean {
  return enabled && !phone && !busy && !dismissed && panel === CLOSED_PANEL
}

/** A file name for a copy of `item`, from its title and, for an image, audio or video, the type it
 * was served as. */
export function artifactFileName(item: MediaItem, contentType?: string | null): string {
  const extension = EXTENSIONS[item.kind] ?? SERVED_EXTENSIONS[contentType?.split(";")[0].trim().toLowerCase() ?? ""]
  const base = item.title.split("/").at(-1)?.replace(UNSAFE_NAME, " ").trim() || FALLBACK_NAME
  return !extension || base.toLowerCase().endsWith(`.${extension}`) ? base : `${base}.${extension}`
}
