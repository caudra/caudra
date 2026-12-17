import { toggleSetting } from "#web/lib/toggle-setting"

export const COMMAND_FORMAT_KEY = "caudra-command-format"

/** Whether the chat lays out the shell commands calls run for reading, on unless this browser
 * turned it off, and its setter, which every command follows at once. */
export const useCommandFormat = toggleSetting(COMMAND_FORMAT_KEY, { on: "on", off: "off", fallback: true })
