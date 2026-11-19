import { expect, test } from "@jest/globals"
import { render, screen } from "@testing-library/react-native"

import type { Attention } from "@/sessions/organization"
import { SessionGlyph } from "~/sessions/session-glyph"

test.each<[Attention | null, boolean, string | null]>([
  ["approval", true, "session-glyph-approval"],
  ["working", false, "session-glyph-working"],
  [null, true, "session-pinned"],
  [null, false, null],
])("attention %s, pinned %s, shows %s", async (pill, pinned, testID) => {
  await render(<SessionGlyph pill={pill} pinned={pinned} />)
  if (testID === null) expect(screen.toJSON()).toBeNull()
  else expect(screen.getByTestId(testID, { includeHiddenElements: true })).toBeOnTheScreen()
})
