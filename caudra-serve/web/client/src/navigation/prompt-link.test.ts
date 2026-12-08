import { describe, expect, test } from "bun:test"

import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { linkedPlace, linkedServer, newSessionLink, parsePromptLink, promptLinkUrl, type PromptLink } from "@/navigation/prompt-link"

const LINKED = testNodeId("linked")
const SERVER = "srv-7f3a"
const PROMPT = "Fix the flaky test & explain why: 100% sure?"
const APP = { id: "p-app", name: "app", root: "/work/app" }
const DOCS = { id: "p-docs", name: "docs", root: "/work/docs" }

describe("prompt links", () => {
  test.each([
    "caudra://new?prompt=hello",
    "caudra-debug://new?prompt=hello",
    "caudra:///new?prompt=hello",
    "/new?prompt=hello",
    "/new/?prompt=hello#ignored",
    "https://caudra.test/new?prompt=hello",
  ])("reads %s as a new session link independently of the scheme", (url) => {
    expect(parsePromptLink(url)).toEqual({ kind: "new", prompt: "hello" })
  })

  test("a new session link keeps a well formed node and a project", () => {
    expect(parsePromptLink(`caudra://new?prompt=a%20b&node=${LINKED}&project=%20app%20`)).toEqual({ kind: "new", prompt: "a b", node: LINKED, project: "app" })
  })

  test("a new session link drops a node that is not a node id", () => {
    expect(parsePromptLink("caudra://new?node=..%2F..&project=")).toEqual({ kind: "new", prompt: "" })
  })

  test("reads a session link with its prompt", () => {
    expect(parsePromptLink(`caudra://n/${LINKED}/s/a%20session?prompt=go`)).toEqual({ kind: "session", node: LINKED, session: "a session", prompt: "go" })
  })

  test("a session link without a prompt carries an empty one", () => {
    expect(parsePromptLink("caudra://n/self/s/s1")).toEqual({ kind: "session", node: SELF_NODE, session: "s1", prompt: "" })
  })

  test.each([
    "caudra://settings",
    "caudra://n/self/s/",
    "caudra://n/self/s/%2fother",
    "caudra://n/../s/session",
    "caudra://n/self/s/%zz",
    "caudra://n/linked%20node/s/session",
    "caudra://new/extra",
    "new?prompt=x",
    "https://caudra.test/sessions/s1",
    "",
  ])("rejects %s", (url) => {
    expect(parsePromptLink(url)).toBeNull()
  })

  test.each<PromptLink>([
    { kind: "new", prompt: PROMPT, node: LINKED, project: "app" },
    { kind: "new", prompt: "line one\nline two" },
    { kind: "session", node: LINKED, session: "s 1", prompt: PROMPT },
    { kind: "session", node: SELF_NODE, session: "s1", prompt: "" },
    { kind: "session", node: LINKED, session: "s1", prompt: PROMPT, server: SERVER },
    { kind: "session", node: SELF_NODE, session: "s1", prompt: "", server: SERVER },
  ])("builds a link that reads back the same: %j", (link) => {
    expect(parsePromptLink(promptLinkUrl(link))).toEqual(link)
  })

  test("builds under the scheme it is given and leaves out what is empty", () => {
    expect(promptLinkUrl({ kind: "new", prompt: "" }, "caudra-debug")).toBe("caudra-debug://new")
    expect(promptLinkUrl({ kind: "session", node: SELF_NODE, session: "s1", prompt: "a b" })).toBe("caudra://n/self/s/s1?prompt=a%20b")
  })

  test("a session link names its server, and a blank server names none", () => {
    expect(promptLinkUrl({ kind: "session", node: SELF_NODE, session: "s1", prompt: "", server: SERVER })).toBe(`caudra://n/self/s/s1?server=${SERVER}`)
    expect(parsePromptLink("caudra://n/self/s/s1?server=%20")).toEqual({ kind: "session", node: SELF_NODE, session: "s1", prompt: "" })
    expect(linkedServer({ server: [` ${SERVER} `, "other"] })).toBe(SERVER)
  })

  test("reads router params, taking the first of repeated values", () => {
    expect(newSessionLink({ prompt: ["first", "second"], node: "self" })).toEqual({ kind: "new", prompt: "first", node: SELF_NODE })
  })

  test("finds the place a project names by id, then name, then root", () => {
    expect(linkedPlace([APP, DOCS], "p-docs")).toBe(DOCS)
    expect(linkedPlace([APP, DOCS], "docs")).toBe(DOCS)
    expect(linkedPlace([APP, DOCS], "/work/app")).toBe(APP)
    expect(linkedPlace([APP, DOCS], "other")).toBeUndefined()
    expect(linkedPlace([APP, DOCS], undefined)).toBeUndefined()
  })
})
