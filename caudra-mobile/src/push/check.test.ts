import { expect, test } from "bun:test"

import type { PushChannel } from "../../modules/push"
import {
  AFTER_FAILURE, backgroundLimited, CATEGORY_OFF, type CheckDeps, distributorLost, GOOGLE_BACKGROUND, GOOGLE_LOST,
  NO_SERVICE, PERMISSION_OFF, receivedAfter, runCheck, SERVER_HOLDS_OTHER, SERVER_TOO_OLD, type StepName, type StepResult,
} from "./check"
import { DISTRIBUTOR_REQUIRED } from "./registration"

const GOOGLE: PushChannel = { id: "ai.caudra.app", name: "Google", kind: "google", saved: true }
const NTFY: PushChannel = { id: "io.heckel.ntfy", name: "ntfy", kind: "unifiedpush", saved: true }
const ENDPOINT = "https://push.example/up"
const PROBE = "probe-1"
const DELAY_MS = 2400
const REFUSED = "Wait ten seconds before sending another test."

function phone(overrides: Partial<CheckDeps> = {}): CheckDeps {
  let clock = 0
  return {
    notificationsAllowed: () => true,
    categoryBlocked: () => false,
    channels: () => [GOOGLE],
    background: () => null,
    registration: () => ({ enabled: true, status: "on", detail: null, failure: null }),
    subscription: () => ({ endpoint: ENDPOINT, p256dh: "key", auth: "secret" }),
    heldEndpoint: async () => ENDPOINT,
    sendTest: async () => undefined,
    arrived: async () => { clock += DELAY_MS; return true },
    probe: () => PROBE,
    now: () => clock,
    ...overrides,
  }
}

/** Each step's final result. */
async function check(deps: CheckDeps): Promise<Record<StepName, StepResult>> {
  const results = {} as Record<StepName, StepResult>
  await runCheck(deps, (name, result) => { results[name] = result })
  return results
}

test("a working phone passes every step, and the round trip says how long the test took", async () => {
  const sent: string[] = []
  const results = await check(phone({ sendTest: async (probe) => void sent.push(probe) }))
  expect(Object.values(results).map(({ state }) => state)).toEqual(["ok", "ok", "ok", "skipped", "ok", "ok", "ok"])
  expect(results.background.text).toBe(GOOGLE_BACKGROUND)
  expect(results.roundtrip.text).toBe(receivedAfter(DELAY_MS))
  expect(sent).toEqual([PROBE])
})

test("a failed step skips the rest", async () => {
  const results = await check(phone({ notificationsAllowed: () => false }))
  expect(results.permission).toEqual({ state: "fail", text: PERMISSION_OFF, fix: "open-settings" })
  expect(results.roundtrip).toEqual(AFTER_FAILURE)
})

test.each([
  ["a turned off category", { categoryBlocked: () => true }, "category", { state: "fail", text: CATEGORY_OFF, fix: "open-category" }],
  ["no channel at all", { channels: () => [] }, "service", { state: "fail", text: DISTRIBUTOR_REQUIRED }],
  ["channels but none saved", { channels: () => [{ ...NTFY, saved: false }] }, "service", { state: "fail", text: NO_SERVICE, fix: "choose-service" }],
  ["a server that holds another endpoint", { heldEndpoint: async () => "https://push.example/old" }, "server", { state: "fail", text: SERVER_HOLDS_OTHER, fix: "register" }],
  ["a refused test", { sendTest: async () => { throw new Error(REFUSED) } }, "roundtrip", { state: "fail", text: REFUSED }],
  ["Google losing the test", { arrived: async () => false }, "roundtrip", { state: "fail", text: GOOGLE_LOST }],
  ["a distributor losing the test", { channels: () => [NTFY], arrived: async () => false }, "roundtrip", { state: "fail", text: distributorLost(NTFY.name), fix: "open-service" }],
] as const)("%s fails its step with what to do", async (_, overrides, step, expected) => {
  expect((await check(phone(overrides)))[step]).toEqual(expected)
})

test("a distributor Android may stop warns, and the check goes on", async () => {
  const results = await check(phone({ channels: () => [NTFY], background: () => false }))
  expect(results.background).toEqual({ state: "warn", text: backgroundLimited(NTFY.name), fix: "open-service" })
  expect(results.roundtrip.state).toBe("ok")
})

test("a server too old to report its subscription skips that step only", async () => {
  const results = await check(phone({ heldEndpoint: async () => undefined }))
  expect(results.server).toEqual({ state: "skipped", text: SERVER_TOO_OLD })
  expect(results.roundtrip.state).toBe("ok")
})

test("a phone that is not registered says what the registration last said", async () => {
  const detail = "The push service did not answer."
  const results = await check(phone({ registration: () => ({ enabled: true, status: "error", detail, failure: null }) }))
  expect(results.registration).toEqual({ state: "fail", text: detail, fix: "register" })
})
