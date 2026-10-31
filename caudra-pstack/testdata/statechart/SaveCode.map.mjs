// Chart labels for SaveCode: upstream's test mapping for from-spec --against.
export const readerActions = ["Save", "Edit"];
export const state = (v) => `${v.screen}, ${v.note.text}`;
export const step = (a) => ({ Save: "you press Save", Retry: "the app tries again", Confirm: "the server stores the note", TimeOut: "the save times out", Edit: "you edit the note" })[a] ?? "";
export const cause = () => "the app stops after one retry and shows Saved anyway";
