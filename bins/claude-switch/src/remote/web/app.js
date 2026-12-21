"use strict";

const tabs = document.querySelector("#tabs");
const chat = document.querySelector("#chat");
const title = document.querySelector("#title");
const statusLine = document.querySelector("#status");
const earlier = document.querySelector("#earlier");
const historyItems = document.querySelector("#history");
const latestItems = document.querySelector("#latest");
const back = document.querySelector("#back");

let active = null;
let source;
let generation;
let cursor;
let maskRevision;
let olderPending = false;
let dirty = false;
let reading = false;
let retry;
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
  const node = Array.from(chat.querySelectorAll("article")).find(item => item.getBoundingClientRect().bottom > 0);
  return { atEnd, key: node?.dataset.key, offset: node?.getBoundingClientRect().top, scroll: window.scrollY };
}

function restore(place) {
  if (place.atEnd) {
    window.scrollTo(0, document.documentElement.scrollHeight);
  } else {
    const node = Array.from(chat.querySelectorAll("article")).find(item => item.dataset.key === place.key);
    window.scrollTo(0, node ? window.scrollY + node.getBoundingClientRect().top - place.offset : place.scroll);
  }
}

function show(id) {
  if (active !== null) positions.set(active, position());
  active = id;
  generation = undefined;
  cursor = null;
  olderPending = false;
  historyItems.replaceChildren();
  latestItems.replaceChildren();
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
  const response = await fetch(path, { cache: "no-store", credentials: "same-origin" });
  if (response.status === 403) {
    tabs.replaceChildren();
    historyItems.replaceChildren();
    latestItems.replaceChildren();
    earlier.hidden = true;
    title.textContent = "Claude Switch";
    throw new Error("Access expired. Reload this page to sign in again.");
  }
  if (!response.ok) throw new Error("Connection interrupted. Retrying…");
  return response.json();
}

function refresh() {
  dirty = true;
  if (!reading && !document.hidden) void sync();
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
        if (page.generation !== generation || page.mask !== maskRevision) {
          historyItems.replaceChildren();
          cursor = page.earlier;
        } else if (!historyItems.children.length) {
          cursor = page.earlier;
        }
        generation = page.generation;
        maskRevision = page.mask;
        title.textContent = tab.title;
        const keys = new Set(page.items.map(item => item.key));
        for (const node of Array.from(historyItems.children)) {
          if (keys.has(node.dataset.key)) node.remove();
        }
        latestItems.replaceChildren(...page.items.map(itemNode));
        earlier.hidden = cursor === null;
        restore(place);
      }
      statusLine.textContent = "";
    }
  } catch (error) {
    statusLine.textContent = error.message;
    clearTimeout(retry);
    retry = setTimeout(refresh, 2500);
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
    if (opened !== active || version !== generation || mask !== maskRevision) return;
    if (page.generation !== version || page.mask !== mask) {
      refresh();
      return;
    }
    const place = position();
    const known = new Set(Array.from(chat.querySelectorAll("article"), node => node.dataset.key));
    const nodes = page.items.filter(item => !known.has(item.key)).map(itemNode);
    historyItems.prepend(...nodes);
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
  source?.close();
  if (document.hidden) return;
  refresh();
  source = new EventSource("/events");
  source.addEventListener("snapshot", refresh);
  source.addEventListener("update", refresh);
  source.onopen = refresh;
  source.onerror = () => {
    statusLine.textContent = "Reconnecting…";
    refresh();
  };
}

back.addEventListener("click", () => show(null));
document.addEventListener("visibilitychange", connect);
window.addEventListener("online", connect);
window.addEventListener("pageshow", connect);
connect();
