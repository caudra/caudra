import { toggleSetting } from "#web/lib/toggle-setting"

/** Whether the Files panel shows Caudra's own directories rather than the project's files. */
export const useCaudraFilesView = toggleSetting("caudra-files-view", { on: "caudra", off: "project", fallback: false })
