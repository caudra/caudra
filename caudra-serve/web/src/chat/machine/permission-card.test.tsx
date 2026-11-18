import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import { PermissionCard } from "#web/chat/ask-card"
import { ALLOW, ALLOWED, ASKED, CANCELLED, chatStory, effects, given, message, model, permission, permissionWith, REJECTS, SELF, selfReady, SESSION } from "@/chat/machine/fixtures"

const POLICY_DENIED = "Saving a permission rule needs a higher link cap"
const STOOD_IN = "[message, 9.0 MiB, not shown in the browser]"
const EDIT = "edit"

test("a permission asked again as a stand-in after a change shown shortened offers only reject and Dismiss", () => {
  const stoodIn = permissionWith({ toolCall: { toolCallId: EDIT, title: STOOD_IN }, options: REJECTS, replaced: true })
  const final = chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permissionWith({ options: [ALLOW, ...REJECTS] }) }),
    message({
      type: "ReceivedUpdate",
      key: SELF,
      channel: 1,
      sessionId: SESSION,
      update: { sessionUpdate: "tool_call_update", toolCallId: EDIT, content: [{ type: "content", content: { type: "text", text: STOOD_IN } }] },
    }),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: stoodIn }),
    effects.expectExact([{ type: "ScheduleFlush" }]),
    message({ type: "FlushDue" }),
    model((current) => expect(current.sessions[SESSION]!.asks).toEqual([stoodIn])),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: CANCELLED }),
    effects.expectExact([{ type: "AnswerAsk", requestId: ASKED, answer: CANCELLED }, { type: "ScheduleFlush" }]),
    model((current) => expect(current.sessions[SESSION]!.asks).toHaveLength(1))
  )

  const [ask] = final.sessions[SESSION]!.asks
  if (ask?.kind !== "permission") throw new Error("a permission")
  const card = document.createElement("div")
  card.innerHTML = renderToStaticMarkup(<PermissionCard ask={ask} answer={() => undefined} />)
  expect([...card.querySelectorAll("button")].map((button) => button.textContent)).toEqual(["Reject once", "Reject always", "Dismiss"])
})

test("a policy refusal stays on the re-sent permission card and permits another answer", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.ignore(),
    message({ type: "RequestRefused", key: SELF, channel: 1, sessionId: SESSION, requestId: ASKED, kind: "policy_denied", message: POLICY_DENIED }),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    effects.expectNo("AnswerAsk"),
    message({ type: "FlushDue" }),
    model((current) => {
      const [ask] = current.sessions[SESSION]!.asks
      if (ask?.kind !== "permission") throw new Error("a permission")
      const card = document.createElement("div")
      card.innerHTML = renderToStaticMarkup(<PermissionCard ask={ask} answer={() => undefined} />)
      expect(card.textContent).toContain(POLICY_DENIED)
      const buttons = [...card.querySelectorAll("button")]
      expect(buttons).toHaveLength(1)
      expect(buttons.every((button) => !button.disabled)).toBe(true)
    }),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: ALLOWED }),
    message({ type: "FlushDue" }),
    model((current) => expect(current.sessions[SESSION]!.asks).toEqual([])),
    effects.ignore("ScheduleFlush")
  )
})
