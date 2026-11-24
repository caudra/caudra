import { expect, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"
import { setStringAsync } from "expo-clipboard"

import { AddressList, COPY_ADDRESS, IN_USE, KIND_LABELS, LAST_USED } from "~/servers/address-list"
import type { ServerRecord } from "~/servers/registry"

const CONNECT = "https://abc.quiet-otter.eu.d.caudra.net"
const TAILNET = "http://100.64.0.1:22837"
const LAN = "http://192.168.1.20:22837"
const LOOPBACK = "http://127.0.0.1:22837"
const SERVER: ServerRecord = {
  id: "server",
  name: new URL(CONNECT).host,
  addresses: [{ kind: "connect", url: CONNECT }, { kind: "tailscale", url: TAILNET }, { kind: "direct", url: LAN }],
  lastWorking: TAILNET,
}

const row = (index: number) => screen.getByTestId(`server-address-${SERVER.id}-${index}`)

test("each address shows its kind and host, direct first and connect last", async () => {
  await render(<AddressList server={SERVER} reached />)

  expect([0, 1, 2].map((index) => row(index).props.accessibilityLabel)).toEqual([
    `${KIND_LABELS.direct}, 192.168.1.20:22837, ${COPY_ADDRESS}`,
    `${KIND_LABELS.tailscale}, 100.64.0.1:22837, ${IN_USE}, ${COPY_ADDRESS}`,
    `${KIND_LABELS.connect}, abc.quiet-otter.eu.d.caudra.net, ${COPY_ADDRESS}`,
  ])
})

test("out of reach, the address that last answered says last used, not in use", async () => {
  await render(<AddressList server={SERVER} reached={false} />)

  expect(row(1)).toHaveTextContent(LAST_USED, { exact: false })
  expect(screen.queryByText(IN_USE)).toBeNull()
})

test("a tap copies the whole address", async () => {
  await render(<AddressList server={SERVER} reached />)

  await fireEvent.press(row(2))

  expect(setStringAsync).toHaveBeenCalledWith(CONNECT)
})

test("the address in use shows even where the server never listed it", async () => {
  await render(<AddressList server={{ ...SERVER, addresses: [], lastWorking: LOOPBACK }} reached />)

  expect(row(0).props.accessibilityLabel).toBe(`${KIND_LABELS.direct}, 127.0.0.1:22837, ${IN_USE}, ${COPY_ADDRESS}`)
})

test("a server with no address lists nothing", async () => {
  await render(<AddressList server={{ ...SERVER, addresses: [], lastWorking: null }} reached />)

  expect(screen.toJSON()).toBeNull()
})
