import { mock } from "bun:test"
import type { ComponentProps } from "react"

import type { IronCalc } from "@ironcalc/workbook"

type EngineProps = ComponentProps<typeof IronCalc>

/** What the engine was given: the props of each draw, in order, and how many models were freed. */
export const shownEngine: { draws: EngineProps[]; freed: number } = { draws: [], freed: 0 }

/** Stands in for IronCalc, whose wasm the test DOM cannot load: the engine
 * starts at once, a model only counts its frees, and a draw is only recorded. */
void mock.module("@ironcalc/workbook", () => ({
  init: async () => undefined,
  darkThemeVariables: {},
  Model: { fromBytes: () => ({ free: () => void shownEngine.freed++ }) },
  IronCalc: (props: EngineProps) => {
    shownEngine.draws.push(props)
    return <div data-testid="engine" />
  },
}))
