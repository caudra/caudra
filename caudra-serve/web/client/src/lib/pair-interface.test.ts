import { expect, test } from "bun:test"

import { CONNECT_INTERFACE, hostOf, interfaceLabel, pickInterface, type PairInterface } from "@/lib/pair-interface"

const TAILSCALE: PairInterface = { interface: "tailscale0", address: "100.64.0.2:22837" }
const LAN: PairInterface = { interface: "wlan0", address: "192.168.1.20:22837" }
const LOOPBACK: PairInterface = { interface: "lo", address: "127.0.0.1:22837" }
const CHOICES = [TAILSCALE, LAN, LOOPBACK]

test.each([
  ["100.64.0.2:22837", "100.64.0.2"],
  ["[fd7a:115c:a1e0::2]:22837", "fd7a:115c:a1e0::2"],
  ["device.example.test:443", "device.example.test"],
])("the host of %s is %s", (address, host) => {
  expect(hostOf(address)).toBe(host)
})

test("connect keeps its label and preference across node and browser pairing", () => {
  const connect = { interface: CONNECT_INTERFACE, address: "device.example.test:443" }
  expect(interfaceLabel(connect)).toBe("caudra connect · device.example.test")
  expect(pickInterface([connect, ...CHOICES], LAN)).toBe(2)
  expect(pickInterface([connect, ...CHOICES], connect)).toBe(0)
  expect(pickInterface(CHOICES, connect)).toBe(0)
})

test.each<[string, PairInterface | null, number]>([
  ["nothing remembered", null, 0],
  ["the same address on another port", { interface: "wlan0", address: "192.168.1.20:22838" }, 1],
  ["a renamed interface at the same address", { interface: "wlan1", address: "192.168.1.20:22837" }, 1],
  ["an interface whose address changed", { interface: "wlan0", address: "192.168.1.99:22837" }, 1],
  ["neither the address nor the name", { interface: "eth9", address: "10.9.9.9:22837" }, 0],
])("%s", (_, remembered, expected) => {
  expect(pickInterface(CHOICES, remembered)).toBe(expected)
})
