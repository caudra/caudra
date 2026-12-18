import { describe, expect, test } from "bun:test"
import {
  CLICK_INTERVAL_MS,
  CLICK_SLOP_PX,
  clickCounter,
  keyMessage,
  LONG_PRESS_MS,
  modifiers,
  mouseButton,
  point,
  resizeMessage,
  TOUCH_SLOP_PX,
  touchGesture,
  touchPoints,
  wheelDelta
} from "./input"
import { selectedProject } from "./model"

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

describe("one finger as a mouse", () => {
  const at = (x: number, y: number) => ({ client: { x, y }, at: { x: x * 2, y: y * 2 } })
  const events = (messages: ReturnType<ReturnType<typeof touchGesture>["end"]>) =>
    messages.map((message) =>
      message.type === "mouse" ? [message.event, message.x, message.y]
      : message.type === "wheel" ? [message.type, message.x, message.y]
      : [message.type]
    )
  const FAR = TOUCH_SLOP_PX + 1

  test("a tap clicks where it landed, even after a jitter within the slop", () => {
    const gesture = touchGesture()
    gesture.start(at(10, 10), 0)
    expect(gesture.move(at(12, 11), 50)).toEqual([])
    expect(events(gesture.end())).toEqual([
      ["mouseMoved", 20, 20],
      ["mousePressed", 20, 20],
      ["mouseReleased", 20, 20]
    ])
  })
  test("a finger that moves at once scrolls and never clicks", () => {
    const gesture = touchGesture()
    gesture.start(at(10, 10), 0)
    expect(events(gesture.move(at(10, 10 + FAR), 50))).toEqual([["wheel", 20, 20]])
    expect(events(gesture.move(at(10, 10 + 2 * FAR), 60))).toEqual([["wheel", 20, 20 + 4 * FAR]])
    expect(gesture.end()).toEqual([])
  })
  test("a finger that rests before it moves drags, and lifting it or a cancel releases the button", () => {
    const gesture = touchGesture()
    gesture.start(at(10, 10), 0)
    expect(events(gesture.move(at(10 + FAR, 10), LONG_PRESS_MS))).toEqual([
      ["mouseMoved", 20, 20],
      ["mousePressed", 20, 20],
      ["mouseMoved", 20 + 2 * FAR, 20]
    ])
    expect(events(gesture.cancel())).toEqual([["mouseReleased", 20 + 2 * FAR, 20]])
    gesture.start(at(10, 10), 0)
    gesture.move(at(10 + FAR, 10), LONG_PRESS_MS)
    expect(events(gesture.end())).toEqual([["mouseReleased", 20 + 2 * FAR, 20]])
  })
})

describe("server-owned browser state", () => {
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
