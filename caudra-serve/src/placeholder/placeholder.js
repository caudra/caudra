const DEVICE_TOKEN = "caudra-device-token";
const SIGN_IN = "Run caudra serve and open the link it prints to sign in.";
const status = document.getElementById("status");
const notice = document.getElementById("notice");

function takeCode() {
  const code = new URLSearchParams(location.hash.slice(1)).get("code");
  if (code !== null) {
    history.replaceState(null, "", location.pathname);
  }
  return code;
}

async function signIn(code) {
  const response = await fetch("/auth/login", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ code }),
  });
  if (!response.ok) {
    return response.text();
  }
  localStorage.setItem(DEVICE_TOKEN, (await response.json()).token);
  return null;
}

async function connect() {
  const code = takeCode();
  notice.hidden = true;
  const refusal = code ? await signIn(code) : null;
  const token = localStorage.getItem(DEVICE_TOKEN);
  if (!token) {
    status.textContent = refusal ?? SIGN_IN;
    return;
  }
  const response = await fetch("/api/info", { headers: { Authorization: `Bearer ${token}` } });
  if (response.status === 401) {
    if (localStorage.getItem(DEVICE_TOKEN) === token) {
      localStorage.removeItem(DEVICE_TOKEN);
    }
    status.textContent = refusal ?? SIGN_IN;
    return;
  }
  if (!response.ok) {
    status.textContent = `The Caudra server answered ${response.status} ${response.statusText}.`;
    return;
  }
  const info = await response.json();
  status.textContent = `Caudra ${info.version} is running as process ${info.pid}.`;
  if (refusal) {
    notice.textContent = `${refusal.trim()} You are still signed in.`;
    notice.hidden = false;
  }
}

function show() {
  connect().catch(() => {
    status.textContent = "The Caudra server is not reachable.";
  });
}

addEventListener("hashchange", show);
show();
