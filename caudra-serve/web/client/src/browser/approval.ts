import { THE_AGENT } from "./hold"
import type { ClientMessage, TabApproval } from "./schema"

/** What the banner over a tab with an open approval says first: who asks, and why. */
export function approvalAsk(approval: TabApproval) {
  return `${approval.title ?? THE_AGENT} asks you to approve: ${approval.reason}`
}

/** The op an approval runs once the user approves it, as the page would show it. A value cut
 * short ends in an ellipsis. */
export function approvalOp({ op, label, value, clipped }: TabApproval) {
  const element = label ? ` "${label}"` : ""
  const shown = clipped ? `${value}…` : value
  switch (op) {
    case "click":
      return `Click${element || " the page"}`
    case "type":
      return value === null ? `Type into${element}` : `Type "${shown}" into${element}`
    case "select":
      return `Choose "${shown ?? ""}" in${element}`
    case "press":
      return `Press ${value ?? "Enter"}${label ? ` in${element}` : ""}`
    case "scroll_up":
      return `Scroll up${label ? ` in${element}` : ""}`
    case "scroll_down":
      return `Scroll down${label ? ` in${element}` : ""}`
    case "drag":
      return `Drag across${element || " the page"}`
    case "wait":
      return "Wait for the page"
    case "reveal":
      return `Show the agent the unmasked headers, cookies and body of ${label ?? "a request"}`
  }
}

/** The rejection of `approval`, carrying `note` unless it is blank. */
export function reject(approval: TabApproval, note: string): ClientMessage {
  const trimmed = note.trim()
  return trimmed ? { type: "reject", approval: approval.id, note: trimmed } : { type: "reject", approval: approval.id }
}
