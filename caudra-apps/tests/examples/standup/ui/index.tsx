import { Button } from "@caudra/app-ui";
import { useEffect, useState } from "react";
import { NoteList, type Note } from "./note-list.js";

export default function Standup() {
  const [notes, setNotes] = useState<Note[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refresh = () => {
    window.caudra
      .call("notes", {})
      .then((today: Note[]) => setNotes(today))
      .catch((failure: Error) => setError(failure.message));
  };
  useEffect(refresh, []);

  return (
    <main className="flex flex-col gap-4 p-4">
      <h1 className="text-lg font-semibold">Today's standup</h1>
      {error ? <p className="text-sm">{error}</p> : <NoteList notes={notes} />}
      <Button onClick={refresh}>Refresh</Button>
    </main>
  );
}
