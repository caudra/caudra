import { describe, expect, test } from "bun:test"

import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import { legacyNodeId } from "@/lib/node-id"
import { testNodeId } from "@/test/ids"
import { alertOptions, alertTarget, appAlert, parsePushRoute, pushApp, pushTarget, REVIEW_PUSH_ID } from "@/push/route"

const LINKED = testNodeId("linked")
const LEGACY_FINGERPRINT = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0"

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
  test("a push that names its node by key fingerprint, as older servers sent, leads to that node's id", () => {
    expect(parsePushRoute(`caudra://n/${LEGACY_FINGERPRINT}/s/session`)).toEqual({ node: nodeIdSchema.parse(legacyNodeId(LEGACY_FINGERPRINT)), session: "session" })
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
  test("an app's notification leads to the app's page", () => {
    const alert = { id: "app:ci_watch:3", title: "ci_watch · main", body: "main is green", url: "caudra://app/ci_watch" }
    expect(appAlert(alert)).toBe("ci_watch")
    expect(alertTarget(alert)).toBeNull()
    expect(pushTarget(alert.url)).toBeNull()
  })
  test.each([
    ["another app's id", { id: "app:other:3", title: "t", body: "b", url: "caudra://app/ci_watch" }],
    ["a session's id", { id: "session", title: "t", body: "b", url: "caudra://app/ci_watch" }],
    ["a name no app has", { id: "app:CI:3", title: "t", body: "b", url: "caudra://app/CI" }],
    ["a path past the app", { id: "app:ci:3", title: "t", body: "b", url: "caudra://app/ci/x" }],
  ])("an app alert under %s is not shown", (_, alert) => {
    expect(appAlert(alert)).toBeNull()
  })
  test.each(["caudra://app/ci", "caudra-debug://app/ci", "/app/ci"])("%s opens the app's page", (url) => {
    expect(pushApp(url)).toBe("ci")
  })
  test.each([
    [true, true],
    [false, false],
    ["true", false],
    [undefined, false],
  ])("an alert marked quiet %p shows silently: %p", (quiet, silent) => {
    const alert = { id: "app:ci:3", title: "ci", body: "main is green", url: "caudra://app/ci", quiet }
    expect(alertOptions(alert)).toEqual({ body: alert.body, tag: alert.id, data: alert.url, silent })
  })
})
