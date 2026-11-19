import { expect, test } from "bun:test"
import { OtherServer, PAIRING_UNAVAILABLE, responseFailure, transportFailure, UNVOUCHED_ORIGIN } from "./diagnosis"

test.each([
  [403, "Only a page this server served, or one [serve] allowed_origins lists, may do this\n", "origin"],
  [403, "Only the CLI may do this", "unreachable"],
  [403, JSON.stringify({ reason: UNVOUCHED_ORIGIN, message: "behind a port forward" }), "unvouched-origin"],
  [403, JSON.stringify({ reason: "something_else" }), "unreachable"],
  [401, "", "signed-out"],
  [503, "", "unreachable"],
  [503, JSON.stringify({ reason: PAIRING_UNAVAILABLE, message: "It could not open its pairing key" }), "pairing-unavailable"],
  [403, JSON.stringify({ reason: PAIRING_UNAVAILABLE }), "unreachable"],
] as const)("a %i with body %j is %s", (status, body, reason) => {
  expect(responseFailure(status, body)).toBe(reason)
})

test.each([
  [new Error("Trust anchor for certification path not found"), "tls"],
  [new Error("An SSL error has occurred and a secure connection to the server cannot be made"), "tls"],
  [new Error("fetch failed", { cause: new Error("self-signed certificate") }), "tls"],
  [new TypeError("Network request failed"), "unreachable"],
  [new Error("connection timed out"), "timeout"],
  [new OtherServer(), "other-server"],
] as const)("classifies %s as %s", (error, reason) => {
  expect(transportFailure(error)).toBe(reason)
})
