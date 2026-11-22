import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen, within } from "@testing-library/react-native"
import { Alert } from "react-native"

import { ActionMenu } from "~/ui/action-menu"
import { Button } from "~/ui/button"
import { ChoiceRow } from "~/ui/choice-row"
import { confirmAction } from "~/ui/confirm-action"
import { DetailRow } from "~/ui/detail-row"
import { EmptyState } from "~/ui/empty-state"
import { icons } from "~/ui/icons"
import { ListRow } from "~/ui/list-row"
import { Notice } from "~/ui/notice"
import { StatusPill } from "~/ui/status-pill"

jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)

const DEVICE = "Phone"
const MORE = "More device actions"
const RUNNING = "Running"
const RETRY = "Try again"
const OFFLINE = "Server offline"
const EMPTY = "No sessions"
const DELETE = "Delete"

test("a row and its menu have independent press targets, and its status is readable", async () => {
  const open = jest.fn()
  const more = jest.fn()
  await render(<ListRow icon={icons.devices} title={DEVICE} pills={<StatusPill live label={RUNNING} />} testID="device" onPress={open} menu={{ label: MORE, onPress: more }} />)
  expect(within(screen.getByTestId("device")).getByText(RUNNING)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: MORE }))
  expect(open).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByTestId("device"))
  expect(open).toHaveBeenCalledTimes(1)
  expect(more).toHaveBeenCalledTimes(1)
})

test("a notice announces the problem and keeps its busy retry action disabled", async () => {
  const retry = jest.fn()
  await render(<Notice text={OFFLINE} tone="warning" action={<Button label={RETRY} onPress={retry} busy />} />)
  expect(screen.getByText(OFFLINE)).toHaveProp("accessibilityLiveRegion", "polite")
  const button = screen.getByRole("button", { name: RETRY, busy: true })
  expect(button).toBeDisabled()
  await fireEvent.press(button)
  expect(retry).not.toHaveBeenCalled()
})

test("an empty state offers its recovery action", async () => {
  const retry = jest.fn()
  await render(<EmptyState icon={icons.inbox} text={EMPTY} action={<Button label={RETRY} onPress={retry} />} />)
  expect(screen.getByText(EMPTY)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: RETRY }))
  expect(retry).toHaveBeenCalledTimes(1)
})

test("detail values can be selected", async () => {
  await render(<DetailRow label="Device" value={DEVICE} />)
  expect(screen.getByText(DEVICE)).toHaveProp("selectable", true)
})

test("the current choice is announced as checked", async () => {
  const choose = jest.fn()
  await render(<ChoiceRow label={DEVICE} selected onPress={choose} />)
  await fireEvent.press(screen.getByRole("radio", { name: DEVICE, checked: true }))
  expect(choose).toHaveBeenCalledTimes(1)
})

test("choosing an action closes its menu and invokes only that action", async () => {
  const close = jest.fn()
  const remove = jest.fn()
  const retry = jest.fn()
  await render(<ActionMenu title={DEVICE} visible testID="actions" onClose={close} actions={[
    { title: DELETE, icon: icons.delete, onPress: remove }, { title: RETRY, icon: icons.refresh, onPress: retry, disabled: true },
  ]} />)
  const sheet = within(screen.getByTestId("actions"))
  await fireEvent.press(sheet.getByRole("button", { name: RETRY }))
  expect(close).not.toHaveBeenCalled()
  await fireEvent.press(sheet.getByRole("button", { name: DELETE }))
  expect(close).toHaveBeenCalledTimes(1)
  expect(remove).toHaveBeenCalledTimes(1)
  expect(retry).not.toHaveBeenCalled()
})

test("confirmation leaves the destructive action to the native dialog", () => {
  const alert = jest.spyOn(Alert, "alert").mockImplementation(() => {})
  const remove = jest.fn()
  try {
    confirmAction(DELETE, DEVICE, DELETE, remove)
    const buttons = alert.mock.calls[0][2]!
    expect(buttons.map(button => button.style)).toEqual(["cancel", "destructive"])
    expect(remove).not.toHaveBeenCalled()
    buttons[1].onPress?.()
    expect(remove).toHaveBeenCalledTimes(1)
  } finally {
    alert.mockRestore()
  }
})
