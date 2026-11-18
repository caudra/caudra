import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"

import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const GLYPH = "glyph"
const LABEL = "Choose model"
const HINT = "Opens available models"
const MODEL = "Local model"

test("a decorative glyph renders at the requested size but is hidden from assistive technology", async () => {
  await render(<Icon icon={icons.model} size="lg" testID={GLYPH} />)
  const svg = screen.getByTestId(GLYPH, { includeHiddenElements: true })
  expect(svg).toHaveStyle({ width: 24, height: 24 })
  expect(svg).toHaveProp("accessible", false)
  expect(svg).toHaveProp("importantForAccessibility", "no")
  expect(screen.queryByTestId(GLYPH)).toBeNull()
})

test("an icon-only action is named and only fires while enabled", async () => {
  const onPress = jest.fn()
  const props = { icon: icons.model, label: LABEL, hint: HINT, onPress }
  await render(<IconButton {...props} />)
  const button = () => screen.getByRole("button", { name: LABEL })
  expect(button()).toHaveProp("accessibilityHint", HINT)
  await fireEvent.press(button())
  await screen.rerender(<IconButton {...props} disabled />)
  expect(button()).toBeDisabled()
  await fireEvent.press(button())
  expect(onPress).toHaveBeenCalledTimes(1)
})

test("a toolbar chip can show the current value without changing its accessible label", async () => {
  await render(<IconButton icon={icons.model} label={LABEL} chipLabel={MODEL} chevron onPress={jest.fn()} />)
  expect(screen.getByRole("button", { name: LABEL })).toBeOnTheScreen()
  expect(screen.getByText(MODEL)).toBeOnTheScreen()
})
