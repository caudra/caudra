import { describe, expect, test } from "bun:test"
import { panelSearch } from "@/lib/layout"
import {
  CLICK_INTERVAL_MS,
  CLICK_SLOP_PX,
  clickCounter,
  keyMessage,
  modifiers,
  mouseButton,
  point,
  resizeMessage,
  touchPoints,
  wheelDelta
} from "./input"
import { ownership, selectedProject } from "./model"
import type { ClientMessage, Tab } from "./schema"

const RECT = { left: 30, top: 60, width: 640, height: 400 }
const VIEWPORT = { width: 1280, height: 800 }
const KEY = {
  key: "a",
  code: "KeyA",
  keyCode: 65,
  location: 0,
  repeat: false,
  ctrlKey: false,
  shiftKey: false,
  altKey: false,
  metaKey: false
}
const PRESS = { type: "pointerdown", button: 0, clientX: 0, clientY: 0, timeStamp: 0 }
const RELEASE = { ...PRESS, type: "pointerup" }
const MOVE = { ...PRESS, type: "pointermove" }
const TAB: Tab = {
  id: "first",
  owner: "agent",
  url: "about:blank",
  title: "First",
  loading: false,
  favicon: null,
  active: true,
  canBack: false,
  canForward: false,
  dialog: null,
  fileChooser: null
}

describe("browser input coordinates", () => {
  test("scales the CSS box, independent of JPEG pixels and device DPR", () => {
    expect(point(350, 260, RECT, VIEWPORT)).toEqual({ x: 640, y: 400 })
    expect(resizeMessage(RECT, 3, true)).toEqual({
      type: "resize",
      width: 640,
      height: 400,
      dpr: 3,
      mobile: true
    })
    expect(point(0, 1000, RECT, VIEWPORT)).toEqual({ x: 0, y: 800 })
  })
  test("retains each finger's identity for taps, long presses, scrolling and pinch", () => {
    expect(
      touchPoints(
        [
          { clientX: 350, clientY: 260, identifier: 7 },
          { clientX: 430, clientY: 300, identifier: 8 }
        ],
        RECT,
        VIEWPORT
      )
    ).toEqual([
      { x: 640, y: 400, id: 7 },
      { x: 800, y: 480, id: 8 }
    ])
    expect(touchPoints([], RECT, VIEWPORT)).toEqual([])
  })
  test.each([
    [0, 2],
    [1, 40],
    [2, 1600]
  ])("normalizes wheel delta mode %s", (deltaMode, expected) => {
    expect(wheelDelta({ deltaMode, deltaX: 0, deltaY: 2 }, 800)).toEqual({ dx: 0, dy: expected })
  })
  test.each([
    ["a press", { button: 0, buttons: 1 }, "left"],
    ["a release", { button: 2, buttons: 0 }, "right"],
    ["a move holding the left button", { button: -1, buttons: 1 }, "left"],
    ["a move holding the middle button", { button: -1, buttons: 4 }, "middle"],
    ["a move holding none", { button: -1, buttons: 0 }, "none"]
  ])("names the button of %s", (_, event, expected) => {
    expect(mouseButton(event)).toBe(expected)
  })
  test.each([
    ["presses in place", [PRESS, PRESS, PRESS], [1, 2, 3]],
    ["a press after the interval", [PRESS, { ...PRESS, timeStamp: CLICK_INTERVAL_MS + 1 }], [1, 1]],
    ["a press past the slop", [PRESS, { ...PRESS, clientX: CLICK_SLOP_PX + 1 }], [1, 1]],
    ["a press of another button", [PRESS, { ...PRESS, button: 2 }], [1, 1]],
    ["releases and a move", [PRESS, RELEASE, PRESS, RELEASE, MOVE], [1, 1, 2, 2, 0]],
    ["a drag", [PRESS, { ...RELEASE, clientX: CLICK_SLOP_PX + 1 }, PRESS], [1, 1, 1]]
  ])("counts clicks over %s", (_, events, expected) => {
    const countClick = clickCounter()
    expect(events.map(countClick)).toEqual(expected)
  })
  test("maps modifier bits and printable text without double insertion on keyup", () => {
    expect(keyMessage(KEY, true)).toMatchObject({
      type: "key",
      event: "keyDown",
      text: "a",
      keyCode: 65
    })
    expect(keyMessage(KEY, false)).not.toHaveProperty("text")
    expect(keyMessage({ ...KEY, ctrlKey: true }, true)).not.toHaveProperty("text")
    expect(keyMessage({ ...KEY, key: "Enter", code: "Enter", keyCode: 13 }, true)).toMatchObject({
      text: "\r"
    })
    expect(modifiers({ altKey: true, ctrlKey: true, metaKey: true, shiftKey: true })).toBe(15)
  })
})

describe("server-owned browser state", () => {
  test("browser tab deep links keep only bounded string IDs", () => {
    expect(panelSearch({ panel: "browser", tab: TAB.id })).toEqual({
      center: "browser",
      tab: TAB.id
    })
    expect(panelSearch({ panel: "browser", tab: "x".repeat(4097) })).toEqual({ center: "browser" })
    expect(panelSearch({ panel: "browser", tab: { id: TAB.id } })).toEqual({ center: "browser" })
  })
  test.each(["user", "unclaimed"] as const)(
    "allows input on a %s tab without optimistic ownership",
    (owner) => {
      expect(ownership(owner, { type: "insertText", text: "hello" })).toBe("allow")
    }
  )
  test.each([
    [{ type: "mouse", event: "mouseMoved", x: 1, y: 1 }, "allow"],
    [{ type: "takeControl" }, "allow"],
    [{ type: "release" }, "allow"],
    [{ type: "resize", width: 400, height: 600, dpr: 2 }, "allow"],
    [{ type: "touch", event: "touchStart", points: [{ x: 1, y: 1, id: 1 }] }, "takeControl"],
    [{ type: "navigate", url: "about:blank" }, "takeControl"],
    [{ type: "ime", text: "語", selStart: 1, selEnd: 1 }, "takeControl"],
    [{ type: "dialog", accept: true }, "takeControl"]
  ] satisfies [ClientMessage, "allow" | "takeControl"][])(
    "agent owner gates %j",
    (message, expected) => {
      expect(ownership("agent", message)).toBe(expected)
    }
  )
  test("uses one project browser across linked worktrees, without prefix collisions", () => {
    const project = {
      id: "project",
      name: "repo",
      root: "/repo",
      sessions: [],
      worktrees: [
        { id: "linked", root: "/trees/linked", main: false, branch: "feature", sessions: [] }
      ]
    }
    expect(selectedProject([project], null, "/trees/linked/src")?.id).toBe(project.id)
    expect(selectedProject([project], null, "/repository")).toBeNull()
  })
})
