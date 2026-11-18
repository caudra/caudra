import { useEffect } from "react"
import { activeTab } from "@/center/model"
import { dispatchKey, editorContext, keyContext } from "#web/lib/keybindings"
import { useApp } from "@/store"

export function useIntelKeys() {
  const tab = useApp(state => state.center.tabs[activeTab(state.center)])
  const panel = useApp(state => state.intelPanel)
  const setPanel = useApp(state => state.setIntelPanel)
  useEffect(() => {
    const handle = (event: KeyboardEvent) => dispatchKey(event, [{
      id: "problems", keys: "mod+shift+m", label: "Toggle Problems", when: editorContext,
      run: () => {
        if (panel) setPanel(null)
        else if (tab?.kind === "file") setPanel({ kind: "problems", worktree: tab })
      },
    }], keyContext(event.target, true), /Mac|iPhone|iPad/.test(navigator.platform))
    window.addEventListener("keydown", handle, true)
    return () => window.removeEventListener("keydown", handle, true)
  }, [tab, panel, setPanel])
}
