import { describe, expect, test } from "bun:test"

import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import { alertTarget, parsePushRoute, pushTarget, REVIEW_PUSH_ID } from "@/push/route"

const LINKED = nodeIdSchema.parse("L".repeat(43))

describe("push routes", () => {
  test.each(["caudra://n/self/s/session", "caudra-debug://n/self/s/session", "caudra-dev:///n/self/s/session", "/n/self/s/session"])("parses %s independently of the installed scheme", (url) => {
    expect(parsePushRoute(url)).toEqual({ node: SELF_NODE, session: "session" })
  })
  test.each(["/settings", "caudra://n/self/s/", "caudra://n/self/s/%2fother", "caudra://n/../s/session", "caudra://n/self/s/session?x=1", "caudra://n/self/s/%zz", "https://other/n/self/s/session"])("rejects %s", (url) => {
    expect(parsePushRoute(url)).toBeNull()
  })
  test("decodes each path segment once", () => {
    expect(parsePushRoute(`caudra://n/${LINKED}/s/a%20session`)).toEqual({ node: LINKED, session: "a session" })
  })
  test("rejects a node that is not a node id", () => {
    expect(parsePushRoute("caudra://n/linked%20node/s/session")).toBeNull()
  })
  test.each(["caudra://inbox", "caudra-debug://inbox", "/inbox"])("%s leads to the inbox", (url) => {
    expect(pushTarget(url)).toEqual({ kind: "inbox" })
  })
  test("a review alert leads to the inbox", () => {
    expect(alertTarget({ id: REVIEW_PUSH_ID, title: "Message to @deployer", body: "Waits for your review", url: "caudra://inbox" })).toEqual({ kind: "inbox" })
  })
  test("a session alert leads to its session", () => {
    expect(alertTarget({ id: "session", title: "Fix the build", body: "Finished its turn", url: "caudra://n/self/s/session" })).toEqual({ kind: "session", route: { node: SELF_NODE, session: "session" } })
  })
  test.each([
    ["an inbox alert under another id", { id: "session", title: "t", body: "b", url: "caudra://inbox" }],
    ["a session alert under another session's id", { id: "other", title: "t", body: "b", url: "caudra://n/self/s/session" }],
    ["an alert without a title", { id: REVIEW_PUSH_ID, body: "b", url: "caudra://inbox" }],
    ["an alert to elsewhere", { id: REVIEW_PUSH_ID, title: "t", body: "b", url: "caudra://settings" }],
    ["no alert at all", null],
  ])("%s is not shown", (_, alert) => {
    expect(alertTarget(alert)).toBeNull()
  })
})
