import { Notice } from "#web/components/surfaces/notice"
import { EnvNotices, EnvSections } from "#web/env/env-sections"
import { ENV_UNSUPPORTED, LOADING_ENV, NODE_ENV_DETAIL } from "@/env/text"
import { useNodeEnv, type NodeEnv } from "@/headless/use-node-env"
import type { NodeId } from "@/lib/node"

/** `env` as the page shows it while it loads, once a node turned it down, and once read. */
export function NodeEnvBody({ env, node }: { env: NodeEnv; node: NodeId }) {
  const { view } = env
  return (
    <div className="flex flex-col gap-3" data-testid="node-env">
      <EnvNotices env={env} />
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_ENV}</p>}
      {view.state === "unsupported" && <Notice tone="info" data-testid="env-unsupported">{ENV_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="env-unreadable">{view.message}</Notice>}
      {view.state === "ready" && <EnvSections env={env} node={node} report={view.reply} />}
    </div>
  )
}

export function NodeEnvPage({ node }: { node: NodeId }) {
  const env = useNodeEnv(node)
  return (
    <div className="flex flex-col gap-3">
      <p className="text-sm text-muted-foreground">{NODE_ENV_DETAIL}</p>
      <NodeEnvBody env={env} node={node} />
    </div>
  )
}
