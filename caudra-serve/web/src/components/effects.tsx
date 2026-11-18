import { useEffect } from "react"

import { choiceSetting } from "#web/lib/choice-setting"
import { pageGpu, type Gpu } from "#web/lib/gpu"

export const EFFECTS = [
  ["auto", "Auto"],
  ["full", "Full"],
  ["reduced", "Reduced"],
] as const
export type Effects = (typeof EFFECTS)[number][0]
export const EFFECTS_KEY = "caudra-effects"
/** The page attribute `index.css` drops blurs and animations under. */
export const REDUCED_EFFECTS = "data-reduced-effects"
const LESS_TRANSPARENCY = "(prefers-reduced-transparency: reduce)"

const effects = choiceSetting<Effects>(
  EFFECTS_KEY,
  EFFECTS.map(([value]) => value),
  "auto"
)

export const setEffects = effects.set
export const useEffects = effects.use

/** Whether `chosen` drops blurs and animations. Auto does where the browser draws without a GPU,
 * so each frame of a blur is painted on the CPU, or where the system asks for less transparency.
 * `gpu` is checked only for Auto. */
export function reducesEffects(chosen: Effects, gpu: () => Gpu, lessTransparency: boolean): boolean {
  return chosen === "reduced" || (chosen === "auto" && (lessTransparency || gpu() !== "hardware"))
}

/** Marks the page with the chosen effects, following the system's transparency setting while
 * the choice is Auto. */
export function useAppliedEffects() {
  const chosen = useEffects()
  useEffect(() => {
    const transparency = matchMedia(LESS_TRANSPARENCY)
    const apply = () =>
      document.documentElement.toggleAttribute(REDUCED_EFFECTS, reducesEffects(chosen, pageGpu, transparency.matches))
    apply()
    transparency.addEventListener("change", apply)
    return () => transparency.removeEventListener("change", apply)
  }, [chosen])
}
