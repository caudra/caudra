import { THE_AGENT } from "./hold"
import type { ClientMessage, DomInput, Tab } from "./schema"

type KeyInput = Extract<ClientMessage, { type: "key" }>
type TouchEvent = Extract<ClientMessage, { type: "touch" }>["event"]

/** CDP's modifier bits for Control and Meta, which make a key a shortcut rather than typing. */
const SHORTCUT_MODIFIERS = 2 | 4
/** Keys that move around a page or only hold a modifier, which watching uses too. */
const WATCHING_KEYS = new Set([
  "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "PageUp", "PageDown", "Home", "End", " ", "Tab", "Escape",
  "Shift", "Control", "Alt", "Meta", "CapsLock", "Unidentified",
])
const FUNCTION_KEY = /^F\d{1,2}$/

/** What the owner chip beside the address says, and what pressing it asks the server for. */
export type OwnerControl = { chip: string; title: string; claim: "takeControl" | "handBack" }

/** The owner chip of `tab`, or of a desktop when `held` names it: pressing it takes one the agent
 * or no one controls, and hands one the user controls back. */
export function ownerControl(tab: Pick<Tab, "owner" | "hold">, held = "tab"): OwnerControl {
  switch (tab.owner) {
    case "agent":
      return { chip: "Agent", title: `The agent is using this ${held}. Click to take over.`, claim: "takeControl" }
    case "unclaimed":
      return { chip: "Free", title: `No one controls this ${held}. Click to take it, so the agent leaves it alone.`, claim: "takeControl" }
    case "user":
      return {
        chip: "You",
        title: tab.hold
          ? `You control this ${held}. Click to hand it back to ${tab.hold.title ?? THE_AGENT}.`
          : `You control this ${held}. Click to let the agent use it.`,
        claim: "handBack",
      }
  }
}

/** A judge of the input a viewer sends a tab the agent controls: whether it reaches for the page,
 * as a click, a tap, typing or a paste do, so the user is asked to take over. Hovering, scrolling,
 * swipes, scroll keys, shortcuts and releases are watching. */
export function reachingForPage() {
  let swiped = false
  const touch = (event: TouchEvent) => {
    if (event === "touchStart") swiped = false
    if (event === "touchMove") swiped = true
    return event === "touchEnd" && !swiped
  }
  const dom = (input: DomInput) => {
    switch (input.kind) {
      case "mouse":
        return input.event === "mousePressed"
      case "key":
        return types(input)
      case "touch":
        return touch(input.event)
      case "text":
      case "ime":
      case "value":
        return true
      default:
        return false
    }
  }
  return (message: ClientMessage) => {
    switch (message.type) {
      case "mouse":
        return message.event === "mousePressed"
      case "key":
        return types(message)
      case "touch":
        return touch(message.event)
      case "ime":
      case "insertText":
      case "paste":
        return true
      case "domInput":
        return dom(message.input)
      default:
        return false
    }
  }
}

function types(key: Pick<KeyInput, "event" | "key" | "modifiers">) {
  return key.event === "keyDown" && !((key.modifiers ?? 0) & SHORTCUT_MODIFIERS) && !WATCHING_KEYS.has(key.key) && !FUNCTION_KEY.test(key.key)
}
