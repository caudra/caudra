import { expect, test } from "bun:test"

import type { PushChannel } from "../../modules/push"
import { ASK, defaultChannel, subscriptionKind } from "./channels"

const GOOGLE: PushChannel = { id: "ai.caudra.app", name: "Google", kind: "google", saved: false }
const NTFY: PushChannel = { id: "io.heckel.ntfy", name: "ntfy", kind: "unifiedpush", saved: false }
const SUNUP: PushChannel = { id: "org.unifiedpush.distributor.sunup", name: "Sunup", kind: "unifiedpush", saved: false }

test.each([
  ["the saved channel while it is still offered", [NTFY, { ...GOOGLE, saved: true }], { ...GOOGLE, saved: true }],
  ["the one installed distributor before Google", [GOOGLE, NTFY], NTFY],
  ["Google when no distributor is installed", [GOOGLE], GOOGLE],
  ["a question when several distributors are installed", [GOOGLE, NTFY, SUNUP], ASK],
  ["nothing when the phone offers no channel", [], null],
] as const)("the default channel is %s", (_, channels, expected) => {
  expect(defaultChannel(channels)).toEqual(expected)
})

test("a server stores Google subscriptions as fcm and the rest as unifiedpush", () => {
  expect(subscriptionKind(GOOGLE)).toBe("fcm")
  expect(subscriptionKind(NTFY)).toBe("unifiedpush")
  expect(subscriptionKind(null)).toBe("unifiedpush")
})
