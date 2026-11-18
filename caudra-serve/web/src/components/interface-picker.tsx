import { useState } from "react"

import {
  interfaceLabel,
  PAIR_INTERFACE_KEY,
  pairInterfaceSchema,
  pickInterface,
  type PairInterface,
} from "@/lib/pair-interface"

export const INTERFACE_LABEL = "Interface"

const SELECT = "h-11 w-full min-w-0 rounded-md border bg-background px-3 text-base sm:text-sm"

function rememberedInterface(): PairInterface | null {
  try {
    const stored = localStorage.getItem(PAIR_INTERFACE_KEY)
    return stored === null ? null : pairInterfaceSchema.parse(JSON.parse(stored))
  } catch {
    return null
  }
}

/** Keeps `choice` for the next pairing, unless browser storage refuses. */
function rememberInterface(choice: PairInterface) {
  try {
    localStorage.setItem(PAIR_INTERFACE_KEY, JSON.stringify({ interface: choice.interface, address: choice.address }))
  } catch {}
}

/** The index of the choice to show, starting at the one this browser last
 * picked, and its setter, which remembers the pick. */
export function useChosenInterface(choices: PairInterface[]): [number, (index: number) => void] {
  const [picked, setPicked] = useState(rememberedInterface)
  const choose = (index: number) => {
    rememberInterface(choices[index])
    setPicked(choices[index])
  }
  return [pickInterface(choices, picked), choose]
}

/** Picks the interface to pair at, by name and address. */
export function InterfacePicker({
  choices,
  chosen,
  onChoose,
}: {
  choices: PairInterface[]
  chosen: number
  onChoose: (index: number) => void
}) {
  if (choices.length === 1) {
    return (
      <p className="font-mono text-sm" data-testid="pair-interface">
        {interfaceLabel(choices[0])}
      </p>
    )
  }
  return (
    <label className="flex flex-col gap-1 text-sm">
      {INTERFACE_LABEL}
      <select
        aria-label={INTERFACE_LABEL}
        className={SELECT}
        value={chosen}
        onChange={(event) => onChoose(Number(event.target.value))}
        data-testid="pair-interface"
      >
        {choices.map((choice, index) => (
          <option key={choice.address} value={index}>
            {interfaceLabel(choice)}
          </option>
        ))}
      </select>
    </label>
  )
}
