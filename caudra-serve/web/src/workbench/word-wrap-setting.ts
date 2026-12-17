import { toggleSetting } from "#web/lib/toggle-setting"

export const WORD_WRAP_KEY = "caudra-editor-word-wrap"

/** Whether editors, diffs and the chat's code blocks wrap long lines, off unless this browser
 * turned it on, and its setter, which every one of them follows at once. */
export const useWordWrap = toggleSetting(WORD_WRAP_KEY, { on: "on", off: "off", fallback: false })
