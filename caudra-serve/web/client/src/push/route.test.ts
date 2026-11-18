import { describe, expect, test } from "bun:test"

import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import { parsePushRoute } from "@/push/route"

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
})
