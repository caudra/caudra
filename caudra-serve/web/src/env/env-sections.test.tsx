import { afterEach, expect, mock, spyOn, test } from "bun:test"

import { NodeEnvPage } from "#web/env/node-env-page"
import { click, menuOf, mount, pickFromMenu, testId, testIds, type, unmount } from "#web/test/spaces"
import { ENV_READ_OPERATION, ENV_REVEAL_OPERATION, ENV_WRITE_OPERATION, envPath, type EnvReply } from "@/env/api"
import { DELETE, REPLACE } from "@/env/text"
import { SELF_NODE } from "@/lib/node"
import { capabilitiesPath } from "@/settings/api"
import { NEW_SPACE, RELEASE, spacesHub, TWO_RELEASES } from "@/test/spaces"

const TOKEN = "DEPLOY_TOKEN"
const NEW_VALUE = "rotated"
const SECRETS_PATH = `${envPath(SELF_NODE)}/secrets`
/** A space this browser does not know. */
const AWAY = "spc_01kd0000000000000000000009"
const ENV: EnvReply = {
  revision: "7", set: [], pass: [], host: [], remembered: [{ name: TOKEN }], session_secrets: [], lent: [],
  space_secrets: [{ name: TOKEN, space: AWAY, path: "Away" }, { name: TOKEN, space: RELEASE, path: "Old/Release" }, { name: TOKEN, space: NEW_SPACE, path: "Old/Release" }],
}
/** Every space with a secret of that name, as the list says it. */
const HOLDERS = ["General", "Away", "Caudra/Release", "Client/Release"]
const ANSWERS: Record<string, unknown> = {
  [capabilitiesPath(SELF_NODE)]: { version: 1, operations: [ENV_READ_OPERATION, ENV_WRITE_OPERATION] },
  [envPath(SELF_NODE)]: ENV,
}

/** What a screen reader calls the open dialog. */
const dialogTitle = () => document.getElementById(document.querySelector("[role=dialog], [role=alertdialog]")!.getAttribute("aria-labelledby")!)!.textContent

afterEach(() => {
  unmount()
  mock.restore()
})

test("a secret that several spaces saved under one name has a row for each, which replaces and deletes that one", async () => {
  const hub = spacesHub({ view: TWO_RELEASES, answers: ANSWERS, write: () => Response.json({ revision: "8" }) })
  await mount(hub, <NodeEnvPage node={SELF_NODE} />)
  /** Where React reports rows that share a key. */
  const errors = spyOn(console, "error")
  const menu = (row: number) => testIds("env-secret-menu")[row]!

  expect(testIds("env-secret-scope").map(({ textContent }) => textContent)).toEqual(HOLDERS.map((space) => `All sessions in ${space}`))
  expect(testIds("env-secret-menu").map((each) => each.getAttribute("aria-label"))).toEqual(HOLDERS.map((space) => `Actions for ${TOKEN} in ${space}`))

  await pickFromMenu(menu(3), REPLACE)
  expect(dialogTitle()).toBe("Replace secret in Client/Release")
  await type(testId("env-secret-value"), NEW_VALUE)
  await click(testId("env-secret-save"))
  await pickFromMenu(menu(2), DELETE)
  expect(dialogTitle()).toBe(`Delete secret ${TOKEN} in Caudra/Release?`)
  await click(testId("env-secret-delete-confirm"))

  expect(hub.sent.map(({ method, path, body }) => [method, path, body])).toEqual([
    ["POST", SECRETS_PATH, { name: TOKEN, value: NEW_VALUE, scope: { space: NEW_SPACE }, replace: false }],
    ["DELETE", SECRETS_PATH, { name: TOKEN, scope: { space: RELEASE } }],
  ])
  expect(await menuOf(menu(2))).toEqual([REPLACE, DELETE])
  expect(errors.mock.calls).toEqual([])
})

test("a variable that mixes text with a reference is listed beside the others and never shown", async () => {
  const set: EnvReply["set"] = [{ name: "EDITOR", value: { kind: "literal" } }, { name: "PATH", value: { kind: "masked" } }]
  const answers = {
    [capabilitiesPath(SELF_NODE)]: { version: 1, operations: [ENV_READ_OPERATION, ENV_REVEAL_OPERATION] },
    [envPath(SELF_NODE)]: { ...ENV, set },
  }
  await mount(spacesHub({ answers }), <NodeEnvPage node={SELF_NODE} />)

  expect(testIds("env-variable").map((row) => [row.dataset.name, testId("env-variable-value-shown-reveal", row) !== null])).toEqual([["EDITOR", true], ["PATH", false]])
})
