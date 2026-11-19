import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"

import type { PermissionAsk } from "@/headless/asks"
import { PermissionCard } from "~/asks/permission"

const ask: PermissionAsk = {
  kind: "permission", requestId: 12,
  toolCall: { toolCallId: "call", title: "Run shell", rawInput: { command: "pwd", workdir: "/repo" }, _meta: { caudra: { permissionTool: "shell", permissionTargets: [{ access: "execute", kind: "command", target: "pwd", attributes: { workdir: "/repo" } }] } }, content: [{ type: "content", content: { type: "text", text: 'Permission scopes:\n["pwd"]' } }] },
  options: [
    { kind: "allow_once", optionId: "once", name: "Allow once" },
    { kind: "allow_always", optionId: "conversation", name: "Allow exact call for conversation" },
  ],
}

test("a lasting grant needs confirmation for the same live call", async () => {
  const answer = jest.fn()
  const view = await render(<PermissionCard ask={ask} answer={answer} asker="worker" />)
  expect(screen.getByText("Requested by worker")).toBeTruthy()
  expect(screen.getByText(/"workdir": "\/repo"/)).toBeTruthy()
  const name = ask.options[1].name
  await fireEvent.press(screen.getByText(name))
  expect(answer).not.toHaveBeenCalled()
  await view.rerender(<PermissionCard ask={{ ...ask, requestId: 13 }} answer={answer} asker="worker" />)
  expect(screen.queryByText(`Confirm: ${name}`)).toBeNull()
  await fireEvent.press(screen.getByText(name))
  await fireEvent.press(screen.getByText(`Confirm: ${name}`))
  expect(answer).toHaveBeenCalledWith(13, { outcome: { outcome: "selected", optionId: "conversation" } })
})

test.each([{ ...ask, replaced: true }, { ...ask, toolCall: { ...ask.toolCall, _meta: {} } }, { ...ask, toolCall: { ...ask.toolCall, rawInput: { command: "pwd\u200b" } } }])("an incomplete scope offers only denial", async (incomplete) => {
  const answer = jest.fn()
  await render(<PermissionCard ask={incomplete} answer={answer} asker="the root agent" />)
  expect(screen.queryByText("Allow once")).toBeNull()
  expect(screen.queryByText(ask.options[1].name)).toBeNull()
  await fireEvent.press(screen.getByText("Deny"))
  expect(answer).toHaveBeenCalledWith(ask.requestId, { outcome: { outcome: "cancelled" } })
})
