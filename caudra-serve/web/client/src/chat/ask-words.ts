export const LATER = "Later"
export const NEXT = "Next"
export const DISMISS = "Dismiss"
export const SKIP = "Skip"
export const PUT_ASIDE = "Put aside"
export const ADD_NOTE = "Add note"
export const EDIT_NOTE = "Edit note"
export const HIDE_NOTE = "Hide note"
export const STOP_AGENT = "Stop agent"
export const ASK_ABOUT = "Ask about this"
export const MORE_ASK_ACTIONS = "More actions"
export const NOTE_LABEL = "Note for the agent"
export const NOTE_PLACEHOLDER = "Sent with your answer or dismissal"
export const DEFERRED_QUESTION = "Deferred question"
export const SHOW_ASIDE = "Show"
export const SEND_ANYWAY = "Send anyway"
export const SEND = "Send"
export const BACK = "Back"
export const ANSWERED_MARK = "Answered"
export const UNANSWERED_MARK = "Not answered"
export const NO_ANSWER = "(no answer)"
export const REVIEW_LABEL = "What the agent gets"
export const SUBMIT = "Answer"
export const DECLINE = "Decline"
export const SAVE = "Save"
export const DONE = "Done"
export const OPEN = "Open"
export const OTHER = "Other"
export const KEEP_EVERYWHERE = "Keep it for all sessions"
/** {@link KEEP_EVERYWHERE} once there are spaces, each of which keeps its own secrets. */
export const keepInSpace = (space: string) => `Remember for all sessions in ${space}`
export const KEEP_ON_HUB = "Keep it on the hub"
export const KEEP_ON_HUB_DETAIL = "The hub lends it to this node, which holds it in memory only."
export const replaceOnHub = (label: string) => `Replace ${label} on the hub`
export const HUB_LABEL = "Label on the hub"
export const SAVING = "Saving…"
/** Says that a replaced entry's new value reaches other nodes too. */
export const otherHolders = (count: number) =>
  count === 1 ? "1 other node holds this entry and gets the new value too." : `${count} other nodes hold this entry and get the new value too.`
/** Says that keeping the secret moves the node off the variable or config entry of its name it holds. */
export const switchesFrom = (label: string) => `This node holds ${label} for this name. The hub keeps the secret in a new entry and switches the node to it.`
/** Why the hub kept nothing: the node did not take the new entry. */
export const notKept = (why: string) => `The hub kept nothing, as this node did not take the secret: ${why}`
export const HOLDERS_CHANGED = "The nodes that hold this entry changed, so the hub kept nothing. Check the choice again and save."
export const HUB_GONE = "The hub can no longer keep this secret for this node. Untick it to save the secret on the node."
export const LABEL_SEPARATOR = ", "

export const LATER_HINT = "later"
export const NEXT_HINT = "next"
export const DISMISS_HINT = "dismiss"
export const PUT_ASIDE_HINT = "put aside"
export const NOTE_HINT = "note"
export const STOP_HINT = "stop"
export const ASK_ABOUT_HINT = "ask about this"

export const TIP_LATER = "Let the agent carry on now and answer this later"
export const TIP_NEXT = "Show the next question waiting for an answer"
export const TIP_PUT_ASIDE = "Hide the question and keep what you picked for later"
export const TIP_DISMISS = "Close the question without answering. The agent carries on"
export const TIP_NOTE = "Write a note the agent gets with your answer or dismissal"
export const TIP_ASK_ABOUT = "Ask a side question about this form without answering it"
export const TIP_STOP = "Stop the agent that asked. Your note goes to the message box"
export const TIP_SKIP = "Answer nothing. The agent carries on"
export const TIP_NEXT_UNANSWERED = "Go to the next question without an answer"
export const TIP_SEND_ANYWAY = "Check what the agent gets, then send it with questions unanswered"

export const SEAT_LABEL = "Waiting for you"
export const APPROVAL_NEEDED = "Approval needed"
export const QUESTION = "Question"
export const SECRET_REQUESTED = "Secret requested"
export const PREVIOUS_ASK = "Previous request"
export const NEXT_ASK = "Next request"
export const FOLD_ASK = "Collapse request"
export const UNFOLD_ASK = "Expand request"

export function askPosition(index: number, total: number): string {
  return `${index + 1} of ${total}`
}

export function asideText(count: number): string {
  return count === 1 ? "1 question put aside" : `${count} questions put aside`
}

export function answeredCountText(answered: number, total: number): string {
  return `${answered} of ${total} answered`
}

export function nextUnansweredText(left: number): string {
  return `Next unanswered (${left} left)`
}
