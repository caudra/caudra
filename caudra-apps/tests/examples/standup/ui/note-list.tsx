export type Note = { text: string; at: number };

export function NoteList({ notes }: { notes: Note[] | null }) {
  if (notes === null) {
    return <p className="text-sm">Loading…</p>;
  }
  if (notes.length === 0) {
    return <p className="text-sm">No notes yet today.</p>;
  }
  return (
    <ul className="flex flex-col gap-2">
      {notes.map((note) => (
        <li key={note.at}>{note.text}</li>
      ))}
    </ul>
  );
}
