import { useMinimap } from "./minimap-setting"

export const MINIMAP = "Minimap"

/** Turns the minimap off or on in every editor and diff. */
export function MinimapButton() {
  const [shown, setShown] = useMinimap()
  return <button className="wb-action wb-minimap-toggle" aria-pressed={shown} onClick={() => setShown(!shown)}>{MINIMAP}</button>
}
