export const meta = {
    name: "status-desk",
    description: "Answer status questions from other sessions without a model turn, and pass every other direct message to the model",
    triggers: [{ kind: "message_received", audiences: ["direct"], consume: true }],
    limits: { max_per_hour: 30 },
    messaging: { reply: true },
};
if (event.sender === null) release("a script cannot take a reply");
if (event.text.trim().toLowerCase().oneOf(["status", "status?"]) === null) release("not a status question");
const s = event.session;
const goal = s.goal?.condition ?? "none";
await reply(`${s.name} (${s.title}) is ${s.status}. Goal: ${goal}.`);
