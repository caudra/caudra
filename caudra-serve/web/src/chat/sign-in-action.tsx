import { Link } from "@tanstack/react-router"

import type { SignInRefusal } from "@/acp/meta"
import { sessionNode } from "@/chat/machine/selectors"
import { OPEN_PROVIDERS, SEND_AGAIN } from "@/hub-provider-accounts/text"
import { SELF_NODE } from "@/lib/node"
import { useApp } from "@/store"
import { Button } from "#web/components/ui/button"
import { SignInAgainDialog } from "#web/hub-provider-accounts/login-dialog"

/** Signs in again to the account a turn was refused with, where that account is stored: on the hub for one it lends,
 * else on the session's own node. */
export default function SignInAction({ refused: { account }, sessionId }: { refused: SignInRefusal; sessionId: string }) {
  const node = useApp((state) => sessionNode(state, sessionId))
  if (account === null) {
    return (
      <Button asChild size="sm" variant="outline" className="pointer-coarse:min-h-11" data-testid="open-providers">
        {node === SELF_NODE ? <Link to="/hub/providers">{OPEN_PROVIDERS}</Link> : <Link to="/nodes/$node/providers" params={{ node }}>{OPEN_PROVIDERS}</Link>}
      </Button>
    )
  }
  if (!account.renewable) return null
  const { provider, name, hubName } = account
  return <SignInAgainDialog account={hubName === undefined ? { node, provider, account: name } : { node: SELF_NODE, provider, account: hubName }} prominent next={SEND_AGAIN} />
}
