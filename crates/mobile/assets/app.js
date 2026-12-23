// Read-only. Everything shown comes from the Mac and is kept only in this page's memory.
const $ = (id) => document.getElementById(id);
const encoder = new TextEncoder();
const timing = new URLSearchParams(location.search).has("timing");
const STATUS = {
  idle: "Idle", starting: "Starting…", connecting: "Connecting tools…", working: "Working…",
  thinking: "Thinking…", responding: "Responding…", compacting: "Compacting…",
  waiting: "Waiting for you on the Mac", stopping: "Stopping…", paused: "Queue paused",
  failed: "The last response failed", stopped: "The last response was stopped",
};

let source = null;
// Bumped on every screen or session change; late replies from an older one are dropped.
let generation = 0;
let retry = 500;
let retryTimer = 0;
let watchdog = 0;
let older = null;
let live = null;
let frame = 0;
const gaps = { updates: 0, receipt: 0, painted: 0, lastReceipt: 0, lastPaint: 0, long: 0 };

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

const chatId = () => new URLSearchParams(location.hash.slice(1)).get("chat");

function show(id) {
  for (const section of ["pair", "list", "chat"]) $(section).hidden = section !== id;
  $("back").hidden = id !== "chat";
}

function connection(text) {
  $("status").textContent = text;
}

function clear() {
  $("list").replaceChildren();
  $("messages").replaceChildren();
  $("pending").replaceChildren();
  $("title").textContent = "Smaller Talk";
  $("older").hidden = $("live").hidden = $("paused").hidden = $("truncated").hidden = true;
  older = live = null;
}

function close() {
  generation += 1;
  source?.close();
  source = null;
  clearTimeout(retryTimer);
  clearTimeout(watchdog);
}

// Did the Mac refuse us? A lost network and a revoked session look alike to EventSource.
async function signedOut() {
  try {
    return (await fetch("/api/session")).status === 401;
  } catch {
    return false;
  }
}

function pairing() {
  close();
  clear();
  connection("");
  show("pair");
}

async function lost() {
  close();
  const current = generation;
  connection("Reconnecting…");
  if (await signedOut()) {
    if (current === generation) pairing();
    return;
  }
  if (current !== generation || document.hidden) return;
  retryTimer = setTimeout(connect, retry);
  retry = Math.min(retry * 2, 10000);
}

function connect() {
  close();
  if (document.hidden) return;
  const current = generation;
  const chat = chatId();
  show(chat ? "chat" : "list");
  connection("Connecting…");
  source = new EventSource(chat ? `/api/stream?chat=${encodeURIComponent(chat)}` : "/api/stream");
  const listen = (name, handle) =>
    source.addEventListener(name, (event) => {
      if (current !== generation) return;
      // The Mac pings every 15 seconds; silence means a dead connection.
      clearTimeout(watchdog);
      watchdog = setTimeout(lost, 35000);
      handle(JSON.parse(event.data));
    });
  listen("snapshot", (data) => {
    retry = 500;
    connection("");
    // A new connection always starts from what the Mac holds now.
    clear();
    apply(data);
  });
  listen("update", apply);
  listen("ping", () => {});
  listen("gone", () => {
    close();
    clear();
    connection("This chat is no longer available.");
  });
  source.onerror = () => {
    if (current === generation) lost();
  };
  watchdog = setTimeout(lost, 35000);
}

function apply(data) {
  const follow = innerHeight + scrollY >= document.body.scrollHeight - 80;
  if (data.list) list(data.list);
  if (data.state) state(data.state);
  if (data.history) history(data.history);
  if ("live" in data) writing(data.live);
  if (chatId() && follow) scrollTo(0, document.body.scrollHeight);
}

function list({ projects, chats }) {
  const groups = [...projects, { id: null, name: "No project" }];
  const nodes = [];
  for (const group of groups) {
    const rows = chats.filter((chat) => chat.project === group.id);
    if (!rows.length) continue;
    nodes.push(element("h2", "", group.name));
    for (const chat of rows) {
      const row = element("button", chat.attention ? "row attention" : "row", chat.title);
      row.type = "button";
      const notes = [STATUS[chat.status]];
      if (chat.queued) notes.push(`${chat.queued} queued`);
      if (chat.attention) notes.push("Needs you");
      row.append(element("small", "", notes.join(" · ")));
      row.addEventListener("click", () => (location.hash = `chat=${chat.id}`));
      nodes.push(row);
    }
  }
  $("list").replaceChildren(...(nodes.length ? nodes : [element("p", "", "No chats yet.")]));
}

function state({ title, status, queued, paused, pending }) {
  $("title").textContent = title;
  connection([STATUS[status], queued ? `${queued} queued` : ""].filter(Boolean).join(" · "));
  $("paused").hidden = !paused;
  $("paused").textContent = paused ?? "";
  $("pending").replaceChildren(
    ...pending.map((card) => {
      const node = element("div", "card");
      node.append(element("p", "who", "Continue on Mac"), element("p", "", card.title));
      for (const question of card.questions) {
        node.append(element("p", "", question.prompt));
        for (const option of question.options) node.append(element("p", "who", `• ${option}`));
      }
      return node;
    }),
  );
}

function message(data) {
  const node = element("li", data.role);
  node.dataset.id = data.id;
  node.dataset.at = data.at;
  const body = element("div", "body");
  if (data.role === "assistant") {
    // Rendered by the Mac with raw HTML, images and unusual links removed.
    body.innerHTML = data.html;
    for (const link of body.querySelectorAll("a")) {
      link.target = "_blank";
      link.rel = "noopener noreferrer";
    }
  } else {
    body.textContent = data.text;
  }
  node.append(element("p", "who", data.role === "user" ? "You" : "Reply"), body);
  if (data.more) node.append(more(data.id, data.more));
  return node;
}

function more(id, offset) {
  const button = element("button", "", "Show more");
  button.type = "button";
  button.addEventListener("click", async () => {
    const current = generation;
    button.disabled = true;
    const response = await fetch(`/api/chats/${chatId()}/messages/${id}?offset=${offset}`).catch(() => null);
    if (current !== generation) return;
    if (!response?.ok) {
      button.disabled = false;
      return;
    }
    const data = await response.json();
    if (current !== generation) return;
    const rest = element("p", "rest", data.text);
    button.replaceWith(rest, ...(data.more ? [more(id, data.more)] : []));
  });
  return button;
}

// Messages are ordered by time then id, the same order the Mac pages them in.
function place(node) {
  const items = $("messages");
  const existing = items.querySelector(`[data-id="${CSS.escape(node.dataset.id)}"]`);
  if (existing) return existing.replaceWith(node);
  const after = (other) =>
    Number(other.dataset.at) > Number(node.dataset.at) ||
    (other.dataset.at === node.dataset.at && other.dataset.id > node.dataset.id);
  items.insertBefore(node, [...items.children].find(after) ?? null);
}

function history(data) {
  if (data.reset) {
    $("messages").replaceChildren();
    older = data.older;
    $("older").hidden = !older;
  }
  for (const item of data.messages) place(message(item));
}

function writing(data) {
  if (!data) {
    live = null;
    $("live").hidden = $("truncated").hidden = true;
    return;
  }
  if (data.from === 0) {
    live = { id: data.id, generation: data.generation, text: data.text, bytes: 0 };
  } else if (live?.id === data.id && live.generation === data.generation && live.bytes === data.from) {
    live.text += data.text;
  } else {
    // A suffix that does not fit: start again from the Mac.
    return lost();
  }
  live.bytes += encoder.encode(data.text).length;
  $("truncated").hidden = !data.truncated;
  if (timing) measure("receipt", "lastReceipt", performance.now(), data.from === 0);
  const first = data.from === 0;
  // At most one paint per frame, however many updates arrived.
  frame ||= requestAnimationFrame(() => {
    frame = 0;
    if (!live) return;
    const follow = innerHeight + scrollY >= document.body.scrollHeight - 80;
    $("live").hidden = false;
    $("live").querySelector(".text").textContent = live.text;
    if (follow) scrollTo(0, document.body.scrollHeight);
    if (timing) measure("painted", "lastPaint", performance.now(), first);
  });
}

function measure(longest, last, now, first) {
  if (!first && gaps[last]) {
    const gap = Math.round(now - gaps[last]);
    gaps[longest] = Math.max(gaps[longest], gap);
    if (longest === "painted" && gap > 200) gaps.long += 1;
  }
  gaps[last] = now;
  if (longest === "receipt") gaps.updates += 1;
  $("timing").hidden = false;
  $("timing").textContent =
    `${gaps.updates} updates · longest gap ${gaps.receipt} ms received, ${gaps.painted} ms painted · ${gaps.long} over 200 ms`;
}

$("older").addEventListener("click", async () => {
  if (!older) return;
  const current = generation;
  const cursor = older;
  $("older").disabled = true;
  const response = await fetch(`/api/chats/${chatId()}/history?at=${cursor.at}&id=${cursor.id}`).catch(() => null);
  $("older").disabled = false;
  if (current !== generation || older !== cursor) return;
  if (response?.status === 401) return pairing();
  if (!response?.ok) return;
  const data = await response.json();
  if (current !== generation || older !== cursor) return;
  const height = document.body.scrollHeight;
  for (const item of data.messages) place(message(item));
  // Keep what the reader was looking at where it was.
  scrollBy(0, document.body.scrollHeight - height);
  older = data.older;
  $("older").hidden = !older;
});

$("pair-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  close();
  const current = generation;
  const say = (text) => ($("pair-status").textContent = text);
  const submit = $("pair-form").querySelector("button");
  const reset = (message) => {
    $("confirm").hidden = true;
    $("number").textContent = "";
    $("pair-form").hidden = false;
    submit.disabled = false;
    say(message);
  };
  submit.disabled = true;
  say("Checking code…");
  const post = (path, body) =>
    fetch(path, { method: "POST", headers: { "content-type": "application/json" }, body }).catch(() => null);
  const response = await post("/api/pair", JSON.stringify({ code: $("code").value.trim() }));
  $("code").value = "";
  if (current !== generation) return;
  if (response?.status === 403) return reset("That code didn’t work. Get a new code on your Mac.");
  if (!response?.ok) return reset("Couldn’t check the code. Try again.");
  const { confirmation } = await response.json();
  $("pair-form").hidden = true;
  $("number").textContent = confirmation;
  $("confirm").hidden = false;
  say("Waiting for approval…");
  const wait = async () => {
    const status = await post("/api/pair/status", "{}");
    if (current !== generation) return;
    if (!status?.ok) {
      say("Reconnecting to your Mac…");
      retryTimer = setTimeout(wait, 3000);
      return;
    }
    say("Waiting for approval…");
    const { state } = await status.json();
    if (state === "waiting") return (retryTimer = setTimeout(wait, 1500));
    if (state !== "approved") return reset("Pairing ended. Get a new code on your Mac.");
    reset("");
    connect();
  };
  wait();
});

async function start() {
  if ($("pair").hidden === false) return;
  if (await signedOut()) return pairing();
  connect();
}

addEventListener("hashchange", () => {
  if (!$("pair").hidden) return;
  clear();
  connect();
  scrollTo(0, 0);
});
// Safari suspends hidden pages; close cleanly and read afresh on return.
document.addEventListener("visibilitychange", () => {
  if (!$("pair").hidden) return;
  if (document.hidden) close();
  else connect();
});
addEventListener("pagehide", () => $("pair").hidden && close());
addEventListener("pageshow", (event) => event.persisted && start());
addEventListener("online", () => $("pair").hidden && connect());

start();
