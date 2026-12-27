import { lazy, Suspense, useEffect, useMemo, useRef, useState } from "react"
import { ArrowLeftIcon, MaximizeIcon } from "lucide-react"

import { isSignedIn } from "#web/lib/server-status"
import { usePanel } from "#web/router"
import { EMPTY_TRANSCRIPT, itemsOf } from "@/chat/reducer"
import type { NodeId } from "@/lib/node"
import { ARTIFACTS_PANEL, CLEARED_ARTIFACT_CHOICE, filterArtifacts, selectArtifact, sessionArtifacts, versionChoice, type Artifact, type ArtifactChoice, type ArtifactFilter, type ArtifactSelection } from "@/media/artifacts"
import { MEDIA_CAPABILITIES, previewKind, type ImageMedia, type MediaItem } from "@/media/model"
import { liveSheet } from "@/media/sheet"
import { useApp } from "@/store"
import { ArtifactActions } from "./artifact-actions"
import { ArtifactGallery, type GalleryPlace } from "./artifact-gallery"
import { mediaError, probeMedia } from "./client"
import { MediaProvider, useMediaRetry, useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "./context"
import { useNewArtifacts } from "./new-artifacts"
import { Stepper, type Browse } from "./stepper"

const Preview = lazy(() => import("./preview"))
const Lightbox = lazy(() => import("./lightbox"))

export const ALL_ARTIFACTS = "All artifacts"
export const SHOW_LATEST = "Show latest"
export const FULLSCREEN = "Fullscreen"
export const IN_FULLSCREEN = "Open in fullscreen."
const LOADING_PREVIEW = "Loading preview…"
const LOADING_ARTIFACTS = "Loading artifacts…"
const NO_TRANSCRIPTS: never[] = []
const STARTING_FILTER: ArtifactFilter = { groups: ["made", "attached"], query: "" }

type StrayMedia = { key: string; attempt: number; item?: MediaItem; error?: unknown }

/** The session's artifacts: all of them in a gallery, or one in a viewer, which can fill the page. */
export default function ArtifactsPanel() {
  const { sessionId } = usePanel()
  const signedIn = useApp(isSignedIn)
  if (!signedIn) return <p className="media-placeholder">Sign in to view media.</p>
  const panel = <SessionArtifacts key={sessionId ?? ""} sessionId={sessionId} />
  return sessionId ? <MediaProvider transcripts={NO_TRANSCRIPTS} sessionId={sessionId}>{panel}</MediaProvider> : panel
}

function SessionArtifacts({ sessionId }: { sessionId: string | null }) {
  const { search, setPanel } = usePanel()
  const { node } = useMediaTarget(sessionId)
  const worktree = useMediaWorktree(sessionId)
  // Renders again once the session's worktree is known, so its workbooks open live.
  useMediaWorktreeKey(sessionId)
  const loading = useApp((state) => sessionId !== null && state.sessions[sessionId]?.readiness !== "ready")
  const entities = useApp((state) => ((sessionId ? state.sessions[sessionId] : null) ?? EMPTY_TRANSCRIPT).entities)
  const turns = useApp((state) => ((sessionId ? state.sessions[sessionId] : null) ?? EMPTY_TRANSCRIPT).turns)
  const artifacts = useMemo(() => sessionArtifacts(itemsOf({ entities, turns })), [entities, turns])
  const unseen = useNewArtifacts()
  const [filter, setFilter] = useState(STARTING_FILTER)
  const [fullscreen, setFullscreen] = useState(false)
  const place = useRef<GalleryPlace>({ top: 0, artifact: null })
  const selection = selectArtifact(artifacts, search)
  const stray = useStrayMedia(selection === null ? search.media : undefined, node, sessionId ?? undefined)
  const show = (choice: ArtifactChoice) => setPanel(ARTIFACTS_PANEL, { ...CLEARED_ARTIFACT_CHOICE, ...choice })
  const located = (item: MediaItem): MediaItem => (item.source?.type === "media" ? ({ ...item, source: { ...item.source, node: item.source.node ?? node } } as MediaItem) : item)

  if (selection === null && search.media === undefined) {
    if (artifacts.length === 0 && loading) return <p className="media-placeholder" role="status">{LOADING_ARTIFACTS}</p>
    return (
      <div className="flex min-h-0 flex-1 flex-col" data-testid="media-panel">
        <ArtifactGallery artifacts={artifacts} unseen={unseen} filter={filter} setFilter={setFilter} place={place} open={({ id }) => show({ artifact: id })} />
      </div>
    )
  }

  const version = selection?.artifact.versions[selection.version]
  const shown = version?.item ?? stray.item
  const item = shown && located(shown)
  const onDisk = item?.kind === "sheet" ? liveSheet(item, worktree()) : null
  const live = selection?.pinned === false ? onDisk : null
  const viewKey = live ? selection!.artifact.id : version ? `${selection!.artifact.id}:${selection!.version}:${version.origins[0]}` : (search.media ?? "")
  const browse = selection ? browseArtifacts(selection.artifact, artifacts, filter, located, (next) => show({ artifact: next.id })) : undefined
  const heading = selection && (
    <Versions selection={selection} show={show} behind={selection.pinned && (selection.version < selection.artifact.versions.length - 1 || onDisk !== null)} />
  )
  const sentFrom = selection ? ({ kind: "other", key: `artifact:${sessionId}:${selection.artifact.id}` } as const) : undefined
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="media-panel">
      <div className="media-toolbar @container/artifact shrink-0 flex-nowrap!">
        <button
          className="media-action"
          aria-label={ALL_ARTIFACTS}
          title={ALL_ARTIFACTS}
          onClick={() => {
            place.current.artifact = selection?.artifact.id ?? null
            show({})
          }}
        >
          <ArrowLeftIcon className="size-4" />
        </button>
        <div className="min-w-0 flex-1 px-1">
          <h3 className="truncate text-sm font-medium" title={item?.title}>{item?.title}</h3>
          {heading}
        </div>
        {browse && browse.count > 1 && <Stepper browse={browse} />}
        {item && !fullscreen && (
          <ArtifactActions item={item} sentFrom={sentFrom}>
            <button className="media-action" aria-label={FULLSCREEN} title={FULLSCREEN} onClick={() => setFullscreen(true)}>
              <MaximizeIcon className="size-4" />
            </button>
          </ArtifactActions>
        )}
      </div>
      {!item ? (
        <p className="media-placeholder" role="status">
          {stray.error ? mediaError(stray.error) : LOADING_PREVIEW}
          {stray.button}
        </p>
      ) : fullscreen ? (
        // One view of a workbook at a time: each saves what it holds.
        <>
          <p className="media-placeholder">{IN_FULLSCREEN}</p>
          <Suspense>
            <Lightbox filled item={item} viewKey={viewKey} live={live} browse={browse} heading={heading} actions={<ArtifactActions item={item} sentFrom={sentFrom} />} close={() => setFullscreen(false)} />
          </Suspense>
        </>
      ) : (
        <Suspense fallback={<p className="media-placeholder">{LOADING_PREVIEW}</p>}>
          <Preview key={viewKey} item={item} live={live} />
        </Suspense>
      )}
    </div>
  )
}

/** The artifacts around `current` in the gallery's order, or in the order of all of them when the
 * gallery's filter leaves it out. */
function browseArtifacts(current: Artifact, artifacts: readonly Artifact[], filter: ArtifactFilter, located: (item: MediaItem) => MediaItem, open: (artifact: Artifact) => void): Browse {
  const filtered = filterArtifacts(artifacts, filter)
  const order = filtered.includes(current) ? filtered : artifacts
  const index = order.indexOf(current)
  const at = (place: number) => order[(place + order.length) % order.length]
  const image = (place: number): ImageMedia | undefined => {
    const item = located(at(place).versions.at(-1)!.item)
    return item.kind === "image" ? item : undefined
  }
  return { noun: "artifact", index, count: order.length, go: (place) => open(at(place)), previous: image(index - 1), next: image(index + 1) }
}

/** What the artifact is, which of its versions shows, and a way to the latest while one `behind` it does. */
function Versions({ selection: { artifact, version }, behind, show }: { selection: ArtifactSelection; behind: boolean; show: (choice: ArtifactChoice) => void }) {
  return (
    <div className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
      <span className="truncate">{MEDIA_CAPABILITIES[artifact.kind].label}</span>
      {artifact.versions.length > 1 && (
        <select
          aria-label="Version"
          className="min-w-0 rounded bg-transparent hover:text-foreground pointer-coarse:min-h-11"
          value={version}
          onChange={(event) => show(versionChoice(artifact, Number(event.target.value)))}
        >
          {artifact.versions.map((_, index) => (
            <option key={index} value={index}>
              {`Version ${index + 1}${index === artifact.versions.length - 1 ? " (latest)" : ""}`}
            </option>
          ))}
        </select>
      )}
      {behind && (
        <button className="shrink-0 rounded text-foreground underline underline-offset-2 pointer-coarse:min-h-11" onClick={() => show({ artifact: artifact.id })}>
          {SHOW_LATEST}
        </button>
      )}
    </div>
  )
}

/** A stored media hash a link names that this session's artifacts do not hold, read from the
 * media store. */
function useStrayMedia(hash: string | undefined, node: NodeId, session?: string) {
  const online = useApp((state) => state.connection === "online")
  const key = JSON.stringify([hash, node, session])
  const [resolved, setResolved] = useState<StrayMedia | null>(null)
  const current = resolved?.key === key ? resolved : null
  const { attempt, button } = useMediaRetry(current?.error, node, session)
  const done = current?.attempt === attempt
  useEffect(() => {
    if (!hash || !online || done) return
    const controller = new AbortController()
    setResolved(null)
    void probeMedia(hash, controller.signal, node, session)
      .then((response) => {
        const source = { type: "media" as const, node, sha256: hash, bytes: Number(response.headers.get("content-length")) || 0 }
        const kind = previewKind({ contentType: response.headers.get("content-type")?.split(";")[0] })
        if (!kind) throw new Error("This media format cannot be previewed.")
        const title = `${kind.toUpperCase()} preview`
        const item: MediaItem = kind === "pdf" ? { kind, title, source, pages: 0 } : { kind, title, source }
        if (!controller.signal.aborted) setResolved({ key, attempt, item })
      })
      .catch((error) => {
        if (!controller.signal.aborted) setResolved({ key, attempt, error })
      })
    return () => controller.abort()
  }, [key, hash, online, node, session, done, attempt])
  return { ...current, button }
}
