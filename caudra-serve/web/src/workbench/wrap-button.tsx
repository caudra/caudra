import { EDITOR_KEYS } from "#web/lib/keybindings"
import { useWordWrap } from "./word-wrap-setting"

export const WRAP = "Wrap"

/** Turns word wrap on or off in every editor, as its key does. */
export function WrapButton() {
  const [wrap, setWrap] = useWordWrap()
  return <button className="wb-action" aria-pressed={wrap} title={`Toggle word wrap (${EDITOR_KEYS.wordWrap})`} onClick={() => setWrap(!wrap)}>{WRAP}</button>
}
