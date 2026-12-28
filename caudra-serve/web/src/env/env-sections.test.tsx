import { afterEach, expect, test } from "bun:test"

import { NodeEnvPage } from "#web/env/node-env-page"
import { choose, click, menuOf, mount, shows, testId, testIds, type, unmount } from "#web/test/spaces"
import { ENV_READ_OPERATION, ENV_REVEAL_OPERATION, ENV_WRITE_OPERATION, envPath, type EnvReply, type SecretScope } from "@/env/api"
import { ALL_SESSIONS, DELETE, inSpace, REPLACE } from "@/env/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { capabilitiesPath } from "@/settings/api"
import { CLIENT, RELEASE, spacesHub, TEST_SPACES, testMachine } from "@/test/spaces"

const TOKEN = "DEPLOY_TOKEN"
const NEW_VALUE = "rotated"
/** A space this browser does not know. */
const AWAY = "spc_01kd0000000000000000000009"
const ENV: EnvReply = {
  revision: "7", set: [{ name: "EDITOR", value: { kind: "literal" } }, { name: "PATH", value: { kind: "masked" } }], pass: [], host: [], remembered: [{ name: TOKEN }], session_secrets: [], lent: [],
  space_secrets: [{ name: TOKEN, space: AWAY, path: "Away" }, { name: TOKEN, space: RELEASE, path: "Old/Release" }],
}

afterEach(unmount)

/** A hub that reads and writes the environment of `node`. */
const environmentOf = (node: NodeId) => spacesHub({
  answers: { [capabilitiesPath(node)]: { version: 1, operations: [ENV_READ_OPERATION, ENV_REVEAL_OPERATION, ENV_WRITE_OPERATION] }, [envPath(node)]: ENV },
  write: () => Response.json({ revision: "8" }),
})

test.each<[string, LinkedNode["spaces"], string | null, SecretScope]>([
  ["follows the spaces of the hub asks for one of them", { confirmed: TEST_SPACES.revision, blocked: null }, "Client", { space: CLIENT }],
  ["has spaces of its own takes it in its General", { confirmed: null, blocked: "gpu has spaces of its own." }, null, "remembered"],
])("a linked machine lists its secrets beside its variables, and one that %s for a new one", async (_, spaces, picked, scope) => {
  const gpu = testMachine([], { spaces })
  const hub = environmentOf(gpu.id)
  await mount(hub, <NodeEnvPage node={gpu.id} />, { nodes: [gpu] })
  expect(testIds("env-secret-scope").map(({ textContent }) => textContent)).toEqual(["General", "Away", "Release"].map((space) => inSpace(ALL_SESSIONS, space)))
  expect(await menuOf(testIds("env-secret-menu")[2]!)).toEqual([REPLACE, DELETE])

  await click(testId("env-secret-add"))
  expect(shows("new-thing-space")).toBe(picked !== null)
  if (picked) await choose(testId("new-thing-space"), picked)
  await type(testId("env-secret-name"), TOKEN)
  await type(testId("env-secret-value"), NEW_VALUE)
  await click(testId("env-secret-save"))
  expect(hub.sent.map(({ path, body }) => [path, body])).toEqual([[`${envPath(gpu.id)}/secrets`, { name: TOKEN, value: NEW_VALUE, scope, replace: false }]])
})

test("the page of the hub leaves its secrets to a page of their own", async () => {
  await mount(environmentOf(SELF_NODE), <NodeEnvPage node={SELF_NODE} />)

  expect([shows("env-variables"), shows("env-secrets")]).toEqual([true, false])
})

test("a variable that mixes text with a reference is listed beside the others and never shown", async () => {
  await mount(environmentOf(SELF_NODE), <NodeEnvPage node={SELF_NODE} />)

  expect(testIds("env-variable").map((row) => [row.dataset.name, testId("env-variable-value-shown-reveal", row) !== null])).toEqual([["EDITOR", true], ["PATH", false]])
})
