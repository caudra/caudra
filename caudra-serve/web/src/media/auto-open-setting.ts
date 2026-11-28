import { toggleSetting } from "#web/lib/toggle-setting"

export const ARTIFACTS_AUTO_OPEN_KEY = "caudra-artifacts-auto-open"
/** Whether an artifact the agent makes opens the Artifacts panel beside the chat. */
export const useArtifactsAutoOpen = toggleSetting(ARTIFACTS_AUTO_OPEN_KEY, { on: "on", off: "off", fallback: true })
