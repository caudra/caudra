import { toggleSetting } from "#web/lib/toggle-setting"

export const CODE_FORMAT_KEY = "caudra-code-format"

/** Whether the chat lays out the commands and snippets calls run for reading, on unless this
 * browser turned it off, and its setter, which every one of them follows at once. */
export const useCodeFormat = toggleSetting(CODE_FORMAT_KEY, { on: "on", off: "off", fallback: true })
