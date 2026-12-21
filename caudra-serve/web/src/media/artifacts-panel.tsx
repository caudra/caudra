import { lazy, Suspense, useEffect, useMemo, useState } from "react"
import { ArrowLeftIcon, FolderInputIcon, LayersIcon } from "lucide-react"
import { toast } from "sonner"

import { isSignedIn } from "#web/lib/server-status"
import { usePanel } from "#web/router"
import { useApp } from "@/store"
import { EMPTY_TRANSCRIPT, itemsOf } from "@/chat/reducer"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { MAX_IMAGE_BYTES, MAX_TEXT_BYTES, imageRefusal, textAttachment, type Attachment } from "@/composer/draft"
import { toBase64 } from "@/lib/base64"
import type { NodeId } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { ARTIFACTS_PANEL, CLEARED_ARTIFACT_CHOICE, artifactFileName, selectArtifact, sessionArtifacts, shownChoice, versionChoice, type Artifact, type ArtifactChoice } from "@/media/artifacts"
import { MEDIA_CAPABILITIES, isInline, previewKind, type MediaItem } from "@/media/model"
import { liveSheet, previewText } from "@/media/sheet"
import type { Made } from "@/sessions/send-to"
import type { Source } from "@/sessions/source"
import { sourceUrl } from "@/media/source"
import { SaveToDialog } from "#web/workbench/save-as-dialog"
import { SendToSession } from "#web/sessions/send-to-session"
import { worktreeRefOf } from "#web/workbench/use-worktree"
import { ARTIFACTS_PANEL_ATTRIBUTE } from "./auto-open"
import { MediaProvider, useMediaRetry, useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "./context"
import { mediaError, mediaRequest, probeMedia } from "./client"
import { Download } from "./download"
import { boundedBlob } from "./resource"
import { attachedPicture, NotDrawn } from "./drawing-render"
import { notDrawn, pictureNote } from "./drawing-words"
import { useMediaSendTo } from "./use-media-send-to"

const Preview = lazy(() => import("./preview"))

export const ARTIFACTS = "Artifacts"
export const SAVE_TO_PROJECT = "Save to project"
export const SHOW_LATEST = "Show latest"
export const NO_ARTIFACTS = "Pages, images, and files from this conversation show here."
/** The most a project copy holds, as the workbench writes files; a drawing may hold more. */
export const SAVE_BYTES = 8 * 1024 * 1024
const MIB = 1024 * 1024
const TOO_LARGE_TO_ATTACH = "This file is too large to attach. Download it instead."
const NO_TRANSCRIPTS: never[] = []
const PICTURE_EXTENSION = ".png"

type Saving = { item: MediaItem; blob: Blob }
type StrayMedia = { key: string; attempt: number; item?: MediaItem; error?: unknown }

/** The session's artifacts, one at a time in a viewer, or all of them in a list. */
export default function ArtifactsPanel() {
  const { search, sessionId, setPanel } = usePanel()
  const { node } = useMediaTarget(sessionId)
  const worktree = useMediaWorktree(sessionId)
  // Renders again once the session's worktree is known, so its workbooks open live.
  useMediaWorktreeKey(sessionId)
  const signedIn = useApp(isSignedIn)
  const entities = useApp((state) => ((sessionId ? state.sessions[sessionId] : null) ?? EMPTY_TRANSCRIPT).entities)
  const turns = useApp((state) => ((sessionId ? state.sessions[sessionId] : null) ?? EMPTY_TRANSCRIPT).turns)
  const artifacts = useMemo(() => sessionArtifacts(itemsOf({ entities, turns })), [entities, turns])
  // An unpinned panel normally follows new work. Inline publications update the list only.
  const [following, setFollowing] = useState<{ route: string; choice: ArtifactChoice } | null>(null)
  const route = JSON.stringify([sessionId, search.artifact])
  const latest = selectArtifact(artifacts, search)
  const current = latest?.artifact.versions[latest.version]
  const hold = current && !latest?.pinned && isInline(current.item) && following?.route === route
  const selection = (hold && following ? selectArtifact(artifacts, following.choice) : null) ?? latest
  useEffect(() => {
    if (!current || latest?.pinned) setFollowing(null)
    else if (!hold) setFollowing({ route, choice: shownChoice(current.item, current.origins[0]) })
  }, [route, current, latest?.pinned, hold])
  const stray = useStrayMedia(selection === null ? search.media : undefined, node, sessionId ?? undefined)
  const [listing, setListing] = useState(false)
  if (!signedIn) return <p className="media-placeholder">Sign in to view media.</p>
  const version = selection?.artifact.versions[selection.version]
  const shown = version?.item ?? stray.item
  const item = shown?.source?.type === "media"
    ? { ...shown, source: { ...shown.source, node: shown.source.node ?? node } }
    : shown
  const onDisk = item?.kind === "sheet" ? liveSheet(item, worktree()) : null
  const live = selection?.pinned === false ? onDisk : null
  const show = (artifact: Artifact) => {
    setFollowing(null)
    setListing(false)
    setPanel(ARTIFACTS_PANEL, { ...CLEARED_ARTIFACT_CHOICE, artifact: artifact.id })
  }
  const body = (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="media-panel" {...{ [ARTIFACTS_PANEL_ATTRIBUTE]: "" }}>
      <div className="media-toolbar shrink-0 border-b">
        <button className="media-action" aria-expanded={listing} onClick={() => setListing(!listing)}>
          {listing ? <ArrowLeftIcon className="size-4" /> : <LayersIcon className="size-4" />}
          {`${ARTIFACTS} (${artifacts.length})`}
        </button>
        {!listing && selection && (
          <>
            {selection.artifact.versions.length > 1 && (
              <select
                aria-label="Version"
                className="h-8 rounded-md border bg-background px-2 text-xs"
                value={selection.version}
                onChange={(event) => {
                  setFollowing(null)
                  setPanel(ARTIFACTS_PANEL, versionChoice(selection.artifact, Number(event.target.value)))
                }}
              >
                {selection.artifact.versions.map((_, index) => (
                  <option key={index} value={index}>
                    {`Version ${index + 1}${index === selection.artifact.versions.length - 1 ? " (latest)" : ""}`}
                  </option>
                ))}
              </select>
            )}
            {selection.pinned && (selection.version < selection.artifact.versions.length - 1 || onDisk !== null) && (
              <button className="media-action" onClick={() => show(selection.artifact)}>{SHOW_LATEST}</button>
            )}
          </>
        )}
        {!listing && item && <ArtifactActions item={item} sentFrom={selection ? { kind: "other", key: `artifact:${sessionId}:${selection.artifact.id}` } : undefined} />}
      </div>
      {listing ? (
        <ArtifactList artifacts={artifacts} current={selection?.artifact.id ?? null} show={show} />
      ) : item ? (
        <Suspense fallback={<p className="media-placeholder">Loading preview…</p>}>
          <Preview key={live ? selection?.artifact.id : version ? `${selection?.artifact.id}:${selection?.version}:${version.origins[0]}` : search.media} item={item} live={live} />
        </Suspense>
      ) : (
        <p className="media-placeholder" role="status">
          {search.media ? (stray.error ? mediaError(stray.error) : "Loading preview…") : NO_ARTIFACTS}
          {stray.button}
        </p>
      )}
    </div>
  )
  return sessionId ? <MediaProvider transcripts={NO_TRANSCRIPTS} sessionId={sessionId}>{body}</MediaProvider> : body
}

function ArtifactList({ artifacts, current, show }: { artifacts: Artifact[]; current: string | null; show: (artifact: Artifact) => void }) {
  if (artifacts.length === 0) return <p className="media-placeholder">{NO_ARTIFACTS}</p>
  return (
    <ul aria-label={ARTIFACTS} className="min-h-0 flex-1 overflow-y-auto p-2">
      {artifacts.map((artifact) => (
        <li key={artifact.id}>
          <button
            className="flex w-full min-w-0 flex-col rounded-md px-3 py-2 text-left hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring aria-[current=true]:bg-accent"
            aria-current={artifact.id === current}
            onClick={() => show(artifact)}
          >
            <span className="truncate text-sm">{artifact.title}</span>
            <span className="text-xs text-muted-foreground">
              {MEDIA_CAPABILITIES[artifact.kind].label}
              {artifact.versions.length > 1 ? ` · ${artifact.versions.length} versions` : ""}
            </span>
          </button>
        </li>
      ))}
    </ul>
  )
}

/** Download, Save to project, and adding to a session, as far as the kind of `item` allows.
 * `sentFrom` names the artifact, as what it adds to a session came from. */
function ArtifactActions({ item, sentFrom }: { item: MediaItem; sentFrom?: Source }) {
  const source = item.source
  const capabilities = MEDIA_CAPABILITIES[item.kind]
  const { sessionId } = usePanel()
  const worktree = useMediaWorktree(sessionId)
  const { node } = useMediaTarget(sessionId)
  const sendTo = useMediaSendTo(item, sentFrom)
  const openFile = useApp((state) => state.openFile)
  const [saving, setSaving] = useState<Saving | null>(null)
  const [busy, setBusy] = useState(false)
  const shownCells = item.kind === "sheet" ? previewText(item) : undefined
  if (!source || source.type === "base64") return null
  const read = async (limit: number, tooLarge: string) => {
    const { blob, truncated } = await boundedBlob(await mediaRequest(sourceUrl(source, worktree(), node)), limit)
    if (truncated) throw new Error(tooLarge)
    return blob
  }
  const run = (action: () => Promise<unknown>) => () => {
    setBusy(true)
    action()
      .catch((error: unknown) => toast.error(error instanceof NotDrawn ? notDrawn(error.message) : mediaError(error)))
      .finally(() => setBusy(false))
  }
  const attach = async (): Promise<Made> => {
    if (shownCells) return { attachments: [{ ...textAttachment(shownCells), name: artifactFileName(item) }] }
    const limit = capabilities.attach === "image" ? MAX_IMAGE_BYTES : MAX_TEXT_BYTES
    const { blob, omitted } =
      item.kind === "drawing"
        ? await attachedPicture(item, { tree: worktree(), node, session: sessionId ?? undefined }, limit)
        : { blob: await read(limit + 1, TOO_LARGE_TO_ATTACH), omitted: [] }
    const name = item.kind === "drawing" ? `${artifactFileName(item)}${PICTURE_EXTENSION}` : artifactFileName(item, blob.type)
    let attachment: Attachment
    if (capabilities.attach === "image") {
      const refusal = imageRefusal(blob)
      if (refusal) throw new Error(refusal)
      const data = toBase64(new Uint8Array(await blob.arrayBuffer()))
      attachment = { id: randomId(), kind: "image", name, size: blob.size, mimeType: blob.type, data, ...(omitted.length > 0 && { note: pictureNote(omitted) }) }
    } else {
      attachment = { ...textAttachment(await blob.text()), name }
    }
    return { attachments: [attachment] }
  }
  const prepare = () => {
    setBusy(true)
    return attach()
      .catch((error: unknown) => ({ refused: error instanceof NotDrawn ? notDrawn(error.message) : mediaError(error) }))
      .finally(() => setBusy(false))
  }
  return (
    <div className="ml-auto flex flex-wrap items-center gap-1">
      <Download source={source} title={artifactFileName(item)} />
      {capabilities.save && source.type === "media" && (
        <button
          className="media-action"
          disabled={busy}
          onClick={run(async () => setSaving({ item, blob: await read(saveBytes(item.kind), tooLargeToSave(item.kind)) }))}
        >
          <FolderInputIcon className="size-4" />
          {SAVE_TO_PROJECT}
        </button>
      )}
      {capabilities.attach && shownCells !== null && <SendToSession media sendTo={sendTo} build={prepare} disabled={busy} />}
      {saving && (
        <SaveToDialog
          title={SAVE_TO_PROJECT}
          description={`Pick where a copy of ${saving.item.title} goes. Caudra makes any missing folders.`}
          suggested={artifactFileName(saving.item, saving.blob.type)}
          write={(client, path, hash) => client.writeBytes(path, saving.blob, hash)}
          saved={(target, path) => {
            setSaving(null)
            toast.success(`Saved ${path}`, { action: { label: "Open", onClick: () => openFile(worktreeRefOf(target), path) } })
          }}
          close={() => setSaving(null)}
        />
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

/** The most a project copy of media of `kind` may hold, as the workbench writes it. */
function saveBytes(kind: MediaItem["kind"]): number {
  return kind === "drawing" ? DRAWING_LIMITS.bytes : SAVE_BYTES
}

/** Why media of `kind` has no project copy once it is over `saveBytes`. */
export function tooLargeToSave(kind: MediaItem["kind"]): string {
  return `This file is over the ${saveBytes(kind) / MIB} MiB a project copy can hold.`
}
