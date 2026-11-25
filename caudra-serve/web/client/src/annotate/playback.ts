import { MAX_MARKS, type Box, type Mark, type Size } from "./marks"
import { targetPhrase, type Note, type Sidecar, type Stretch } from "./sidecar"

/** What the button that plays the stretch a note points at says. */
export const PLAY_NOTE = "Play"
export const SET_START = "Set start"
export const SET_END = "Set end"
export const ADD_NOTE = "Add note"
export const MARK_FRAME = "Mark frame"
export const NOTES_FULL = `A file takes at most ${MAX_MARKS} notes. Delete one first.`
export const MARKS_FULL = `The notes on a file take at most ${MAX_MARKS} marks in all. Delete a marked note first.`
/** How far outside a note's stretch a video's time may lie and still show the note's marks: half
 * the tenth of a second the notes list rounds times to. */
const SHOWN_WITHIN_SECONDS = 0.05

export type Playback = "audio" | "video"
/** Where the stretch of the next note starts and ends, as far as either is set yet. */
export type Marking = { start?: number; end?: number }

export function playbackChanged(media: Playback): string {
  return `The ${media} changed after these notes were made. Check that they still line up.`
}

export function unreadablePlaybackNotes(media: Playback): string {
  return `Caudra cannot read the notes file beside this ${media}, so it leaves it unchanged.`
}

/** The stretch of a note made from `marking`: from the earlier of its start and end to the later,
 * the instant either names while it alone is set, or the instant `now` while neither is. */
export function markedStretch({ start, end }: Marking, now: number): Stretch {
  const [first, second] = [start ?? end ?? now, end ?? start ?? now]
  return { start: Math.min(first, second), end: Math.max(first, second) }
}

/** Why `sidecar` has no room for one more note carrying `marks`, or null while it has. */
export function noteRefusal(sidecar: Sidecar | null, marks: Mark[]): string | null {
  const notes = sidecar?.notes ?? []
  if (notes.length >= MAX_MARKS) return NOTES_FULL
  return notes.reduce((count, note) => count + note.marks.length, marks.length) > MAX_MARKS ? MARKS_FULL : null
}

/** What the tab says of the stretch the next note will point at, once its start or end is set. */
export function markingPhrase(marking: Marking): string | null {
  const known = marking.start ?? marking.end
  return known === undefined ? null : `New note at ${targetPhrase({ type: "audio", ...markedStretch(marking, known) })}`
}

/** What the editor drawing on the frame at the start of `stretch` of the video `name` says. */
export function frameTitle(name: string, stretch: Stretch): string {
  return `${name} at ${targetPhrase({ type: "video", ...stretch })}`
}

/** What the chat calls the frame that note `number` of the video `name` marks. */
export function frameName(name: string, number: number): string {
  return `${name}, note ${number}`
}

/** Where a frame of size `frame` shows in a player of size `box`, scaled to fit whole and centered
 * as a video's picture is. The bars beside or above it are the player's, not the frame's. */
export function contained(box: Size, frame: Size): Box {
  if (!frame.width || !frame.height) return { x: 0, y: 0, width: 0, height: 0 }
  const scale = Math.min(box.width / frame.width, box.height / frame.height)
  const [width, height] = [frame.width * scale, frame.height * scale]
  return { x: (box.width - width) / 2, y: (box.height - height) / 2, width, height }
}

/** The notes of `notes` whose marks show over a video at `time`: notes on the video's frames whose
 * stretch holds the time, give or take `SHOWN_WITHIN_SECONDS`. */
export function markedAt(notes: Note[], time: number): Note[] {
  return notes.filter(
    ({ target, marks }) =>
      target.type === "video" && marks.length > 0 && time >= target.start - SHOWN_WITHIN_SECONDS && time <= target.end + SHOWN_WITHIN_SECONDS
  )
}
