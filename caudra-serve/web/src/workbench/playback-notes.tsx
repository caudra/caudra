import { lazy, Suspense, useEffect, useRef, useState, type KeyboardEvent } from "react"
import { FlagTriangleLeftIcon, FlagTriangleRightIcon, PencilIcon, StickyNoteIcon } from "lucide-react"
import { toast } from "sonner"

import type { Mark } from "@/annotate/marks"
import {
  ADD_NOTE,
  MARK_FRAME,
  PLAY_NOTE,
  SET_END,
  SET_START,
  contained,
  frameName,
  frameTitle,
  markedAt,
  markedStretch,
  markingPhrase,
  noteRefusal,
  playbackChanged,
  unreadablePlaybackNotes,
  type Marking,
  type Playback
} from "@/annotate/playback"
import { describeSidecar, marksLeft, targetPhrase, withNoteText, withTimedNote, withoutNote, type Note, type NoteTarget, type Stretch } from "@/annotate/sidecar"
import { MAX_IMAGE_BYTES, WITH_MARKS, textAttachment, type ImageAttachment } from "@/composer/draft"
import { errorMessage } from "@/lib/error-message"
import { randomId } from "@/lib/random-id"
import type { FileMedia } from "@/media/model"
import type { Made } from "@/sessions/send-to"
import type { WorktreeFile } from "@/sessions/source"
import type { Stream } from "@/workbench/schema"
import { NotesList, type NoteAction } from "#web/annotate/notes-list"
import { canvasPicture, drawMarks, type Picture } from "#web/annotate/render"
import { NOTES_NOT_SAVED, isConflict, useSidecar } from "#web/annotate/use-sidecar"
import { keyContext } from "#web/lib/keybindings"
import { changedSince } from "#web/media/client"
import { SendToSession } from "#web/sessions/send-to-session"
import { useSendTo } from "#web/sessions/use-send-to"
import type { HostedWorkbench } from "./editors"
import { NEWER_NOTES, SAVE_NOTES, notesName } from "./image-notes"
import type { Workbench } from "./use-workbench"

const PlaybackPreview = lazy(() => import("#web/media/playback-preview"))
const Editor = lazy(() => import("#web/annotate/editor"))

export const FRAME_FAILED = "Could not read this frame of the video. Try again."
const LOADING = <p className="media-placeholder">Loading preview…</p>
const START_KEY = "i"
const END_KEY = "o"
const ADD_KEY = "n"
/** Attaching notes adds the frames of at most this many marked notes. */
const MAX_ATTACHED_FRAMES = 4
/** How long a player may take to reach a frame before it is given up. */
const FRAME_WAIT_MS = 10_000
/** `HTMLMediaElement.HAVE_METADATA`: the player knows the media's length and size. */
const HAVE_METADATA = 1
/** `HTMLMediaElement.HAVE_CURRENT_DATA`: the player holds the frame at its current time. */
const HAVE_CURRENT_DATA = 2
const PLAYER_EVENTS = ["loadedmetadata", "emptied"]
const MARK_EVENTS = ["timeupdate", "seeked", "loadedmetadata", "resize"]

/** The annotation editor open over the frame where `stretch` starts, taking at most `limit` marks. */
type Editing = { picture: Picture; stretch: Stretch; limit: number }

/** An audio or video file in a tab, played at one version, with the notes kept beside it. Each note
 * points at a stretch of the file: I sets where the next one starts and O where it ends, from the
 * time the player shows, and N adds it, or adds an instant when only one is set. Mark frame does the
 * same on a video, once the frame where the note starts is marked in the annotation editor. Notes
 * save with the hash of the version played, never to the file, so the tab says when the file has
 * changed since. The list below edits each note's text, deletes notes, and plays the stretch a note
 * points at. Adding to a session adds the notes in words and, while they were made on this version, the
 * frames of the first marked notes with their marks drawn in. A large file streams at the version
 * `stream` names until the tab reloads, and `changed` hears when the file has left it; otherwise the
 * tab probes for a version, and probes again once the file has left it. */
export default function PlaybackNotes({
  item,
  path,
  client,
  workbench,
  stream,
  changed,
  source
}: {
  item: FileMedia & { kind: Playback }
  path: string
  client: HostedWorkbench["client"]
  workbench: Workbench
  stream?: Pick<Stream, "version">
  changed?: () => void
  source: WorktreeFile
}) {
  const media = item.kind
  const { notes, save, change, settled } = useSidecar(client, workbench, path, media)
  const [probed, setProbed] = useState<string | null>(null)
  const [probes, setProbes] = useState(0)
  const [hashed, setHashed] = useState<{ version: string; sha256: string } | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [player, setPlayer] = useState<HTMLMediaElement | null>(null)
  const [ready, setReady] = useState(false)
  const [marking, setMarking] = useState<Marking>({})
  const [editing, setEditing] = useState<Editing | null>(null)
  const [active, setActive] = useState<string | null>(null)
  /** The hash of each version asked for, so a version is hashed once. */
  const hashes = useRef(new Map<string, Promise<string>>())
  /** The notes being added, one after another, so each numbers after the last. */
  const adding = useRef(Promise.resolve())
  const stopPlaying = useRef<(() => void) | null>(null)
  const sendTo = useSendTo(source)
  const name = path.split("/").at(-1) || path
  const version = stream?.version ?? probed
  const sidecar = notes.kind === "read" ? notes.sidecar : null
  const current = hashed && hashed.version === version ? hashed.sha256 : null
  const stale = sidecar !== null && current !== null && sidecar.source.sha256 !== current
  const editable = (notes.kind === "none" || (notes.kind === "read" && !notes.readOnly)) && ready && failure === null
  const message =
    failure ??
    (notes.kind === "failed"
      ? notes.error
      : notes.kind === "unreadable"
        ? unreadablePlaybackNotes(media)
        : notes.kind === "read" && notes.readOnly
          ? NEWER_NOTES
          : stale
            ? playbackChanged(media)
            : null)

  const left = () => (changed ? changed() : setProbes((count) => count + 1))
  const failed = (error: unknown) => (changedSince(error) ? left() : setFailure(errorMessage(error)))
  const report = (error: unknown) => (changedSince(error) ? left() : toast.error(errorMessage(error)))

  const hashOf = (at: string) => {
    let sha256 = hashes.current.get(at)
    if (!sha256) {
      sha256 = client.hash(path, at).then((reply) => reply.sha256)
      hashes.current.set(at, sha256)
      sha256.catch(() => hashes.current.delete(at))
    }
    return sha256
  }

  useEffect(() => {
    if (stream) return
    let live = true
    client.probe(path).then(
      (probe) => live && setProbed(probe.version),
      (error: unknown) => live && setFailure(errorMessage(error))
    )
    return () => {
      live = false
    }
  }, [client, path, stream, probes])
  useEffect(() => {
    if (!version || notes.kind !== "read") return
    let live = true
    hashOf(version).then(
      (sha256) => live && setHashed({ version, sha256 }),
      (error: unknown) => live && failed(error)
    )
    return () => {
      live = false
    }
  }, [version, notes.kind])
  useEffect(() => {
    if (!player) return
    const update = () => setReady(player.readyState >= HAVE_METADATA && (!(player instanceof HTMLVideoElement) || player.videoWidth > 0))
    update()
    for (const event of PLAYER_EVENTS) player.addEventListener(event, update)
    return () => {
      stopPlaying.current?.()
      for (const event of PLAYER_EVENTS) player.removeEventListener(event, update)
    }
  }, [player])

  /** Adds a note on `stretch` of the version shown, carrying `marks` drawn on the frame where it
   * starts, and answers whether the notes file took it. */
  const addNote = (stretch: Stretch, marks: Mark[] = []): Promise<boolean> => {
    if (!player || !version) return Promise.resolve(false)
    const turn = adding.current.then(async () => {
      const sha256 = await hashOf(version)
      const base = await settled()
      if (base.kind !== "none" && (base.kind !== "read" || base.readOnly)) return false
      const kept = base.kind === "read" ? base.sidecar : null
      const refusal = noteRefusal(kept, marks)
      if (refusal) throw new Error(refusal)
      const { duration } = player
      const source =
        player instanceof HTMLVideoElement
          ? { name, sha256, media: "video" as const, duration, width: player.videoWidth, height: player.videoHeight }
          : { name, sha256, media: "audio" as const, duration }
      try {
        await save(base, withTimedNote(kept, source, stretch, new Date().toISOString(), marks))
      } catch (error) {
        if (!isConflict(error)) throw error
        toast.error(NOTES_NOT_SAVED)
        return false
      }
      return true
    })
    adding.current = turn.then(
      () => {},
      () => {}
    )
    return turn.catch((error: unknown) => {
      report(error)
      return false
    })
  }

  const setStart = () => {
    if (player) setMarking((now) => ({ ...now, start: player.currentTime }))
  }
  const setEnd = () => {
    if (player) setMarking((now) => ({ ...now, end: player.currentTime }))
  }
  const add = () => {
    if (!player) return
    void addNote(markedStretch(marking, player.currentTime)).then((added) => {
      if (added) setMarking({})
    })
  }

  const markFrame = async () => {
    if (!(player instanceof HTMLVideoElement)) return
    player.pause()
    const written = await settled()
    const kept = written.kind === "read" ? written.sidecar : null
    const refusal = noteRefusal(kept, [])
    if (refusal) throw new Error(refusal)
    const stretch = markedStretch(marking, player.currentTime)
    const { canvas } = await frameAt(player, stretch.start)
    setEditing({ picture: await canvasPicture(canvas, Number.POSITIVE_INFINITY), stretch, limit: marksLeft(kept?.notes ?? []) })
  }

  const saveFrame = async ({ stretch }: Editing, marks: Mark[]) => {
    if (!(await addNote(stretch, marks))) return
    setEditing(null)
    setMarking({})
  }

  const attach = async (): Promise<Made | null> => {
    const written = await settled()
    if (written.kind !== "read" || !version) return null
    const kept = written.sidecar
    const matches = kept.source.sha256 === (await hashOf(version))
    // Frames of another version would show the marks where they no longer belong.
    const frames = matches && player?.currentSrc ? await markedFrames(player.currentSrc, kept.notes, name) : []
    return { attachments: [...frames, { ...textAttachment(describeSidecar(kept, matches ? "matches" : "changed")), name: notesName(name) }] }
  }
  const prepare = () =>
    attach().catch((error: unknown) => {
      if (!changedSince(error)) throw error
      left()
      return null
    })

  const run = (action: () => Promise<unknown>) => () => {
    action().catch(report)
  }

  const keys = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!editable || event.ctrlKey || event.metaKey || event.altKey || event.repeat || keyContext(event.target, true).typing) return
    switch (event.key.toLowerCase()) {
      case START_KEY:
        setStart()
        break
      case END_KEY:
        setEnd()
        break
      case ADD_KEY:
        add()
        break
      default:
        return
    }
    event.preventDefault()
  }

  const go: NoteAction<NoteTarget> = {
    label: PLAY_NOTE,
    run: ({ target }) => {
      if (!player || (target.type !== "audio" && target.type !== "video")) return
      stopPlaying.current?.()
      stopPlaying.current = playStretch(player, target)
    }
  }

  const shortcut = (key: string, label: string) => ({ "aria-keyshortcuts": key.toUpperCase(), title: `${label} (${key.toUpperCase()})` })
  const viewed = version && item.source.type === "file" ? { ...item, source: { ...item.source, version } } : null
  return (
    <>
      <div className="flex min-h-0 flex-1 flex-col outline-none" tabIndex={-1} onKeyDown={keys}>
        {message && (
          <p role="status" className="shrink-0 border-b px-3 py-2 text-xs text-muted-foreground">
            {message}
          </p>
        )}
        {viewed ? (
          <Suspense fallback={LOADING}>
            <PlaybackPreview
              item={viewed}
              changed={left}
              preload="metadata"
              onPlayer={setPlayer}
              overlay={player instanceof HTMLVideoElement && <FrameMarks player={player} notes={sidecar?.notes ?? []} active={active} />}
              actions={
                <>
                  <button className="media-action" disabled={!editable} onClick={setStart} {...shortcut(START_KEY, SET_START)}>
                    <FlagTriangleRightIcon className="size-4" />
                    {SET_START}
                  </button>
                  <button className="media-action" disabled={!editable} onClick={setEnd} {...shortcut(END_KEY, SET_END)}>
                    <FlagTriangleLeftIcon className="size-4" />
                    {SET_END}
                  </button>
                  <button className="media-action" disabled={!editable} onClick={add} {...shortcut(ADD_KEY, ADD_NOTE)}>
                    <StickyNoteIcon className="size-4" />
                    {ADD_NOTE}
                  </button>
                  {media === "video" && (
                    <button className="media-action" disabled={!editable} onClick={run(markFrame)}>
                      <PencilIcon className="size-4" />
                      {MARK_FRAME}
                    </button>
                  )}
                  <SendToSession media sendTo={sendTo} build={prepare} disabled={!sidecar?.notes.length} />
                  <p aria-live="polite" className="order-last basis-full text-center text-xs text-muted-foreground">
                    {markingPhrase(marking)}
                  </p>
                </>
              }
            />
          </Suspense>
        ) : (
          !failure && LOADING
        )}
        {notes.kind === "read" && (
          <NotesList
            notes={notes.sidecar.notes}
            summarize={targetPhrase}
            readOnly={notes.readOnly}
            save={(id, text) => change((kept) => withNoteText(kept, id, text))}
            remove={(id) => change((kept) => withoutNote(kept, id))}
            onActive={setActive}
            go={go}
          />
        )}
      </div>
      {editing && (
        <Suspense fallback={null}>
          <Editor
            title={frameTitle(name, editing.stretch)}
            image={editing.picture}
            initial={[]}
            limit={editing.limit}
            confirmLabel={SAVE_NOTES}
            onConfirm={(marks) => void saveFrame(editing, marks)}
            onCancel={() => setEditing(null)}
          />
        </Suspense>
      )}
    </>
  )
}

/** The marks of the notes on the frame `player` shows, drawn over its picture where the player
 * shows it. While a note is `active`, the marks of the others show faintly. */
function FrameMarks({ player, notes, active }: { player: HTMLVideoElement; notes: Note[]; active: string | null }) {
  const canvas = useRef<HTMLCanvasElement>(null)
  useEffect(() => {
    const target = canvas.current
    if (!target) return
    const draw = () => {
      const ratio = devicePixelRatio || 1
      const box = { width: target.clientWidth, height: target.clientHeight }
      target.width = Math.round(box.width * ratio)
      target.height = Math.round(box.height * ratio)
      const shown = markedAt(notes, player.currentTime)
      const context = target.getContext("2d")
      const frame = { width: player.videoWidth, height: player.videoHeight }
      if (!context || !shown.length || !frame.width) return
      const picture = contained(box, frame)
      const scale = (picture.width / frame.width) * ratio
      context.setTransform(scale, 0, 0, scale, picture.x * ratio, picture.y * ratio)
      const owners = shown.flatMap((note) => note.marks.map(() => note.id))
      const faded = active === null ? [] : owners.flatMap((owner, index) => (owner === active ? [] : [index]))
      drawMarks(context, shown.flatMap((note) => note.marks), frame, faded)
    }
    draw()
    for (const event of MARK_EVENTS) player.addEventListener(event, draw)
    const observer = new ResizeObserver(draw)
    observer.observe(target)
    return () => {
      for (const event of MARK_EVENTS) player.removeEventListener(event, draw)
      observer.disconnect()
    }
  }, [player, notes, active])
  return <canvas ref={canvas} className="pointer-events-none absolute inset-0 size-full" data-testid="frame-marks" aria-hidden />
}

/** Plays `player` from `start` and pauses it at `end`, or shows the instant `start` when the two
 * meet. Each frame shown is checked against `end`, since `timeupdate` comes only a few times a
 * second and would run past it. Pausing, or seeking outside the stretch, hands the player back.
 * Answers a function that stops watching. */
function playStretch(player: HTMLMediaElement, { start, end }: Stretch): () => void {
  player.currentTime = start
  if (end <= start) {
    player.pause()
    return () => {}
  }
  const video = player instanceof HTMLVideoElement && "requestVideoFrameCallback" in player ? player : null
  let handle = 0
  const stop = () => {
    if (video) video.cancelVideoFrameCallback(handle)
    else cancelAnimationFrame(handle)
    player.removeEventListener("pause", stop)
    player.removeEventListener("seeking", moved)
    player.removeEventListener("timeupdate", check)
  }
  const reached = (time: number) => {
    if (time < end) return false
    stop()
    player.pause()
    player.currentTime = end
    return true
  }
  const check = () => void reached(player.currentTime)
  const moved = () => {
    if (player.currentTime < start || player.currentTime > end) stop()
  }
  const watch = () => {
    handle = video
      ? video.requestVideoFrameCallback((_now, frame) => void (reached(frame.mediaTime) || watch()))
      : requestAnimationFrame(() => void (reached(player.currentTime) || watch()))
  }
  player.addEventListener("pause", stop)
  player.addEventListener("seeking", moved)
  player.addEventListener("timeupdate", check)
  watch()
  player.play().catch(stop)
  return stop
}

/** Waits until `listen` calls back, and fails once `player` reports an error or `FRAME_WAIT_MS`
 * pass. `listen` returns what stops listening. */
function heard(player: HTMLMediaElement, listen: (done: () => void) => () => void): Promise<void> {
  return new Promise((resolve, reject) => {
    const settle = (error?: Error) => {
      clearTimeout(timer)
      unlisten()
      player.removeEventListener("error", fail)
      if (error) reject(error)
      else resolve()
    }
    const fail = () => settle(new Error(FRAME_FAILED))
    const timer = setTimeout(fail, FRAME_WAIT_MS)
    player.addEventListener("error", fail)
    const unlisten = listen(() => settle())
  })
}

const fires = (player: HTMLMediaElement, name: string) => (done: () => void) => {
  player.addEventListener(name, done)
  return () => player.removeEventListener(name, done)
}

const showsFrame = (video: HTMLVideoElement) => (done: () => void) => {
  const handle = video.requestVideoFrameCallback(done)
  return () => video.cancelVideoFrameCallback(handle)
}

/** The frame `video` shows at `time`, in the video's own pixels, without the bars a player draws
 * around it. A player can finish seeking before the frame it found reaches the screen, and a frame
 * drawn then comes out blank, so a player that reports its frames is waited on for one too. */
async function frameAt(video: HTMLVideoElement, time: number) {
  if (video.error) throw new Error(FRAME_FAILED)
  if (video.readyState < HAVE_METADATA) await heard(video, fires(video, "loadedmetadata"))
  if (video.readyState < HAVE_CURRENT_DATA || video.currentTime !== time) {
    const shown = Promise.all([heard(video, fires(video, "seeked")), ...("requestVideoFrameCallback" in video ? [heard(video, showsFrame(video))] : [])])
    video.currentTime = time
    await shown
  }
  const canvas = document.createElement("canvas")
  canvas.width = video.videoWidth
  canvas.height = video.videoHeight
  const context = canvas.getContext("2d")
  if (!context || !canvas.width || !canvas.height) throw new Error(FRAME_FAILED)
  context.drawImage(video, 0, 0, canvas.width, canvas.height)
  return { canvas, context }
}

/** The frames where the first marked notes of `notes` start, with each note's marks drawn in, read
 * from the video at `url` by a player of their own. A frame that cannot be read is left out. */
async function markedFrames(url: string, notes: Note[], name: string): Promise<ImageAttachment[]> {
  const marked = notes
    .flatMap((note, index) => (note.target.type === "video" && note.marks.length ? [{ start: note.target.start, marks: note.marks, number: index + 1 }] : []))
    .slice(0, MAX_ATTACHED_FRAMES)
  if (!marked.length) return []
  const video = document.createElement("video")
  video.muted = true
  video.preload = "auto"
  video.src = url
  const frames: ImageAttachment[] = []
  try {
    for (const { start, marks, number } of marked) {
      const picture = await frameAt(video, start)
        .then(({ canvas, context }) => {
          drawMarks(context, marks, canvas)
          return canvasPicture(canvas, MAX_IMAGE_BYTES)
        })
        .catch(() => null)
      if (picture)
        frames.push({ id: randomId(), kind: "image", name: `${frameName(name, number)}${WITH_MARKS}`, size: picture.size, mimeType: picture.mimeType, data: picture.data })
    }
  } finally {
    video.removeAttribute("src")
    video.load()
  }
  return frames
}
