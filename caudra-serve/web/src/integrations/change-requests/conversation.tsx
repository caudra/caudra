import { ExternalLink, IntegrationMarkdown, PersonLabel } from "../parts"
import type { ChangeRequestDetail } from "@/integrations/schema"
import { conversationItems } from "./model"
import { CommentContent, Description, SubjectReactions } from "./editing"

export function Conversation({ request }: { request: ChangeRequestDetail }) {
  return <div className="space-y-5">
    <Description detail={request} />
    {conversationItems(request.comments_list, request.reviews).map(item => <article key={item.id} className="space-y-2 rounded-md border p-3">
      <header className="flex flex-wrap items-center gap-2 text-sm">
        <PersonLabel person={item.value.author} />
        {item.kind === "review" && <span>{item.value.state.replaceAll("_", " ")}</span>}
        {item.time && <time dateTime={item.time} className="text-xs text-muted-foreground">{new Date(item.time).toLocaleString()}</time>}
        {item.kind === "comment" && item.value.url && <ExternalLink url={item.value.url}>Open comment</ExternalLink>}
      </header>
      {item.kind === "comment" ? <CommentContent comment={item.value} /> : <><IntegrationMarkdown text={item.value.body} /><SubjectReactions subject={item.value.id} groups={item.value.reactions} /></>}
    </article>)}
  </div>
}
