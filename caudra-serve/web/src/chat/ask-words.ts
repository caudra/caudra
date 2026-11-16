export const LATER = "Later"
export const NEXT = "Next"
export const DISMISS = "Dismiss"
export const SKIP = "Skip"
export const PUT_ASIDE = "Put aside"
export const ADD_NOTE = "Add note"
export const EDIT_NOTE = "Edit note"
export const HIDE_NOTE = "Hide note"
export const STOP_AGENT = "Stop agent"
export const NOTE_LABEL = "Note for the agent"
export const NOTE_PLACEHOLDER = "Sent with your answer or dismissal"
export const DEFERRED_QUESTION = "Deferred question"
export const SHOW_ASIDE = "Show"

export const LATER_HINT = "later"
export const NEXT_HINT = "next"
export const DISMISS_HINT = "dismiss"
export const PUT_ASIDE_HINT = "put aside"
export const NOTE_HINT = "note"
export const STOP_HINT = "stop"

export const TIP_LATER = "Let the agent carry on now and answer this later"
export const TIP_NEXT = "Show the next question waiting for an answer"
export const TIP_PUT_ASIDE = "Hide the question and keep what you picked for later"
export const TIP_DISMISS = "Close the question without answering. The agent carries on"
export const TIP_NOTE = "Write a note the agent gets with your answer or dismissal"
export const TIP_STOP = "Stop the agent that asked. Your note goes to the message box"
export const TIP_SKIP = "Answer nothing. The agent carries on"

export function asideText(count: number): string {
  return count === 1 ? "1 question put aside" : `${count} questions put aside`
}
