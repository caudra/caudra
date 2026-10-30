const environment = await host.environment({ includeVersions: true });
const sessions = await history.sessions({ scope: "project", limit: 5 });
const page = await history.search("automation replay", { limit: 12 });
const matches = page.matches;
const snippets = matches.map(match => match.text.slice(0, 120));
const titles = sessions.map(session => session.title);
const total = snippets.length;
const first = snippets.at(0);
const tools = await mcp.search("read issues", { limit: 4 });
const servers = await mcp.servers();
const selected = tools.find(tool => tool.readOnly);
const definitions = await workflow.list();
const automations = await automation.list();
const armed = automations.filter(item => item.armed);
const ranks = await decisions.rerank("replay bugs", snippets, { topK: 3 });
const indices = ranks.map(rank => rank.index);
const scores = ranks.map(rank => rank.score.toFixed(2));
const answer = await decisions.decide({ snippets }, [{
  name: "relevant",
  type: "predicate",
  instructions: "Do these snippets discuss deterministic replay?"
}]);
const accepted = answer.byName.relevant;
const previous = load<string[]>("lastTitles");
const combined = titles.join("; ");
const summary = { total, first, indices, scores, accepted, combined };
store("lastTitles", titles);
store("summary", summary);
const description = help("history.search");
const os = environment.os.toLowerCase();
const commandNames = environment.commands.map(command => command.name);
const runNames = definitions.map(definition => definition.id);
const armedNames = armed.map(item => item.name);
const serverNames = servers.map(server => server.name);
const capability = await image.capabilities();
const imageSizes = capability.sizes;
const metadata = { os, commandNames, runNames, armedNames, serverNames };
const count: number = "two";
const invalid = await history.search(42, { limit: 2 });
const details = { description, previous, selected, imageSizes };
if (total > 0) {
  store("metadata", metadata);
  store("details", details);
}
const result = { summary, metadata, details, count, invalid };
return result;
