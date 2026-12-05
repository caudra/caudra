import type { InkColor } from "./present/ink"

const BYTES_PER_KIB = 1024

export const LOADING_DRAWING = "Loading drawing…"
export const EMPTY_DRAWING = "This drawing is empty."
export const STORED_VERSION = "a stored version"
export const RETRY = "Retry"
export const BUSY = "Too many drawings are waiting to be drawn."
export const RESTORE_CUTS = "this Excalidraw version would leave out"
export const NO_EXPORT = "this Excalidraw version could not draw it"
export const NO_FRAME = "its frame is gone"
export const PAINT_FAILED = "this Excalidraw version failed to draw some of its elements"
export const UNPRICED_SCALE = "this Excalidraw version would draw it larger than this build estimated"
export const LOADING_EDITOR = "Loading editor…"
export const ADD_TO_CHAT = "Add to chat"
export const ADD_SELECTION = "Add selection to chat"
export const PRESENT = "Present"
export const ADD_SLIDE = "Add slide to chat"
export const SLIDES = "Slides"
export const LEAVE_PRESENTING = "Leave"
export const LEAVE_UNSAVED_NOTES = "Leave without saving your notes?"
export const UNSAVED_NOTES_DETAIL = "You edited notes and did not save them. Leaving Present drops those edits."
export const PREVIOUS = "Previous"
export const NEXT = "Next"
export const PRESENTING = "Presenting"
export const OVERVIEW = "Overview"
export const GO_TO_SLIDE = "Go to slide"
export const GO_TO_HINT = "Number or title"
export const NO_MATCHING_SLIDE = "No slide matches."
export const PRESENT_KEYS_TITLE = "Keys"
export const FULL_SCREEN = "Full screen"
export const LEAVE_FULL_SCREEN = "Leave full screen"
export const CLOSE = "Close"
export const PRESENTER = "Presenter"
export const OPEN_AUDIENCE = "Open audience window"
export const AUDIENCE_BLOCKED = "The browser blocked the audience window."
export const AUDIENCE_PLACED = "Press F in the audience window to fill its screen."
export const RIVAL_PRESENTER = "Another window is presenting this talk. Close one, as the audience follows only one."
export const TALK_ENDED = "The talk has ended."
export const UP_NEXT = "Up next"
export const END_OF_DECK = "End of deck"
export const NOTES = "Notes"
export const NO_NOTES = "This slide has no notes."
export const EDIT_NOTES = "Edit"
export const SAVE_NOTES = "Save"
export const SAVING_NOTES = "Saving…"
export const CANCEL_NOTES = "Cancel"
export const LARGER_NOTES = "Larger notes"
export const SMALLER_NOTES = "Smaller notes"
export const NOTES_NOT_SAVED = "Could not save the notes"
export const NOTES_MOVED = "These notes changed since you started editing them."
export const USE_THEIR_NOTES = "Use theirs"
export const SAVE_MY_NOTES = "Save mine"
export const NOTES_TOO_LONG_TO_SHOW = "These notes are too long to show in full."
export const FRAME_GONE = "The slide's frame is no longer in the drawing."
export const CUSTOM_DATA_NOT_FIELDS = "the frame's customData is not an object, so it has no place for notes"
export const SLIDE_DATA_NOT_FIELDS = "the frame's customData.slide is not an object, so it has no place for notes"
export const START_TIMER = "Start timer"
export const PAUSE_TIMER = "Pause timer"
export const RESET_TIMER = "Reset timer"
export const COUNTDOWN_MINUTES = "Minutes"
export const STEP_SCRUBBER = "Step"
export const WALL_CLOCK = "Time of day"
export const PACE = { on: "On pace", behind: "Behind pace", late: "Over time" } as const
export const DRAW = "Draw"
export const INK_TOOLBAR = "Ink"
export const INK_TOOL_NAMES = { pen: "Pen", highlighter: "Highlighter", eraser: "Eraser" } as const
export const UNDO_INK = "Undo"
export const REDO_INK = "Redo"
export const CLEAR_INK = "Clear slide"
export const STYLUS_DRAWS = "Stylus draws"
export const STYLUS_DRAWS_HINT = "A stylus draws even when Draw is off."
export const KEEP_INK = "Keep on slide"
export const KEEPING_INK = "Keeping…"
export const INK_NOT_KEPT = "Could not keep the ink"
export const TALK_INK_FULL = "This talk holds all the ink it can. Clear a slide to draw more."

const INK_COLOR_NAMES = { red: "Red", blue: "Blue", green: "Green", yellow: "Yellow" } as const
const INK_NAMES = { light: "Black", dark: "White" } as const

/** Why Present leaves a drawing file as it is: `reason`, what the file is now. */
export function notChanged(reason: string): string {
  return `The drawing was left as it is because ${reason}.`
}

/** Why Present leaves a drawing file as it is: once changed, `reason`, so it would no longer open here. */
export function changeRefused(reason: string): string {
  return `The drawing was left as it is. With this change, ${reason}, so it would no longer open here.`
}

/** Why a stroke is not drawn: the slide holds `strokes` already. */
export function inkFull(strokes: number): string {
  return `A slide holds at most ${strokes} strokes. Erase some to draw more.`
}

/** The name of the ink colour `color` on a slide of `theme`. */
export function inkColorName(color: InkColor, theme: keyof typeof INK_NAMES): string {
  return color === "ink" ? INK_NAMES[theme] : INK_COLOR_NAMES[color]
}

/** Why the notes do not save: they hold more than `bytes`. */
export function notesTooLong(bytes: number): string {
  return `Notes hold at most ${bytes / BYTES_PER_KIB} KiB.`
}

/** The chip that starts the notes of step `step`. */
export function stepMarker(step: number): string {
  return `Step ${step}`
}

/** What the presenter sees while the audience's screen is blank. */
export function audienceBlank(blank: "black" | "white"): string {
  return `The audience sees a ${blank} screen. Press any key to show the slide.`
}
/** Present's keys and what each does, as its key help lists them. */
export const PRESENT_KEYS: readonly (readonly [keys: readonly string[], action: string])[] = [
  [["→", "Space", "Page Down"], "Next step"],
  [["←", "Shift Space", "Page Up"], "Previous step"],
  [["↓", "Shift →"], "Next slide"],
  [["↑", "Shift ←"], "Previous slide"],
  [["Home", "End"], "First or last slide"],
  [["Number", "Enter"], "Go to that slide"],
  [["G"], "Find a slide by number or title"],
  [["O"], "Overview of every slide"],
  [["F"], "Full screen"],
  [["B", "."], "Black screen"],
  [["W"], "White screen"],
  [["P"], "Presenter view, with the slides in a window for the audience"],
  [["D"], "Draw on the slide"],
  [["E"], "Eraser"],
  [["Z"], "Undo ink"],
  [["Shift Z"], "Redo ink"],
  [["Ctrl Z", "Ctrl Y"], "Undo or redo ink while drawing"],
  [["C"], "Clear the slide's ink"],
  [["?"], "This list"],
  [["Esc"], "Close what is open, stop drawing, then leave"],
]
export const PRESENT_GESTURES = "Swipe sideways to step back or on, and up or down to change slides. Tap near the left or right edge to step. Hold to point the laser. A stylus draws."
export const NO_SESSION = "Open a session to add this to chat."
export const NOTHING_SELECTED = "The selected elements are no longer in the drawing."
export const IMAGE_REFUSED = "Only PNG, JPEG, GIF, and WebP images go into a drawing."
export const DROP_REFUSED = "You can drop only image files into a drawing."
export const MERGE_REFUSED = "With the agent's changes, your edits would make a drawing you could no longer edit here, so the editor opened the agent's version."
export const DROP_WHILE_AGENT_EDITS = "The agent is editing this drawing. Drop the image again once it finishes."
export const EMBED_REFUSED = "You cannot paste web embeds or AI frames into a drawing."
export const WEB_IMAGE_REFUSED = "The pasted content has images that would load from the web. Copy the image itself instead."
export const PASTE_REFUSED = "The editor could not read what you pasted, so it left it out."
export const UNFILED_IMAGE = "The pasted images came without their image files."
export const IMAGE_TOO_HEAVY = "The editor left out this image. With it, the drawing would be too heavy to show, and you could no longer edit it here."
export const IMAGE_UNREADABLE = "The editor left out this image. This browser or Excalidraw could not read it, so the drawing would no longer show whole, and you could no longer edit it here."
export const EXPORT = "Export"
export const EXPORTING = "Exporting…"
export const EXPORT_PDF = "PDF"
export const EXPORT_PDF_STEPS = "PDF with steps"
export const EXPORT_HANDOUT = "Handout with notes"
export const EXPORT_PNGS = "Slides as PNG (zip)"
export const EXPORT_SLIDE_PNG = "This slide as PNG"
export const NOT_EXPORTED = "Export failed"
export const NOT_A_DRAWING = "The file is not an Excalidraw drawing."
export const UNREADABLE_SLIDE = "Could not draw slide"
/** Why a print of a drawing whose frames Present shows none of stops, as `NO_PAGES` in caudra-browser's `deck_export.rs` says it. */
export const NO_SLIDES = "The drawing has no slides to export."
/** What ends a slide's notes that a handout cut to fit its page. */
export const NOTES_CUT = " … (cut to fit the page)"
export const PRINT_DIALOG = "The browser's print dialog opened. Choose Save as PDF there."

/** Why a print names a slide Present does not show. */
export function noSuchSlide(number: number, count: number): string {
  return `There is no slide ${number}: Present shows ${count === 1 ? "1 slide" : `${count} slides`}.`
}

/** Why a print stops at `pages` pages. */
export function tooManyPages(pages: number): string {
  return `A print holds at most ${pages} pages. Pick fewer slides, or leave out the steps.`
}

/** Why the editor must not write a drawing back, from the reasons `openDrawing` gives. */
export function readOnlyText(reasons: readonly string[]): string {
  return `Read-only: ${reasons.join("; ")}`
}

/** Why a viewer shows a drawing's file as text, from the reason `openDrawing` refused it for. */
export function shownAsText(reason: string): string {
  return `Shown as text because ${reason}.`
}

/** Why a card or an attachment has no picture of a drawing, from the reason it was refused for. */
export function notDrawn(reason: string): string {
  return `Not drawn because ${reason}.`
}

/** What an attached picture of a drawing tells the model and the user it shows as empty boxes. */
export function pictureNote(omitted: readonly string[]): string {
  return `In this picture of the drawing, ${omitted.join("; ")}.`
}

/** What a picture of the selected elements of the drawing `title` and its block are named in the chat. */
export function selectionName(title: string): string {
  return `Selection of ${title}`
}

/** Where a slide sits in the deck, as "3 / 12". */
export function slidePosition(at: number, count: number): string {
  return `${at + 1} / ${count}`
}

/** How many of a slide's steps Present shows, as "Step 2/4". */
export function stepPosition(step: number, steps: number): string {
  return `Step ${step}/${steps}`
}

/** The slide number typed so far, which Enter goes to. */
export function typedSlide(typed: string): string {
  return `Go to ${typed}`
}

/** What a slide is called: its frame's name, or its place in the deck when the frame has none. */
export function slideTitle(name: string | null, at: number): string {
  return name?.trim() || `Slide ${at + 1}`
}

/** The name a slide's picture takes in the chat. */
export function slideName(title: string, slide: string): string {
  return `${slide} of ${title}`
}

/** Why the editor refuses a pasted image over `bytes`. */
export function imageTooLarge(bytes: number): string {
  return `Pasted images over ${bytes / 1024 / 1024} MiB do not go into a drawing.`
}

/** Why the editor refuses a paste whose images hold over `bytes` together. */
export function pasteTooLarge(bytes: number): string {
  return `Pasted images over ${bytes / 1024 / 1024} MiB together do not go into a drawing.`
}
