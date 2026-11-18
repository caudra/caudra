import { beforeEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"

import Pair from "~/app/pair"
import { HOME_ROUTE } from "~/navigation/routes"
import type { Servers } from "~/servers/provider"

const LINK = "https://caudra.test/#code=abc"
const BLANK = "   "
const REFUSAL = "This sign-in link has expired"

const mockPair = jest.fn<Servers["pair"]>()

jest.mock("expo-router", () => ({ Stack: { Screen: () => null }, router: { dismissTo: jest.fn() } }))
jest.mock("~/servers/provider", () => ({ useServers: () => ({ pair: mockPair }) }))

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

  expect(mockPair).toHaveBeenCalledWith(LINK)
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
