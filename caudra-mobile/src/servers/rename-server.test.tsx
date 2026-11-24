import { beforeEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"

import type { ServerRecord } from "~/servers/registry"
import { ON_THIS_PHONE, RenameServer, SERVER_NAME_LABEL, USE_SERVERS_NAME } from "~/servers/rename-server"

const CONNECT = "https://abc.quiet-otter.eu.d.caudra.net"
const MACHINE = "workstation"
const CHOSEN = "Desk"
const SERVER: ServerRecord = { id: "server", name: new URL(CONNECT).host, hostName: MACHINE, addresses: [{ kind: "connect", url: CONNECT }], lastWorking: CONNECT }

const onRename = jest.fn<(label: string | null) => void>()
const onClose = jest.fn<() => void>()

jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
beforeEach(() => { jest.clearAllMocks() })

async function show(server: ServerRecord) {
  await render(<RenameServer server={server} onRename={onRename} onClose={onClose} />)
}

test("Save names the server with the trimmed text and closes the sheet", async () => {
  await show(SERVER)
  expect(screen.getByLabelText(SERVER_NAME_LABEL)).toHaveDisplayValue(MACHINE)
  expect(screen.getByText(ON_THIS_PHONE)).toBeOnTheScreen()

  await fireEvent.changeText(screen.getByTestId("server-name-input"), `  ${CHOSEN} `)
  await fireEvent.press(screen.getByTestId("server-name-save"))

  expect(onRename).toHaveBeenCalledWith(CHOSEN)
  expect(onClose).toHaveBeenCalled()
})

test.each([
  ["empty", " "],
  ["unchanged", MACHINE],
])("Save is off while the name is %s", async (_, text) => {
  await show(SERVER)
  await fireEvent.changeText(screen.getByTestId("server-name-input"), text)

  expect(screen.getByTestId("server-name-save")).toBeDisabled()
})

test("Use the server's name drops the name chosen on this phone, and shows only once one was chosen", async () => {
  await show(SERVER)
  expect(screen.queryByTestId("server-name-reset")).toBeNull()

  await show({ ...SERVER, label: CHOSEN })
  await fireEvent.press(screen.getByText(USE_SERVERS_NAME))

  expect(onRename).toHaveBeenCalledWith(null)
  expect(onClose).toHaveBeenCalled()
})
