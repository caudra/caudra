import { useState } from "react"
import { Link } from "@tanstack/react-router"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { problemAt, ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import { SPACES_PAGE } from "#web/spaces/search"
import type { LimitEdit, Written } from "@/spaces/api"
import { spaceOf } from "@/spaces/model"
import { FOR_EVERY_SESSION, limitWords, type ItemWords } from "@/spaces/text"
import { useApp } from "@/store"

/** The field the server names when other entries of the list still allow a tool that is to be blocked. */
const TOOLS_FIELD = "limits.tools"

/** Asks before `edit` allows or blocks one thing in a space. It names the space as it is called now, and falls back to the
 * `words` of the caller once the space is gone. `close` gets what was saved, or nothing when the user leaves it. */
export function AllowDialog({ edit, words, close }: { edit: LimitEdit; words: ItemWords; close: (written?: Written) => void }) {
  const said = useSaidSaved()
  const view = useApp(({ spaces }) => spaces)
  const space = view && spaceOf(view, edit.id)
  const { item, title, action, link, warning, saved, unchanged } = view && space ? limitWords(view, space, edit) : words
  const now = space && { path: space.path, limits: space.limits }
  const [opened] = useState(now)
  // A space that is gone has nothing changed to review. The answer to the preview says that it is gone.
  const review = useReviewedEdit(edit, ({ change }) => said(change === null ? unchanged : saved, change), close, now ?? opened)
  const problem = problemAt(review, TOOLS_FIELD)
  return (
    <ReviewedDialog title={title} detail={FOR_EVERY_SESSION} action={action} review={review} harmless={edit.kind === "allow"} item={item} fields={[TOOLS_FIELD]} close={() => close()} testId="space-allow">
      {problem !== null ? (
        <Notice
          tone="danger"
          role="alert"
          data-testid="space-allow-problem"
          action={
            <Button asChild size="sm" variant="outline" className="max-w-full pointer-coarse:min-h-11">
              <Link to={SPACES_PAGE} search={{ space: edit.id, edit: "tools" }} title={link} onClick={() => close()}>
                <span className="truncate">{link}</span>
              </Link>
            </Button>
          }
        >
          {problem}
        </Notice>
      ) : warning && <Notice tone="warning" data-testid="space-allow-warning">{warning}</Notice>}
    </ReviewedDialog>
  )
}
