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
/** The least time between two reads while a chat streams. */
const PACE = 1000;
/** How long a read may wait for its answer, and then for all of it: a connection lost on the way may never say so. */
const ANSWER = 30_000;
const WHOLE = 120_000;
/** The server says something at least every 20 seconds. A stream lost on the way may stay silent. */
const SILENT = 50_000;
/** The longest a timer can wait, about 24 days. A longer one runs at once. */
const LONGEST = 2 ** 31 - 1;
const INTERRUPTED = "Connection interrupted. Retrying…";
const ENDED = "Your sign-in has ended.";

let active = null;
let source;
let generation;
let cursor;
let maskRevision;
/** What can still change, as it is by the newest page: a call without a result, streaming text, a card. */
let waiting = [];
/** The newest of what is final, by the same page. */
let recent = [];
/** The chat's first message by the newest page. */
let start = null;
let olderPending = false;
let dirty = false;
let urgent = false;
let reading = false;
let readAt = -Infinity;
let pause;
let list;
/** The run of Switch that the tab numbers belong to. */
let server = history.state?.server;
let drawn;
let pageTag;
let signedOut = false;
let problem = "";
let notice = "";
let retry;
let reconnect;
let silence;
/** When the sign-in ends, by this phone's clock. */
let ends = Infinity;
let ending;
const positions = new Map();

/** What each message and tab on the page was built from. */
const contents = new WeakMap();
const markup = new Set(["p", "h3", "blockquote", "pre", "ol", "ul", "li", "em", "strong", "s", "code"]);

/** Shows what is wrong now, else why the reader is back in the list. */
function tell(wrong) {
  // A read or a stream that fails after that has nothing more to say.
  problem = signedOut ? ENDED : wrong;
  statusLine.textContent = problem || notice;
}

function element(tag, text) {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  return node;
}

/** The nodes for `rows`: one that shows its row already is used again. */
function nodesFor(container, rows, keyOf, build) {
  const old = new Map(Array.from(container.children, node => [node.dataset.key, node]));
  return rows.map(row => {
    const content = JSON.stringify(row);
    const known = old.get(keyOf(row));
    if (known && contents.get(known) === content) return known;
    const node = build(row);
    node.dataset.key = keyOf(row);
    contents.set(node, content);
    return node;
  });
}

/** Makes `nodes` the container's content and leaves those in place alone, so that a touch, a
    selection or the scrolling on them goes on. */
function arrange(container, nodes) {
  const wanted = new Set(nodes);
  for (const node of Array.from(container.children)) {
    if (!wanted.has(node)) node.remove();
  }
  let next = container.firstElementChild;
  for (const node of nodes) {
    if (node === next) next = next.nextElementSibling;
    else container.insertBefore(node, next);
  }
}

function itemNode(item) {
  const root = element("article");
  root.dataset.kind = item.label;
  if (item.pending) root.dataset.pending = item.pending;
  root.append(element("h2", item.label));
  const body = element("div");
  // A message that comes as one plain text has only its line ends to show its lines with.
  const plain = item.tokens.length === 1 && item.tokens[0].kind === "text";
  if (plain || !["Assistant", "You", "Compacted"].includes(item.label)) body.className = "lines";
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
  const node = Array.from(items.children).find(item => item.dataset.key === place.key);
  let target = place.scroll;
  if (place.atEnd) target = Math.max(0, document.documentElement.scrollHeight - window.innerHeight);
  else if (node) target = window.scrollY + node.getBoundingClientRect().top - place.offset;
  if (Math.abs(target - window.scrollY) >= 1) window.scrollTo(0, target);
}

/** Which of two keys, such as "12.0.1", comes first. Notices have parts too large for a Number. */
function order(a, b) {
  const [left, right] = [a.split(".").map(BigInt), b.split(".").map(BigInt)];
  const at = left.findIndex((part, n) => part !== right[n]);
  return at < 0 ? 0 : left[at] < right[at] ? -1 : 1;
}

/** What to show of `nodes`, the messages before the one with the key `next`. A result goes into its
    call, streaming text goes on, and a notice can come between two messages: from the last such
    change on they are as they are now, and Earlier loads those before it again. */
function current(nodes, next) {
  if (!nodes.length) return nodes;
  const keys = nodes.map(node => node.dataset.key);
  for (const node of nodes) {
    if (!node.dataset.pending || !recent.includes(node.dataset.pending)) continue;
    // It stayed as it was, and is final now.
    delete node.dataset.pending;
    contents.delete(node);
  }
  const changed = nodes.findLastIndex(node => node.dataset.pending && !waiting.includes(node.dataset.pending));
  const missing = [...waiting, ...recent].map(mark => mark.split(":")[0]).sort(order)
    .findLast(key => order(key, keys[0]) > 0 && order(key, next) < 0 && !keys.includes(key));
  const before = missing === undefined ? -1 : keys.findLastIndex(key => order(key, missing) < 0);
  return nodes.slice(Math.max(changed, before) + 1);
}

/** Offers Earlier while something lies before the first message here. */
function offer() {
  const top = items.firstElementChild?.dataset.key;
  cursor = top && order(start, top) < 0 ? top : null;
  earlier.hidden = cursor === null;
}

/** Shows the newest page, and keeps the messages before it. */
function merge(page) {
  const same = page.generation === generation && page.mask === maskRevision;
  const first = page.items[0]?.key;
  const kept = same && first ? Array.from(items.children).filter(node => order(node.dataset.key, first) < 0) : [];
  waiting = page.waiting;
  recent = page.recent;
  start = page.start;
  let before = current(kept, first);
  // Others are missing in between: Earlier loads them again.
  if (before.at(-1)?.dataset.key !== page.previous) before = [];
  generation = page.generation;
  maskRevision = page.mask;
  arrange(items, [...before, ...nodesFor(items, page.items, item => item.key, itemNode)]);
  offer();
}

function show(id) {
  if (active !== null) positions.set(active, position());
  active = id;
  generation = undefined;
  pageTag = undefined;
  cursor = null;
  olderPending = false;

  items.replaceChildren();
  tabs.hidden = id !== null;
  chat.hidden = id === null;
  back.hidden = id === null;
  earlier.hidden = true;
  earlier.disabled = false;
  title.textContent = id === null ? "Claude Switch" : "Conversation";
  if (id !== null) notice = "";
  tell(problem);
  if (id === null && list) renderTabs();
  window.scrollTo(0, 0);
  urgent = true;
  refresh();
}

/** Back to the list from a chat that is not there any more. */
function leave(why) {
  notice = why;
  show(null);
  history.back();
}

function tabNode(tab) {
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
  button.addEventListener("click", () => {
    // The phone's own Back button then leads to the list.
    history.pushState({ tab: tab.id, server }, "");
    show(tab.id);
  });
  return button;
}

function renderTabs() {
  drawn = list;
  if (!list.tabs.length) {
    tabs.replaceChildren(element("p", "No native tabs are open."));
    return;
  }
  const focus = document.activeElement?.dataset.tab;
  arrange(tabs, nodesFor(tabs, list.tabs, tab => tab.id, tabNode));
  const focused = Array.from(tabs.children).find(node => node.dataset.tab === focus);
  if (focused && focused !== document.activeElement) focused.focus({ preventScroll: true });
}

/** What `path` has now with its tag and its time, or null when there is nothing newer than `tag`. */
async function read(path, tag) {
  const abort = new AbortController();
  let limit = setTimeout(() => abort.abort(), ANSWER);
  const began = () => {
    clearTimeout(limit);
    limit = setTimeout(() => abort.abort(), WHOLE);
  };
  try {
    return await answer(path, tag, abort.signal, began);
  } finally {
    clearTimeout(limit);
  }
}

async function answer(path, tag, signal, began) {
  // With this header Cloudflare answers 401 when the sign-in has ended. Without it, it sends the
  // request on to its login page, which looks like a broken connection from here.
  const headers = { "X-Requested-With": "XMLHttpRequest" };
  if (tag) headers["If-None-Match"] = tag;
  const options = { cache: "no-store", credentials: "same-origin", redirect: "manual", headers, signal };
  const asked = Date.now();
  const response = await fetch(path, options).catch(() => { throw new Error(INTERRUPTED); });
  began();
  if (response.status === 401 || response.status === 403 || response.type === "opaqueredirect") {
    signOut();
    throw new Error(ENDED);
  }
  // Another read learned it while this one was on its way: nothing is drawn any more.
  if (signedOut) throw new Error(ENDED);
  if (response.status === 304) return null;
  if (response.status === 404) {
    // The tab closed or changed since the list was read, which the next list says.
    dirty = true;
    return null;
  }
  if (!response.ok) throw new Error(INTERRUPTED);
  const body = await response.json().catch(() => { throw new Error(INTERRUPTED); });
  if (signedOut) throw new Error(ENDED);
  return { body, tag: response.headers.get("ETag"), asked, date: response.headers.get("Date") };
}

/** Leaves nothing to read on the screen. Only a new load of the page signs in again. */
function signOut() {
  signedOut = true;
  clearTimeout(ending);
  source?.close();
  clearTimeout(retry);
  clearTimeout(reconnect);
  clearTimeout(silence);
  positions.clear();
  list = undefined;
  drawn = undefined;
  tabs.replaceChildren();
  items.replaceChildren();
  earlier.hidden = true;
  back.hidden = true;
  title.textContent = "Claude Switch";
  signIn.hidden = false;
  tell(ENDED);
}

/** The sign-in lasts until `expires`, in Unix seconds, by the clock of the answer `read` gave: the
    phone's own may be wrong. The answer names whole seconds, so this is up to one too early. */
function signedInUntil(expires, { asked, date }) {
  ends = asked + expires * 1000 - (Date.parse(date) + 1000 || asked);
  watchEnd();
}

/** Clears the page when the sign-in ends, also without a connection. */
function watchEnd() {
  clearTimeout(ending);
  if (signedOut) return;
  const left = ends - Date.now();
  if (left <= 0) signOut();
  else if (left < Infinity) ending = setTimeout(watchEnd, Math.min(left, LONGEST));
}

/** Reads what changed: at once after a tap, else no more than once in PACE. */
function refresh() {
  dirty = true;
  if (reading || document.hidden || signedOut) return;
  clearTimeout(pause);
  const wait = urgent ? 0 : Math.min(PACE, readAt + PACE - Date.now());
  if (wait > 0) pause = setTimeout(refresh, wait);
  else void sync();
}

async function sync() {
  reading = true;
  dirty = false;
  urgent = false;
  readAt = Date.now();
  clearTimeout(retry);
  let failed = false;
  try {
    await readChanges();
    tell("");
  } catch (error) {
    failed = true;
    tell(error.message);
    if (!signedOut) retry = setTimeout(refresh, RETRY);
  } finally {
    reading = false;
  }
  if (dirty && (!failed || urgent)) refresh();
}

async function readChanges() {
  const opened = active;
  const newer = await read("/tabs", list?.tag);
  if (newer) {
    signedInUntil(newer.body.expires, newer);
    if (signedOut) throw new Error(ENDED);
    list = { ...newer.body, tag: newer.tag };
  }
  if (list.server !== server) {
    const another = server !== undefined;
    server = list.server;
    if (another && active !== null) leave("Claude Switch was restarted. Open the chat again.");
    if (another) positions.clear();
  }
  if (opened !== active) return;
  if (opened === null) {
    if (drawn !== list) renderTabs();
    return;
  }
  const tab = list.tabs.find(tab => tab.id === opened);
  if (!tab) {
    leave("This tab was closed or handed over on the PC.");
    return;
  }
  title.textContent = tab.title;
  const page = await read("/tabs/" + opened, pageTag);
  if (!page || opened !== active) return;
  if (!page.body.generation.startsWith(server + ":")) {
    // Switch restarted between the two reads: the next list says so.
    dirty = true;
    return;
  }
  const place = generation === undefined ? positions.get(opened) ?? { atEnd: true } : position();
  merge(page.body);
  pageTag = page.tag;
  restore(place);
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
    const page = (await read("/tabs/" + opened + "?before=" + boundary))?.body;
    if (opened !== active || version !== generation || mask !== maskRevision || boundary !== cursor) return;
    if (!page || page.generation !== version || page.mask !== mask) {
      refresh();
      return;
    }
    const place = position();
    const known = new Set(Array.from(items.children, node => node.dataset.key));
    const missing = page.items.filter(item => !known.has(item.key));
    const nodes = nodesFor(items, missing, item => item.key, itemNode);
    // This page may be older than the newest one.
    items.prepend(...current(nodes, boundary));
    offer();
    restore({ ...place, atEnd: false });
  } catch (error) {
    tell(error.message);
  } finally {
    if (opened === active) {
      olderPending = false;
      earlier.disabled = false;
    }
  }
});

function connect() {
  clearTimeout(reconnect);
  clearTimeout(silence);
  source?.close();
  // The phone runs no timers while it sleeps.
  watchEnd();
  if (document.hidden || signedOut) return;
  refresh();
  const stream = new EventSource("/events");
  source = stream;
  const heard = () => {
    if (source !== stream || signedOut) return;
    clearTimeout(silence);
    silence = setTimeout(connect, SILENT);
  };
  const changed = () => { heard(); refresh(); };
  heard();
  stream.addEventListener("heartbeat", heard);
  stream.addEventListener("snapshot", changed);
  stream.addEventListener("update", changed);
  stream.onopen = changed;
  stream.onerror = () => {
    if (source !== stream) return;
    tell("Reconnecting…");
    // The browser gives up after any answer that is not a stream, such as the tunnel's while
    // Switch restarts. Reads would work again then, but nothing would say when to read.
    if (stream.readyState === EventSource.CLOSED) {
      clearTimeout(reconnect);
      reconnect = setTimeout(connect, RETRY);
    }
    refresh();
  };
}

/** The chat the browser's history is at. */
function here() {
  const at = history.state;
  return at && at.server === server ? at.tab : null;
}

back.addEventListener("click", () => history.back());
window.addEventListener("popstate", () => {
  if (!signedOut && here() !== active) show(here());
});
signIn.addEventListener("click", () => location.reload());
document.addEventListener("visibilitychange", connect);
window.addEventListener("online", connect);
window.addEventListener("pageshow", connect);
// After signing in again the page opens where it was.
show(here());
connect();
