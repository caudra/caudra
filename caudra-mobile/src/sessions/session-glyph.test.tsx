import { expect, test } from "@jest/globals"
import { render, screen } from "@testing-library/react-native"

import type { AgentMode } from "@/events/stream"
import type { Attention } from "@/sessions/organization"
import { SessionGlyph } from "~/sessions/session-glyph"

test.each<[Attention | null, boolean, AgentMode | undefined, string | null]>([
  ["approval", true, undefined, "session-glyph-approval"],
  ["working", false, undefined, "session-glyph-working-build"],
  ["working", false, "plan", "session-glyph-working-plan"],
  [null, true, undefined, "session-pinned"],
  [null, false, undefined, null],
])("attention %s, pinned %s, mode %s, shows %s", async (pill, pinned, mode, testID) => {
  await render(<SessionGlyph pill={pill} pinned={pinned} mode={mode} />)
  if (testID === null) expect(screen.toJSON()).toBeNull()
  else expect(screen.getByTestId(testID, { includeHiddenElements: true })).toBeOnTheScreen()
})
