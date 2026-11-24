import { expect, test } from "bun:test"

import { serverName } from "./server-name"

const PAIRED_AT = "abc.quiet-otter.eu.d.caudra.net"
const MACHINE = "workstation"
const CHOSEN = "Desk"

test.each([
  ["the name chosen on this phone", { label: CHOSEN, hostName: MACHINE }, CHOSEN],
  ["the machine's name", { hostName: MACHINE }, MACHINE],
  ["the host it was paired at", {}, PAIRED_AT],
])("a server goes by %s first", (_, extra, expected) => {
  expect(serverName({ name: PAIRED_AT, ...extra })).toBe(expected)
})
