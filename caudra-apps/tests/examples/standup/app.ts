export const meta = {
  name: "standup",
  description: "Keeps today's standup notes and reads the team's status page.",
  tools: {
    add_note: {
      description: "Adds a note to today's standup. Refuses a note already taken today.",
      input: {
        type: "object",
        properties: { text: { type: "string", minLength: 1, maxLength: 280 } },
        required: ["text"],
        additionalProperties: false,
      },
      output: {
        type: "object",
        properties: { count: { type: "integer" } },
        required: ["count"],
      },
    },
    notes: {
      description: "Lists today's notes.",
      input: { type: "object", additionalProperties: false },
      read_only: true,
    },
    status: {
      description: "Reads the status page and says whether every service is up.",
      input: { type: "object", additionalProperties: false },
      read_only: true,
    },
  },
  uses: { http: ["https://status.example.com"] },
};

const MAX_NOTES = 20;

type Note = { text: string; at: number };

function todayKey(ctx: AppContext): string {
  return `notes/${new Date(ctx.now()).toISOString().slice(0, 10)}`;
}

export async function add_note(input: { text: string }, ctx: AppContext) {
  const key = todayKey(ctx);
  const notes = (await ctx.state.get<Note[]>(key)) ?? [];
  const text = input.text.trim();
  if (notes.some((note) => note.text === text)) {
    throw new Error(`today already has the note "${text}"`);
  }
  if (notes.length >= MAX_NOTES) {
    throw new Error(`today already has ${MAX_NOTES} notes`);
  }
  notes.push({ text, at: ctx.now() });
  await ctx.state.put(key, notes);
  ctx.log("added", text);
  return { count: notes.length };
}

export async function notes(_input: {}, ctx: AppContext) {
  return (await ctx.state.get<Note[]>(todayKey(ctx))) ?? [];
}

export async function status(_input: {}, ctx: AppContext) {
  const response = await ctx.http({
    url: "https://status.example.com/api/summary",
    query: { format: "json" },
  });
  if (response.status !== 200) {
    throw new Error(`the status page answered ${response.status}`);
  }
  const services: { name: string; up: boolean }[] = response.json.services;
  return {
    up: services.every((service) => service.up),
    down: services.filter((service) => !service.up).map((service) => service.name),
  };
}
