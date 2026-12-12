export const SIGN_IN = {
  heading: "Sign in to Caudra",
  intro: "Get a sign-in link from the terminal on the computer running the server.",
  unreachable: "The server isn't answering. Start it with `caudra serve`, then try again.",
  retry: "Try again",
  stillSignedIn: "You are still signed in.",
  command: "Command",
  rows: [
    { label: "On the computer running the server", command: "caudra serve", hint: "Prints a fresh link and opens it in your browser if the server is already running." },
    { label: "On another device", command: "caudra serve pair", hint: "Run this on the server computer, then open the link on your other device." },
  ],
} as const

export const copyCommandLabel = (command: string) => `Copy ${command}`
