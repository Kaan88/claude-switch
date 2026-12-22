"use strict";

const tabs = document.querySelector("#tabs");
const chat = document.querySelector("#chat");
const title = document.querySelector("#title");
const statusLine = document.querySelector("#status");
const earlier = document.querySelector("#earlier");
const items = document.querySelector("#items");
const back = document.querySelector("#back");
const signIn = document.querySelector("#signin");

const RETRY = 2500;
const INTERRUPTED = "Connection interrupted. Retrying…";

let active = null;
let source;
let generation;
let cursor;
let maskRevision;
let olderPending = false;
let dirty = false;
let reading = false;
let signedOut = false;
let retry;
let reconnect;
const positions = new Map();
const markup = new Set(["p", "h3", "blockquote", "pre", "ol", "ul", "li", "em", "strong", "s", "code"]);

function element(tag, text) {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  return node;
}

function itemNode(item) {
  const root = element("article");
  root.dataset.key = item.key;
  root.dataset.kind = item.label;
  root.append(element("h2", item.label));
  const body = element("div");
  if (!["Assistant", "You", "Compacted"].includes(item.label)) body.className = "lines";
  const stack = [body];
  for (const token of item.tokens) {
    const parent = stack.at(-1);
    if (token.kind === "open" && markup.has(token.value)) {
      const node = element(token.value);
      parent.append(node);
      stack.push(node);
    } else if (token.kind === "close" && stack.length > 1) {
      stack.pop();
    } else if (token.kind === "text") {
      const node = document.createTextNode("");
      node.textContent = token.value;
      parent.append(node);
    } else if (token.kind === "break") {
      parent.append(element("br"));
    } else if (token.kind === "rule") {
      parent.append(element("hr"));
    }
  }
  root.append(body);
  return root;
}

function position() {
  const atEnd = window.scrollY + window.innerHeight >= document.documentElement.scrollHeight - 32;
  const node = Array.from(items.children).find(item => item.getBoundingClientRect().bottom > 0);
  return { atEnd, key: node?.dataset.key, offset: node?.getBoundingClientRect().top, scroll: window.scrollY };
}

function restore(place) {
  if (place.atEnd) {
    window.scrollTo(0, document.documentElement.scrollHeight);
  } else {
    const node = Array.from(items.children).find(item => item.dataset.key === place.key);
    window.scrollTo(0, node ? window.scrollY + node.getBoundingClientRect().top - place.offset : place.scroll);
  }
}

/** Which of two keys, such as "12.0.1", comes first. */
function order(a, b) {
  const [left, right] = [a.split(".").map(Number), b.split(".").map(Number)];
  const at = left.findIndex((part, n) => part !== right[n]);
  return at < 0 ? 0 : left[at] - right[at];
}

/** Shows the newest page, and keeps the messages before it. */
function merge(page) {
  const same = page.generation === generation && page.mask === maskRevision;
  const old = Array.from(items.children);
  const keys = new Set(page.items.map(item => item.key));
  // Without a message in both, others are missing in between: Earlier loads them again.
  const joined = same && old.some(node => keys.has(node.dataset.key));
  const before = joined ? old.filter(node => order(node.dataset.key, page.items[0].key) < 0) : [];
  if (!before.length) cursor = page.earlier;
  generation = page.generation;
  maskRevision = page.mask;
  items.replaceChildren(...before, ...page.items.map(itemNode));
  earlier.hidden = cursor === null;
}

function show(id) {
  if (active !== null) positions.set(active, position());
  active = id;
  generation = undefined;
  cursor = null;
  olderPending = false;
  items.replaceChildren();
  tabs.hidden = id !== null;
  chat.hidden = id === null;
  back.hidden = id === null;
  earlier.hidden = true;
  earlier.disabled = false;
  title.textContent = id === null ? "Claude Switch" : "Conversation";
  window.scrollTo(0, 0);
  refresh();
}

function renderTabs(rows) {
  if (!rows.length) {
    tabs.replaceChildren(element("p", "No native tabs are open."));
    return;
  }
  const focus = document.activeElement?.dataset.tab;
  tabs.replaceChildren(...rows.map(tab => {
    const button = element("button");
    button.type = "button";
    button.className = "tab";
    button.dataset.tab = tab.id;
    button.append(element("strong", tab.title));
    for (const text of [tab.folder, tab.model]) {
      if (text) button.append(element("span", text));
    }
    const state = element("span", [tab.state, tab.activity].filter(Boolean).join(" · "));
    state.className = "state";
    button.append(state);
    button.addEventListener("click", () => show(tab.id));
    return button;
  }));
  Array.from(tabs.children).find(node => node.dataset.tab === focus)?.focus({ preventScroll: true });
}

async function read(path) {
  // With this header Cloudflare answers 401 when the sign-in has ended. Without it, it sends the
  // request on to its login page, which looks like a broken connection from here.
  const headers = { "X-Requested-With": "XMLHttpRequest" };
  const options = { cache: "no-store", credentials: "same-origin", redirect: "manual", headers };
  const response = await fetch(path, options).catch(() => { throw new Error(INTERRUPTED); });
  if (response.status === 401 || response.status === 403 || response.type === "opaqueredirect") {
    signOut();
    throw new Error("Your sign-in has ended.");
  }
  if (!response.ok) throw new Error(INTERRUPTED);
  return response.json();
}

/** Leaves nothing to read on the screen. Only a new load of the page signs in again. */
function signOut() {
  signedOut = true;
  source?.close();
  clearTimeout(retry);
  clearTimeout(reconnect);
  positions.clear();
  tabs.replaceChildren();
  items.replaceChildren();
  earlier.hidden = true;
  back.hidden = true;
  title.textContent = "Claude Switch";
  signIn.hidden = false;
}

function refresh() {
  dirty = true;
  if (!reading && !document.hidden && !signedOut) void sync();
}

async function sync() {
  reading = true;
  try {
    while (dirty && !document.hidden) {
      dirty = false;
      const opened = active;
      const rows = await read("/tabs");
      if (opened !== active) continue;
      if (opened === null) {
        renderTabs(rows);
      } else {
        const tab = rows.find(row => row.id === opened);
        if (!tab) {
          show(null);
          continue;
        }
        const page = await read("/tabs/" + opened);
        if (opened !== active) continue;
        const place = generation === undefined ? positions.get(opened) ?? { atEnd: true } : position();
        title.textContent = tab.title;
        merge(page);
        restore(place);
      }
      statusLine.textContent = "";
    }
  } catch (error) {
    statusLine.textContent = error.message;
    clearTimeout(retry);
    if (!signedOut) retry = setTimeout(refresh, RETRY);
  } finally {
    reading = false;
  }
}

earlier.addEventListener("click", async () => {
  if (!cursor || olderPending) return;
  const opened = active;
  const version = generation;
  const mask = maskRevision;
  const boundary = cursor;
  olderPending = true;
  earlier.disabled = true;
  try {
    const page = await read("/tabs/" + opened + "?before=" + boundary);
    if (opened !== active || version !== generation || mask !== maskRevision || boundary !== cursor) return;
    if (page.generation !== version || page.mask !== mask) {
      refresh();
      return;
    }
    const place = position();
    const known = new Set(Array.from(items.children, node => node.dataset.key));
    const nodes = page.items.filter(item => !known.has(item.key)).map(itemNode);
    items.prepend(...nodes);
    cursor = page.earlier;
    earlier.hidden = cursor === null;
    restore({ ...place, atEnd: false });
  } catch (error) {
    statusLine.textContent = error.message;
  } finally {
    if (opened === active) {
      olderPending = false;
      earlier.disabled = false;
    }
  }
});

function connect() {
  clearTimeout(reconnect);
  source?.close();
  if (document.hidden || signedOut) return;
  refresh();
  const stream = new EventSource("/events");
  source = stream;
  stream.addEventListener("snapshot", refresh);
  stream.addEventListener("update", refresh);
  stream.onopen = refresh;
  stream.onerror = () => {
    if (source !== stream) return;
    statusLine.textContent = "Reconnecting…";
    // The browser gives up after any answer that is not a stream, such as the tunnel's while
    // Switch restarts. Reads would work again then, but nothing would say when to read.
    if (stream.readyState === EventSource.CLOSED) {
      clearTimeout(reconnect);
      reconnect = setTimeout(connect, RETRY);
    }
    refresh();
  };
}

back.addEventListener("click", () => show(null));
signIn.addEventListener("click", () => location.reload());
document.addEventListener("visibilitychange", connect);
window.addEventListener("online", connect);
window.addEventListener("pageshow", connect);
connect();
