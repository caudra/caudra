import { toggleSetting } from "#web/lib/toggle-setting"

export const MINIMAP_KEY = "caudra-editor-minimap"

/** Whether editors show their minimap, on unless this browser turned it off, and its setter,
 * which every editor follows at once. */
export const useMinimap = toggleSetting(MINIMAP_KEY, { on: "on", off: "off", fallback: true })
