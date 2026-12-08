/** What the workbook viewer says, apart from the viewer so the browser specs read it without
 * loading IronCalc. */
export const LOADING_WORKBOOK = "Loading workbook…"
export const READ_ONLY = "Read-only"
export const READ_ONLY_COPY = "Read-only copy"
/** What the view says, before the reason, of a formula it kept from the engine. */
export const FORMULA_REFUSED = "The viewer did not enter this formula because"
export const COPY_FORMULA = "Copy formula"
export const DISMISS = "Dismiss"
export const STORED_VERSION = "Read-only: a stored version"
export const ON_A_PHONE = "Read-only on a phone"
export const SHOWN_WITHOUT = "Shown without"
export const WOULD_LOSE = "Read-only, since a save would lose them"
/** What the view says, before the server's reason, of a workbook whose save the server refuses. */
export const SAVE_REFUSED = "No edit saves while"
export const AGENT_EDITING = "Agent is editing"
export const STOP = "Stop"
export const STOPPED = "Engine stopped"
export const STOPPED_DESCRIPTION = "The browser's spreadsheet engine stopped on this workbook, so this view can no longer show it."
export const STOPPED_LOST = "Edits the view had not saved are lost."
export const STOPPED_RELOAD = "Reload to open the file again on a new engine."
export const NOT_OPENED = "Not opened"
export const STOPPED_BEFORE = "This version of the workbook stopped the browser's spreadsheet engine when it was last opened, so the view did not open it again."
export const OPEN_ANYWAY = "Open anyway"
export const UNNOTED = "The browser didn't let this page write to its storage, so if this workbook crashes the tab, the next visit opens it again instead of showing Open anyway."
export const STOPPED_PAGE = "Every workbook on the page shares the engine that stopped. Reload the page to open them again."
export const SAVED = "Saved"
export const UNSAVED = "Unsaved edits"
export const SAVING = "Saving…"
export const NOT_SAVED = "Not saved"
export const CHANGED_ON_DISK = "The file changed on disk, so your edits here are not saved."
export const SAVE_AS_COPY = "Save as copy"
export const SAVE_COPY = "Save copy"
export const COPY_DESCRIPTION = "Your edits go to a new file beside this one. This view then shows the file on disk."
export const RELOAD = "Reload"
export const RELOAD_TITLE = "Reload from disk?"
export const RELOAD_DESCRIPTION = "Your unsaved edits will be replaced by the file on disk."
export const KEPT_HINT = "Open the file to save them as a copy or discard them. Reloading the page loses them."
export const KEPT_CHANGED = "The file changed on disk, so your edits in a closed view of it are not saved."
export const KEPT_NOT_SAVED = "Your edits in a closed view of this file are not saved"
export const KEPT_COPY_DESCRIPTION = "The edits from the closed view go to a new file beside this one. This file stays as it is."
export const DISCARD = "Discard"
export const DISCARD_TITLE = "Discard the edits from the closed view?"
export const DISCARD_DESCRIPTION = "Caudra drops them and leaves the file as it is."
export const RETRY = "Retry"
export const OPEN = "Open"
export const NOT_ATTACHED = "Not attached"
/** What adding a workbook's notes to a session adds. */
export const NOTES = "notes"
export const CHANGES = "Changes"
export const EMPTY_CELL = "empty"
export const VALUE = "Value"
export const NO_NET_CHANGE = "The turn left every cell as it found it."
export const REVERT_CHANGES = "Revert these changes"
export const REVERT_TITLE = "Revert these changes?"
export const REVERT_DESCRIPTION = "The file goes back to the version this turn started from."
export const REVERT = "Revert"
export const REVERT_REFUSED = "The file changed after this turn, so Caudra did not revert it."
/** Why a view offers no revert of a turn's changes, by what stops it. */
export const REVERT_BLOCKS = {
  phone: ON_A_PHONE,
  created: "This turn made the file, so it has no earlier version to go back to.",
  gap: "Something else changed the file between this turn's writes.",
  large: "The version this turn started from is over the 8 MiB a revert can write.",
  agent: AGENT_EDITING,
  unsaved: "Your edits here are not saved yet.",
  reverted: "The file is back to the version this turn started from.",
  changed: "The file changed after this turn.",
} as const
export const ADD_NOTE = "Add note"
export const ADD_NOTE_TITLE = "Add a note on the selected cells"
export const SELECT = "Select"
export const NOTES_STALE = "The workbook changed after these notes were made."
export const UNREADABLE_NOTES = "Caudra cannot read the notes file beside this workbook, so it leaves it unchanged."

/** The line that counts the changed cells a list leaves out. */
export function moreCells(count: number): string {
  return `and ${count} more ${count === 1 ? "cell" : "cells"}`
}

/** The line about the cells of one sheet whose formatting alone changed. */
export function formatLine(count: number, range: string): string {
  return `Formatting of ${count} ${count === 1 ? "cell" : "cells"} in ${range}`
}

/** The name of the cells `range` of the workbook `name` attached to the chat. */
export function cellsName(name: string, range: string): string {
  return `${name} ${range}`
}

/** What the page says when a view of the workbook `name` closes with edits the file did not take. */
export function editsKept(name: string): string {
  return `Your edits to ${name} are not saved`
}
