import { expect, test } from "bun:test"

import { LABEL_PENDING, LABEL_PENDING_STATUS, SUSPENDED_LABEL, transportLine, type ConnectAction, type ConnectStatus } from "@/connect/api"
import { connectLabel, connectProgress, connectRefreshMs, REFRESH_MS, STARTING_REFRESH_MS, type ConnectPhase, type StepState } from "@/connect/progress"

const HOST = "k7q2mz4xnv5r3tbw6hjd2cpgea.device.eu.d.example.test"
const NOW = Date.UTC(2026, 10, 15)
const REFUSED = "The relay refused this request"
const EXPIRED = "the issuer refused the order"
const SUSPENSION = { reason: "phishing", reason_label: "phishing", contact: "abuse@caudra.ai", message: REFUSED, time: NOW }
const FOREIGN = { serial: "03a1b2c3", issuer: "C=US, O=Let's Encrypt, CN=R11", not_before: NOW, not_after: NOW + 60_000, link: "https://crt.sh/?id=42" }
const OFF: ConnectStatus = { state: "off", hosted: true, device_id: null, device_location: null, move_required: false, host: null, device_host: null, relay: null, location: null, location_auto: true, certificate_valid_until: null, tunnel_error: null, certificate_error: null, suspended: null, client_networks_capped_until: null, label_pending: false, rotation_pending: null, rotation_refused: null, tunnel_transport: null, http3: null, direct: false, direct_candidates: [], direct_missing: [], peers: null, transparency: { checked_at: null, error: null, overflow: null, foreign: [], omitted: 0 }, kept: [] }
const VALID = NOW + 60_000
const ONLINE: ConnectStatus = { ...OFF, state: "online", host: HOST, certificate_valid_until: VALID }

test.each<[Partial<ConnectStatus>, string]>([
  [{ state: "unavailable" }, "Off"],
  [{ state: "off" }, "Off"],
  [{ state: "registering" }, "Registering"],
  [{ suspended: SUSPENSION }, SUSPENDED_LABEL],
  [{ state: "connecting" }, "Connecting"],
  [{ state: "online" }, "Waiting for certificate"],
  [{ state: "online", certificate_valid_until: NOW }, "Waiting for certificate"],
  [{ state: "online", certificate_valid_until: NOW + 1 }, "Online"],
  [{ state: "online", label_pending: true }, LABEL_PENDING_STATUS],
  [{ state: "connecting", label_pending: true }, LABEL_PENDING_STATUS],
  [{ state: "online", tunnel_error: REFUSED }, "Error"],
  [{ state: "online", certificate_error: REFUSED }, "Error"],
  [{ state: "off", tunnel_error: REFUSED }, "Off"],
])("connect status %j reads %s", (status, label) => {
  expect(connectLabel({ ...OFF, ...status }, NOW)).toBe(label)
})

test.each<[string, ConnectStatus | null, ConnectAction | null, ConnectPhase]>([
  ["no status yet", null, null, "loading"],
  ["an unavailable experiment", { ...OFF, state: "unavailable" }, null, "unavailable"],
  ["off", OFF, null, "off"],
  ["off with an old error", { ...OFF, tunnel_error: REFUSED }, null, "off"],
  ["a suspension while online", { ...ONLINE, suspended: SUSPENSION }, null, "suspended"],
  ["a suspension while enabling", { ...OFF, suspended: SUSPENSION }, "enable", "suspended"],
])("%s has no steps", (_, status, busy, phase) => {
  const progress = connectProgress(status, busy, NOW)
  expect(progress.phase).toBe(phase)
  expect(progress.steps).toEqual([])
  expect(progress.browsable).toBe(false)
})

type Row = [StepState, StepState, StepState, StepState, StepState]

test.each<[string, ConnectPhase, ConnectStatus, ConnectAction | null, Row]>([
  ["an enable from off", "starting", OFF, "enable", ["active", "pending", "pending", "pending", "pending"]],
  ["registering", "starting", { ...OFF, state: "registering" }, null, ["active", "pending", "pending", "pending", "pending"]],
  ["a refused registration", "error", { ...OFF, state: "registering", tunnel_error: REFUSED }, null, ["error", "pending", "pending", "pending", "pending"]],
  ["connecting", "starting", { ...OFF, state: "connecting" }, null, ["done", "active", "pending", "pending", "pending"]],
  ["connecting with an address", "starting", { ...OFF, state: "connecting", host: HOST }, null, ["done", "active", "done", "pending", "pending"]],
  ["a failed tunnel", "error", { ...OFF, state: "connecting", host: HOST, tunnel_error: REFUSED }, null, ["done", "error", "done", "pending", "pending"]],
  ["a reconnect with a stored certificate", "starting", { ...ONLINE, state: "connecting" }, null, ["done", "active", "done", "done", "pending"]],
  ["online without a certificate", "starting", { ...ONLINE, certificate_valid_until: null }, null, ["done", "done", "done", "active", "pending"]],
  ["online with a certificate that expires now", "starting", { ...ONLINE, certificate_valid_until: NOW }, null, ["done", "done", "done", "active", "pending"]],
  ["online with a certificate", "online", { ...ONLINE, certificate_valid_until: NOW + 1 }, null, ["done", "done", "done", "done", "done"]],
  ["a failed certificate", "error", { ...ONLINE, certificate_valid_until: null, certificate_error: EXPIRED }, null, ["done", "done", "done", "error", "pending"]],
  ["both errors", "error", { ...ONLINE, tunnel_error: REFUSED, certificate_error: EXPIRED }, null, ["done", "error", "done", "error", "pending"]],
  ["an address the relay has not accepted", "starting", { ...ONLINE, host: null, label_pending: true }, null, ["done", "done", "waiting", "done", "pending"]],
])("%s reads phase %s with its steps", (_, phase, status, busy, states) => {
  const progress = connectProgress(status, busy, NOW)
  expect(progress.phase).toBe(phase)
  expect(progress.steps.map(({ state }) => state)).toEqual(states)
})

test("each step says what it waits on or why it failed", () => {
  const details = (status: ConnectStatus) => Object.fromEntries(connectProgress(status, null, NOW).steps.map(({ id, detail }) => [id, detail]))
  expect(details({ ...OFF, state: "registering", tunnel_error: REFUSED })).toMatchObject({ register: REFUSED, tunnel: null })
  expect(details({ ...ONLINE, tunnel_error: REFUSED, certificate_error: EXPIRED })).toMatchObject({ register: null, tunnel: REFUSED, certificate: EXPIRED })
  expect(details({ ...ONLINE, host: null, label_pending: true })).toMatchObject({ address: LABEL_PENDING })
  const carried: ConnectStatus = { ...ONLINE, tunnel_transport: "quic", http3: "on" }
  expect(details(carried)).toMatchObject({ tunnel: transportLine(carried) })
})

test.each<[string, boolean, ConnectStatus]>([
  ["online", true, ONLINE],
  ["online with a foreign certificate", false, { ...ONLINE, transparency: { ...ONLINE.transparency, foreign: [FOREIGN] } }],
  ["waiting for its certificate", false, { ...ONLINE, certificate_valid_until: null }],
  ["online without an address", false, { ...ONLINE, host: null }],
  ["online with a failed tunnel", false, { ...ONLINE, tunnel_error: REFUSED }],
])("an address %s can be opened: %p", (_, browsable, status) => {
  expect(connectProgress(status, null, NOW).browsable).toBe(browsable)
})

test.each<[string, number, ConnectStatus | null]>([
  ["no status yet", REFRESH_MS, null],
  ["off", REFRESH_MS, OFF],
  ["registering", STARTING_REFRESH_MS, { ...OFF, state: "registering" }],
  ["a refused registration", STARTING_REFRESH_MS, { ...OFF, state: "registering", tunnel_error: REFUSED }],
  ["waiting for its certificate", STARTING_REFRESH_MS, { ...ONLINE, certificate_valid_until: null }],
  ["online", REFRESH_MS, ONLINE],
  ["online with a failed certificate", REFRESH_MS, { ...ONLINE, certificate_error: EXPIRED }],
])("%s reads the status again after %pms", (_, wait, status) => {
  expect(connectRefreshMs(status, connectProgress(status, null, NOW).phase)).toBe(wait)
})
