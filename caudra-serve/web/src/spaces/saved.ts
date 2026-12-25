import { useState } from "react"
import { useRouter } from "@tanstack/react-router"
import { toast } from "sonner"

import { undoToast } from "#web/lib/toast"
import { nextSearch, SPACES_PAGE } from "#web/spaces/search"
import type { SpaceEdit, Written } from "@/spaces/api"
import { failureText, useApp } from "@/store"

/** Says what was saved. A change that can be undone offers it, which asks on the Spaces page first. */
export function useSaidSaved(): (text: string, change: number | null) => void {
  const router = useRouter()
  return (text, change) => {
    if (change === null) toast.success(text)
    else undoToast(text, () => router.navigate({ to: SPACES_PAGE, search: (previous) => nextSearch(previous, { undo: change }) }))
  }
}

/** Saves an edit that asks nothing first, and says so or why the server refused it. */
export function useSaveNow(): { saving: boolean; saveNow: (edit: SpaceEdit, saved: string) => Promise<void> } {
  const client = useApp((state) => state.spacesClient)
  const revision = useApp((state) => state.spaces?.revision)
  const reread = useApp((state) => state.refreshSpaces)
  const checkSignIn = useApp((state) => state.refresh)
  const said = useSaidSaved()
  const [saving, setSaving] = useState(false)
  const saveNow = async (edit: SpaceEdit, saved: string) => {
    if (revision === undefined) return
    setSaving(true)
    let written: Written | null = null
    try {
      written = await client.write(edit, { revision, preview: false })
    } catch (error) {
      const message = failureText(error, checkSignIn)
      if (message !== null) toast.error(message)
    }
    await reread()
    setSaving(false)
    if (written !== null) said(saved, written.change)
  }
  return { saving, saveNow }
}
