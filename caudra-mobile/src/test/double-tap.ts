import { act, type screen } from "@testing-library/react-native"

/** Deliver both presses to the native button before React commits the first update.
 * fireEvent wraps each press in its own asynchronous act scope. */
export function doubleTap(button: ReturnType<typeof screen.getByRole>) {
  return act(() => {
    button.props.onClick()
    button.props.onClick()
  })
}
