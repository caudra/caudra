import { expect, test } from "bun:test"

import type { ProjectQuestion } from "@/acp/project-question"
import { chatStory, DIR, drops, effects, given, message, model, opens, reconnects, SELF, type ChatStep } from "@/chat/machine/fixtures"
import { askingStart } from "@/chat/machine/selectors"
import { CLIENT, RELEASE } from "@/test/spaces"

const START = "start-1"
const SECOND = "start-2"
const QUESTION: ProjectQuestion = { kind: "confirmProject", folder: DIR, localId: `${DIR}/.git`, project: { id: "prj_1", name: "portal" }, space: { id: CLIENT, path: "Client" }, otherwise: { id: RELEASE, path: "Caudra/Release" } }

const starts = (request: string) => message({ type: "StartedNewSession", request, cwd: DIR, node: SELF, placement: "tab", space: CLIENT })
const asks = (request: string) =>
  effects.resolve("NewSession", ({ channel }) => ({ type: "NewSessionFailed", request, channel, error: { message: "refused", confirmProject: QUESTION } }), { request, space: CLIENT })
const answered = message({ type: "NewSessionRetry", request: START, space: RELEASE })
const cancelled = message({ type: "CancelledStart", request: START })
const sentOver = (channel: number) => effects.expectExact([{ type: "NewSession", key: SELF, channel, request: START, cwd: DIR, space: RELEASE }])

/** A start in a picked space whose server asks about its folder. */
const asked: ChatStep[] = [starts(START), opens(SELF), effects.ignore("SetServerFeatures"), asks(START), effects.none()]

test("a start that waits for an answer stays while its link comes back, and goes out once however often it is answered, for the space of the answer", () => {
  chatStory(
    given(),
    ...asked,
    ...reconnects(),
    ...reconnects(),
    effects.none(),
    model((current) => expect(askingStart(current)).toBe(START)),
    answered,
    sentOver(3),
    model((current) => expect(askingStart(current)).toBeUndefined()),
    answered,
    effects.none()
  )
})

test("a start answered while its link is down goes out over the next one", () => {
  chatStory(
    given(),
    ...asked,
    drops(),
    answered,
    effects.expectNo("NewSession"),
    effects.ignore("AbortDirectories", "StartTimer", "CancelTimer"),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    sentOver(2)
  )
})

test("a start asks again where the server asks again", () => {
  chatStory(
    given(),
    ...asked,
    answered,
    effects.resolve("NewSession", ({ channel }) => ({ type: "NewSessionFailed", request: START, channel, error: { message: "refused", confirmProject: QUESTION } })),
    effects.none(),
    model((current) => expect(askingStart(current)).toBe(START))
  )
})

test("starts ask one after another, and one given up ends without an error", () => {
  chatStory(
    given(),
    ...asked,
    starts(SECOND),
    asks(SECOND),
    model((current) => expect(askingStart(current)).toBe(START)),
    cancelled,
    effects.expectExact([{ type: "Done", request: START, cancelled: true }]),
    model((current) => expect([askingStart(current), Object.keys(current.starts), current.chatError]).toEqual([SECOND, [SECOND], null])),
    cancelled,
    effects.none()
  )
})

test("a start the server asked nothing about is not given up", () => {
  chatStory(
    given(),
    starts(START),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    effects.expect("NewSession", { space: CLIENT }),
    cancelled,
    effects.none(),
    model((current) => expect(Object.keys(current.starts)).toEqual([START]))
  )
})
