import { toggleSetting } from "#web/lib/toggle-setting"

/** Whether the Files panel shows Caudra's own directories rather than the project's files. */
export const useCaudraFilesView = toggleSetting("caudra-files-view", { on: "caudra", off: "project", fallback: false })
/** Whether the Files tree lists the notes files beside the files they annotate. */
export const useNotesFilesShown = toggleSetting("caudra-files-notes", { on: "shown", off: "hidden", fallback: false })
