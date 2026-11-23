import { beforeEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"
import { createStore } from "zustand/vanilla"

import Pair from "~/app/pair"
import { HOME_ROUTE } from "~/navigation/routes"
import type { Servers } from "~/servers/provider"

const LINK = "https://caudra.test/#code=abc"
const BLANK = "   "
const REFUSAL = "This sign-in link has expired"

const mockPair = jest.fn<Servers["pair"]>()
const mockDevice = createStore(() => ({ allowed: false }))

jest.mock("expo-router", () => ({ Stack: { Screen: () => null }, router: { dismissTo: jest.fn() } }))
jest.mock("~/servers/provider", () => ({ useServers: () => ({ pair: mockPair }) }))
jest.mock("~/push/provider", () => ({ usePush: () => ({ device: mockDevice }) }))

beforeEach(() => {
  mockPair.mockReset()
  jest.mocked(router.dismissTo).mockReset()
})

test("Sign in waits for a link", async () => {
  await render(<Pair />)
  expect(screen.getByTestId("pair")).toBeDisabled()

  await fireEvent.changeText(screen.getByTestId("pairing-link"), BLANK)
  expect(screen.getByTestId("pair")).toBeDisabled()

  await fireEvent.changeText(screen.getByTestId("pairing-link"), LINK)
  expect(screen.getByTestId("pair")).toBeEnabled()
})

test("signing in pairs with the link and goes home", async () => {
  mockPair.mockResolvedValue(undefined)
  await render(<Pair />)

  await fireEvent.changeText(screen.getByTestId("pairing-link"), LINK)
  await fireEvent.press(screen.getByTestId("pair"))

  expect(mockPair).toHaveBeenCalledWith(LINK, expect.any(AbortSignal))
  expect(router.dismissTo).toHaveBeenCalledWith(HOME_ROUTE)
  expect(screen.queryByTestId("pairing-error")).toBeNull()
})

test("a refused link says why and stays on the screen", async () => {
  mockPair.mockRejectedValue(new Error(REFUSAL))
  await render(<Pair />)

  await fireEvent.changeText(screen.getByTestId("pairing-link"), LINK)
  await fireEvent.press(screen.getByTestId("pair"))

  expect(await screen.findByTestId("pairing-error")).toHaveTextContent(REFUSAL)
  expect(router.dismissTo).not.toHaveBeenCalled()
})

test("first run distinguishes LAN setup from Connect and leaves the checklist pending", async () => {
  await render(<Pair />)
  expect(screen.getByLabelText("Server reached: Not yet")).toBeTruthy()
  expect(screen.getByLabelText("Push service accepted the test: Not yet")).toBeTruthy()
  await fireEvent.press(screen.getByText("No server yet?"))
  expect(screen.getByText(/setup --lan IP/)).toBeTruthy()
  expect(screen.getByText(/choose Connect/)).toBeTruthy()
})

test("cancel aborts the pending sign-in and keeps the pairing screen", async () => {
  mockPair.mockImplementation((_link, signal) => new Promise((resolve) => signal?.addEventListener("abort", () => resolve())))
  await render(<Pair />)
  await fireEvent.changeText(screen.getByTestId("pairing-link"), LINK)
  await fireEvent.press(screen.getByTestId("pair"))
  await fireEvent.press(screen.getByText("Cancel"))
  expect(mockPair.mock.calls[0][1]?.aborted).toBe(true)
  expect(screen.getByTestId("pair")).toBeEnabled()
  expect(router.dismissTo).not.toHaveBeenCalled()
})
