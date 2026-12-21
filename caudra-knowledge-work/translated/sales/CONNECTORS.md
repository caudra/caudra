<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Sales tools

## How tool references work

The sales skills are **tool-agnostic**. They name categories in plain words (the CRM, chat, email, the calendar, call transcripts) rather than specific products. Any connected tool in the category can work. A Jira Cloud project tracker can come through `integrations` in `code` without an MCP server. See `knowledge-work/caudra/tools.md` to check what is available and how to connect a tool.

Every skill also works with nothing connected: attach an export, name its path, or paste notes, and the skill works from that. `docs.read` in `code` reads `.docx` proposals and `.pptx` decks with their speaker notes, and `sheet` reads `.xlsx` exports.

## Examples by category

| Category | Example tools | Other options |
|----------|-----------------|---------------|
| CRM | HubSpot, Salesforce\*, Close, Monday | Pipedrive, Attio, Zoho CRM, Copper |
| Email | Gmail, Microsoft 365 (Outlook)\* |  |
| Calendar | Google Calendar, Calendly, Microsoft 365 (Outlook)\* |  |
| Chat | Slack, Microsoft 365 (Teams)\* |  |
| Docs and knowledge base | Google Drive, Notion, Atlassian (Confluence), Microsoft 365 (SharePoint)\* | Box, Dropbox, Guru |
| Conversation intelligence | Gong, Fireflies, Zoom, Otter.ai | Granola, Fathom, Chorus |
| Data enrichment | Clay, ZoomInfo, Apollo, Lusha, Crunchbase | Clearbit |
| Sales engagement | Outreach, Apollo | Salesloft |
| Competitive intelligence | Similarweb | Crayon, Klue |
| Project tracker | Atlassian (Jira) | Linear, Asana |

## Salesforce and Microsoft 365

**Salesforce and Microsoft 365 (marked \* above) may need an admin's consent in the product before people can sign in. For Salesforce, that includes setting up your org's Salesforce app.**

Once connected, the skills use them the same way as any other tool in their category.

## Permissions

Caudra's permission rules decide whether each tool call runs, asks the user, or is refused. The skills never go beyond those settings. See the README for recommended settings for scheduled runs.
