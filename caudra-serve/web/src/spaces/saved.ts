import { useContext, useState } from "react"
import { useRouter } from "@tanstack/react-router"
import { toast } from "sonner"

import { undoToast } from "#web/lib/toast"
import { nextSearch } from "#web/spaces/search"
import { OVERVIEW, spaceAddress } from "#web/spaces/space-pages"
import { Refused } from "@/lib/api"
import { GONE, type SpaceEdit, type Written } from "@/spaces/api"
import { SPACE_GONE } from "@/spaces/text"
import { failureText, StoreContext } from "@/store"

/** Says what was saved. A change that can be undone offers it, which asks first, on the page of a space that is open or
 * else on the overview. */
export function useSaidSaved(): (text: string, change: number | null) => void {
  const router = useRouter()
  return (text, change) => {
    if (change === null) toast.success(text)
    else undoToast(text, () => router.navigate({ to: spaceAddress(router.latestLocation.pathname) === null ? OVERVIEW : ".", search: (previous: Record<string, unknown>) => nextSearch(previous, { undo: change }) }))
  }
}

/** Why an edit failed, or null when the user has to sign in again. */
export function editFailure(error: unknown, checkSignIn: () => Promise<void>): string | null {
  return error instanceof Refused && error.status === GONE ? SPACE_GONE : failureText(error, checkSignIn)
}

/** Saves an edit that asks nothing first, and says so or why the server refused it. */
export function useSaveNow(): { saving: boolean; saveNow: (edit: SpaceEdit, saved: string) => Promise<void> } {
  const store = useContext(StoreContext)!
  const said = useSaidSaved()
  const [saving, setSaving] = useState(false)
  const saveNow = async (edit: SpaceEdit, saved: string) => {
    const { spaces, spacesClient, refreshSpaces, refresh } = store.getState()
    if (spaces === null) return
    setSaving(true)
    let written: Written | null = null
    try {
      written = await spacesClient.write(edit, { revision: spaces.revision, preview: false })
    } catch (error) {
      const message = editFailure(error, refresh)
      if (message !== null) toast.error(message)
    }
    await refreshSpaces()
    setSaving(false)
    if (written !== null) said(saved, written.change)
  }
  return { saving, saveNow }
}
