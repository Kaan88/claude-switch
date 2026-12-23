// The phone page, run with a stand-in document, clock and server. `cargo test` runs this file
// (`remote::tests::the_phone_page_passes_its_own_tests`); alone: `node --test app.test.mjs`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const here = name => readFileSync(new URL(name, import.meta.url), "utf8");
const script = new vm.Script(here("./app.js"), { filename: "app.js" });
const html = here("./index.html");
const HEIGHT = 100;

class Element {
  constructor(tag) {
    Object.assign(this, { tag, nodes: [], dataset: {}, hidden: false, parentNode: null, own: "", heard: {} });
  }
  get textContent() { return this.own + this.nodes.map(node => node.textContent).join(""); }
  set textContent(text) { this.replaceChildren(); this.own = text; }
  get children() { return this.nodes.filter(node => node.tag !== "#text"); }
  get firstElementChild() { return this.children[0] ?? null; }
  get nextElementSibling() {
    const all = this.parentNode.children;
    return all[all.indexOf(this) + 1] ?? null;
  }
  append(...nodes) { for (const node of nodes) this.insertBefore(node, null); }
  prepend(...nodes) {
    const first = this.nodes[0] ?? null;
    for (const node of nodes) this.insertBefore(node, first);
  }
  insertBefore(node, next) {
    node.remove();
    this.nodes.splice(next === null ? this.nodes.length : this.nodes.indexOf(next), 0, node);
    node.parentNode = this;
  }
  replaceChildren(...nodes) {
    for (const node of [...this.nodes]) node.remove();
    this.append(...nodes);
  }
  remove() {
    if (!this.parentNode) return;
    this.parentNode.nodes.splice(this.parentNode.nodes.indexOf(this), 1);
    this.parentNode = null;
  }
  querySelectorAll(tag) {
    return this.children.flatMap(node => [...(node.tag === tag ? [node] : []), ...node.querySelectorAll(tag)]);
  }
  addEventListener(name, run) { (this.heard[name] ??= []).push(run); }
  fire(name, event = {}) { for (const run of this.heard[name] ?? []) run(event); }
  click() { assert(!this.hidden && !this.disabled, "a button that can be pressed"); this.fire("click"); }
  focus() {}
}

/** As `snapshot::encode_page`. */
function pageOf({ items, most = 100 }, before) {
  const end = before ? items.filter(item => order(item.key, before) < 0).length : items.length;
  const start = Math.max(0, end - most);
  return {
    waiting: items.map(item => item.pending).filter(Boolean),
    earlier: start ? items[start].key : null,
    items: items.slice(start, end),
  };
}

function order(a, b) {
  const [left, right] = [a, b].map(key => key.split(".").map(BigInt));
  const at = left.findIndex((part, n) => part !== right[n]);
  return at < 0 ? 0 : left[at] < right[at] ? -1 : 1;
}

/** The page in a phone, with a server whose tabs and messages a test changes. */
class Phone {
  now = 0;
  timers = [];
  requests = [];
  streams = [];
  scrolls = [];
  reloads = 0;
  /** `ends`: the sign-in, on the server's clock, which is `ahead` of the phone's. */
  server = { run: "run1", state: "up", tabs: new Map(), ends: 1e12, ahead: 0 };

  /** With another phone: the same one after a reload of the page. */
  constructor(before) {
    const phone = this;
    if (before) this.server = before.server;
    const body = new Element("body");
    this.byId = {};
    const open = [body];
    for (const [, close, tag, attributes] of html.matchAll(/<(\/?)(\w+)([^>]*)>/g)) {
      if (close) { if (open.length > 1) open.pop(); continue; }
      const node = new Element(tag);
      node.hidden = /\shidden\b/.test(attributes);
      const id = /\sid="(\w+)"/.exec(attributes)?.[1];
      if (id) this.byId[id] = node;
      open.at(-1).append(node);
      if (!["meta", "link"].includes(tag)) open.push(node);
    }
    this.document = Object.assign(new Element("#document"), {
      hidden: false,
      activeElement: body,
      querySelector: id => this.byId[id.slice(1)] ?? null,
      createElement: tag => {
        const node = new Element(tag);
        node.getBoundingClientRect = () => {
          const top = this.articles().indexOf(node) * HEIGHT - this.window.scrollY;
          return { top, bottom: top + HEIGHT };
        };
        return node;
      },
      createTextNode: text => Object.assign(new Element("#text"), { own: text }),
      documentElement: { get scrollHeight() { return phone.articles().length * HEIGHT; } },
    });
    this.window = Object.assign(new Element("#window"), {
      scrollY: 0,
      innerHeight: 600,
      scrollTo: (_, y) => {
        this.window.scrollY = Math.max(0, Math.min(y, this.document.documentElement.scrollHeight - 600));
        this.scrolls.push(this.window.scrollY);
      },
    });
    this.history = {
      entries: before?.history.entries ?? [null],
      at: before?.history.at ?? 0,
      get state() { return this.entries[this.at]; },
      pushState(state) { this.entries.splice(++this.at, Infinity, structuredClone(state)); },
      replaceState(state) { this.entries[this.at] = structuredClone(state); },
      go(by) {
        setImmediate(() => { this.at += by; phone.window.fire("popstate", { state: this.state }); });
      },
      back() { this.go(-1); },
    };
    class EventSource extends Element {
      static CLOSED = 2;
      constructor(url) {
        super("#stream");
        Object.assign(this, { url, readyState: 0 });
        phone.streams.push(this);
        setImmediate(() => {
          if (this.readyState === 2) return;
          const up = phone.server.state === "up";
          this.readyState = up ? 1 : 2;
          if (up) this.onopen?.(); else this.onerror?.();
        });
      }
      close() { this.readyState = 2; }
    }
    script.runInContext(vm.createContext({
      document: this.document,
      window: this.window,
      history: this.history,
      location: { reload: () => { this.reloads += 1; } },
      EventSource,
      AbortController,
      fetch: (path, options) => this.answer(path, options),
      Date: { now: () => this.now, parse: Date.parse },
      setTimeout: (run, wait) => {
        assert(wait < 2 ** 31, "a browser runs a timer at once that has to wait longer");
        this.timers.push({ run, at: this.now + wait });
        return this.timers.at(-1);
      },
      clearTimeout: timer => { this.timers = this.timers.filter(one => one !== timer); },
    }));
  }

  /** What Cloudflare and Switch answer. */
  async answer(path, { headers = {}, redirect, signal } = {}) {
    const request = { path, at: this.now };
    const date = new Date(this.now + this.server.ahead).toUTCString();
    this.requests.push(request);
    const reply = (status, body = "", tag = null) => {
      request.status = status;
      return {
        status,
        ok: status >= 200 && status < 300,
        type: "basic",
        headers: { get: name => ({ etag: tag, date })[name.toLowerCase()] ?? null },
        json: async () => JSON.parse(body),
      };
    };
    const { state, run, tabs } = this.server;
    if (state === "down") return reply(502);
    const never = () => new Promise((_, fail) => signal?.addEventListener("abort", () => fail(new Error("aborted"))));
    if (state === "stuck") return never();
    if (state === "stuck half way") return { ...reply(200), json: never };
    if (state === "signed out") {
      if (headers["X-Requested-With"] === "XMLHttpRequest") return reply(401);
      if (redirect === "manual") return { ...reply(0), type: "opaqueredirect" };
      throw new TypeError("Failed to fetch");
    }
    let body;
    const [, id, before] = /^\/tabs\/(\d+)(?:\?before=(.*))?$/.exec(path) ?? [];
    if (id === undefined) {
      const rows = Array.from(tabs, ([id, tab]) => ({
        id, title: tab.title, folder: "", model: "", state: "Running", activity: "",
      }));
      body = JSON.stringify({ server: run, expires: this.server.ends / 1000, tabs: rows });
    } else {
      const tab = tabs.get(id);
      if (!tab) return reply(404);
      body = JSON.stringify({ generation: `${run}:${tab.generation ?? 1}`, mask: tab.mask ?? 0, ...pageOf(tab, before) });
    }
    if (before) await this.held;
    const tag = `"${createHash("sha1").update(body).digest("hex")}"`;
    return headers["If-None-Match"] === tag ? reply(304, "", tag) : reply(200, body, tag);
  }

  /** The tab's messages are numbered from 1. */
  open(id, count, title = `Chat ${id}`) {
    this.server.tabs.set(id, { title, items: [] });
    this.say(id, count);
  }
  say(id, count) {
    const { items } = this.server.tabs.get(id);
    for (let n = 0; n < count; n += 1) items.push(item(items.length + 1));
  }
  /** Switch says that something changed. */
  update() { this.streams.at(-1).fire("update"); }

  articles() { return this.byId.chat.hidden ? [] : this.byId.chat.querySelectorAll("article"); }
  shown() { return this.articles().map(node => Number(node.dataset.key.split(".")[0])); }
  rows() { return this.byId.tabs.hidden ? [] : this.byId.tabs.children.map(node => node.dataset.tab).filter(Boolean); }
  status() { return this.byId.status.textContent; }
  tap(id) { this.byId.tabs.children.find(node => node.dataset.tab === id).click(); }

  async settle() { for (let n = 0; n < 12; n += 1) await new Promise(setImmediate); }
  async pass(ms) {
    const until = this.now + ms;
    await this.settle();
    for (;;) {
      const next = this.timers.filter(timer => timer.at <= until).sort((a, b) => a.at - b.at)[0];
      if (!next) break;
      this.timers = this.timers.filter(timer => timer !== next);
      this.now = Math.max(this.now, next.at);
      next.run();
      await this.settle();
    }
    this.now = until;
  }
}

const item = (n, text = `Message ${n}`, label = "Assistant") =>
  ({ key: `${n}.0.0`, label, tokens: [{ kind: "text", value: text }] });
const range = (from, to) => Array.from({ length: to - from + 1 }, (_, n) => from + n);

/** A phone with the chat of tab 1 open. */
async function reading(count) {
  const phone = new Phone();
  phone.open("1", count);
  phone.open("2", 3);
  // The page's first read finds no tabs yet.
  await phone.pass(2000);
  phone.tap("1");
  await phone.pass(2000);
  return phone;
}

test("the live stream is opened again after Switch was away", async () => {
  const phone = await reading(5);
  phone.server.state = "down";
  // Any answer but a stream ends an EventSource for good.
  phone.streams.at(-1).readyState = 2;
  phone.streams.at(-1).onerror();
  await phone.pass(4000);
  assert.match(phone.status(), /interrupted|Reconnecting/);
  const before = phone.streams.length;
  phone.server.state = "up";
  await phone.pass(10_000);
  assert(phone.streams.length > before && phone.streams.at(-1).readyState !== 2);
  assert.equal(phone.streams.filter(stream => stream.readyState !== 2).length, 1);
  assert.equal(phone.status(), "");
  phone.say("1", 38);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(1, 43));
});

test("a stream the browser reopens by itself is left alone", async () => {
  const phone = await reading(5);
  const streams = phone.streams.length;
  phone.streams.at(-1).readyState = 0;
  phone.streams.at(-1).onerror();
  await phone.pass(10_000);
  assert.equal(phone.streams.length, streams);
});

test("an ended sign-in clears the page and asks for a new one", async () => {
  const phone = await reading(5);
  phone.server.state = "signed out";
  phone.streams.at(-1).readyState = 2;
  phone.streams.at(-1).onerror();
  await phone.pass(4000);
  assert.deepEqual([phone.shown(), phone.rows()], [[], []]);
  assert(!phone.byId.title.textContent.includes("Chat 1"));
  assert.match(phone.status(), /sign-in has ended/);
  const asked = phone.requests.length;
  phone.window.fire("online");
  await phone.pass(60_000);
  assert.equal(phone.requests.length, asked, "nothing is tried again and again");
  phone.byId.signin.click();
  assert.equal(phone.reloads, 1);
});

test("a read that never ends is given up", async () => {
  for (const [state, wait] of [["stuck", 40_000], ["stuck half way", 130_000]]) {
    const phone = await reading(5);
    phone.server.state = state;
    phone.update();
    await phone.pass(5000);
    phone.server.state = "up";
    phone.say("1", 3);
    phone.update();
    await phone.pass(wait);
    assert.deepEqual(phone.shown(), range(1, 8), state);
    assert.equal(phone.status(), "");
  }
});

test("a stream that went silent is opened again", async () => {
  const phone = await reading(5);
  const streams = phone.streams.length;
  for (let n = 0; n < 6; n += 1) {
    await phone.pass(20_000);
    phone.streams.at(-1).fire("heartbeat");
  }
  assert.equal(phone.streams.length, streams, "the server is still there");
  phone.say("1", 2);
  await phone.pass(55_000);
  assert.equal(phone.streams.length, streams + 1);
  assert.deepEqual(phone.shown(), range(1, 7));
});

test("the result of a call that left the newest page is read again", async () => {
  const phone = await reading(4);
  const { items } = phone.server.tabs.get("1");
  items.push({ ...item(5, "Bash", "Tool"), pending: "5.0.0" });
  phone.say("1", 3);
  phone.update();
  await phone.pass(2000);
  phone.say("1", 98);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(1, 106), "it still runs, so nothing is missing");
  items[4] = item(5, "Bash with its result", "Tool");
  phone.say("1", 1);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(6, 107));
  phone.byId.earlier.click();
  await phone.pass(100);
  assert.deepEqual(phone.shown(), range(1, 107));
  assert.match(phone.articles()[4].textContent, /with its result/);
});

test("notices beside each other all stay when the page moves on", async () => {
  const phone = await reading(5);
  // As `snapshot.rs` numbers them: from half of the largest usize.
  for (const block of ["9223372036854775807", "9223372036854775808"]) {
    phone.server.tabs.get("1").items.push({ ...item(5, block, "Notice"), key: `5.${block}.0` });
  }
  phone.update();
  await phone.pass(2000);
  // The newest hundred now begin with the second notice.
  phone.say("1", 99);
  phone.update();
  await phone.pass(2000);
  assert.equal(phone.articles().length, 106);
});

test("a tool that finishes while Earlier is on its way is not shown as running", async () => {
  const phone = await reading(150);
  const { items } = phone.server.tabs.get("1");
  items[4] = { ...item(5, "Bash", "Tool"), pending: "5.0.0" };
  phone.update();
  await phone.pass(2000);
  let arrive;
  phone.held = new Promise(done => { arrive = done; });
  phone.byId.earlier.click();
  await phone.settle();
  items[4] = item(5, "Bash with its result", "Tool");
  phone.update();
  await phone.pass(2000);
  arrive();
  await phone.settle();
  assert.deepEqual(phone.shown(), range(6, 150), "nothing from before the result");
  phone.byId.earlier.click();
  await phone.settle();
  assert.deepEqual(phone.shown(), range(1, 150));
  assert(phone.articles()[4].textContent.includes("Bash with its result"));
  assert(phone.byId.earlier.hidden);
});

test("new messages leave no gap after Earlier", async () => {
  const phone = await reading(202);
  assert.deepEqual(phone.shown(), range(103, 202));
  phone.byId.earlier.click();
  await phone.pass(100);
  assert.deepEqual(phone.shown(), range(3, 202));
  phone.say("1", 10);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(3, 212));
  phone.byId.earlier.click();
  await phone.pass(100);
  assert.deepEqual(phone.shown(), range(1, 212));
  assert(phone.byId.earlier.hidden);
});

test("a message being read stays where it is", async () => {
  const phone = await reading(150);
  phone.window.scrollTo(0, 250);
  phone.say("1", 10);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(51, 160));
  assert.equal(phone.window.scrollY, 250);
});

test("after more than a page of new messages Earlier loads what was missed", async () => {
  const phone = await reading(202);
  phone.byId.earlier.click();
  await phone.pass(100);
  phone.say("1", 150);
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(253, 352));
  phone.byId.earlier.click();
  await phone.pass(100);
  assert.deepEqual(phone.shown(), range(153, 352));
});

test("a streaming tab is read once a second at most", async () => {
  const phone = await reading(5);
  phone.requests.length = 0;
  for (let n = 0; n < 50; n += 1) {
    phone.say("1", 1);
    phone.update();
    await phone.pass(100);
  }
  assert(phone.requests.filter(request => request.path === "/tabs").length <= 6);
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(1, 55), "the last change is read too");
});

test("another tab's change downloads and redraws nothing in the open chat", async () => {
  const phone = await reading(20);
  const nodes = phone.articles();
  phone.requests.length = 0;
  phone.scrolls.length = 0;
  phone.server.tabs.get("2").title = "Still going";
  phone.update();
  await phone.pass(2000);
  assert.deepEqual(phone.requests.map(({ path, status }) => [path, status]), [["/tabs", 200], ["/tabs/1", 304]]);
  assert(phone.articles().every((node, n) => node === nodes[n]));
  assert.deepEqual(phone.scrolls, []);
});

test("only the message that grows is drawn again, and the page does not move", async () => {
  const phone = await reading(20);
  phone.window.scrollTo(0, 300);
  phone.scrolls.length = 0;
  const nodes = phone.articles();
  phone.server.tabs.get("1").items[19] = item(20, "Message 20 goes on");
  phone.update();
  await phone.pass(2000);
  const now = phone.articles();
  assert.equal(now.length, 20);
  assert(now.slice(0, 19).every((node, n) => node === nodes[n]));
  assert.match(now[19].textContent, /goes on/);
  assert.deepEqual(phone.scrolls, []);
});

test("a tab list that changed behind an open chat is drawn on the way back", async () => {
  const phone = await reading(5);
  phone.open("3", 1);
  phone.update();
  phone.byId.back.click();
  await phone.pass(3000);
  assert.deepEqual(phone.rows(), ["1", "2", "3"]);
});

test("the phone's Back button returns to the list, and Forward to the chat", async () => {
  const phone = await reading(5);
  assert.equal(phone.history.at, 1);
  phone.history.back();
  await phone.pass(100);
  assert.deepEqual([phone.rows(), phone.shown()], [["1", "2"], []]);
  phone.history.go(1);
  await phone.pass(100);
  assert.deepEqual(phone.shown(), range(1, 5));
  phone.byId.back.click();
  await phone.pass(100);
  assert.equal(phone.history.at, 0, "the page's own button adds no step");
  assert.deepEqual(phone.rows(), ["1", "2"]);
});

test("signing in again returns to the chat", async () => {
  const phone = new Phone(await reading(5));
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(1, 5));
  phone.history.back();
  await phone.pass(100);
  assert.deepEqual(phone.rows(), ["1", "2"]);
});

test("a tab closed on the PC says so in the list", async () => {
  const phone = await reading(5);
  phone.server.tabs.delete("1");
  phone.update();
  await phone.pass(5000);
  assert.deepEqual([phone.rows(), phone.shown(), phone.history.at], [["2"], [], 0]);
  assert.match(phone.status(), /closed or handed over/);
  phone.tap("2");
  await phone.pass(100);
  assert.equal(phone.status(), "");
});

test("after a restart of Switch the same tab number is not taken for the same chat", async () => {
  const phone = await reading(5);
  phone.server.run = "run2";
  phone.server.tabs.get("1").title = "Another chat";
  phone.update();
  await phone.pass(5000);
  assert.deepEqual([phone.rows(), phone.shown(), phone.history.at], [["1", "2"], [], 0]);
  assert.match(phone.status(), /restarted/);
  // Forward would open the number of the old run.
  phone.history.go(1);
  await phone.pass(2000);
  assert.deepEqual([phone.rows(), phone.shown()], [["1", "2"], []]);
});

test("a restart between two reads, or while signing in, is noticed too", async () => {
  const phone = await reading(5);
  const answer = phone.answer.bind(phone);
  phone.answer = async (path, options) => {
    if (path === "/tabs/1") phone.server.run = "run2";
    return answer(path, options);
  };
  phone.say("1", 1);
  phone.update();
  await phone.pass(5000);
  assert.deepEqual([phone.rows(), phone.shown()], [["1", "2"], []]);

  const before = await reading(5);
  before.server.run = "run2";
  const reloaded = new Phone(before);
  await reloaded.pass(2000);
  assert.deepEqual([reloaded.rows(), reloaded.shown()], [["1", "2"], []]);
});

test("an answer that comes after the sign-in ended is not shown", async () => {
  const phone = await reading(202);
  const answer = phone.answer.bind(phone);
  let deliver;
  phone.answer = async (path, options) => {
    const reply = await answer(path, options);
    if (path === "/tabs/1") await new Promise(resolve => { deliver = resolve; });
    return reply;
  };
  phone.say("1", 1);
  phone.update();
  await phone.pass(2000);
  phone.server.state = "signed out";
  phone.byId.earlier.click();
  await phone.settle();
  deliver();
  await phone.pass(5000);
  assert.deepEqual([phone.shown(), phone.rows()], [[], []]);
  assert.match(phone.status(), /sign-in has ended/);
});

test("a message sent as one plain text keeps its lines, one with blocks does not need to", async () => {
  const phone = new Phone();
  phone.open("1", 0);
  const plain = [{ kind: "text", value: "First.\nSecond." }];
  const blocks = [{ kind: "open", value: "p" }, ...plain, { kind: "close", value: "p" }];
  phone.server.tabs.get("1").items.push(
    { key: "1.0.0", label: "Assistant", tokens: plain },
    { key: "2.0.0", label: "Assistant", tokens: blocks },
    { key: "3.0.0", label: "Tool", tokens: plain },
  );
  await phone.pass(2000);
  phone.tap("1");
  await phone.pass(2000);
  const lines = phone.articles().map(node => node.children[1].className === "lines");
  assert.deepEqual(lines, [true, false, true]);
});

/** Half of the largest usize, from where `snapshot.rs` numbers notices; the kept pieces from a quarter. */
const HALF = 2n ** 63n - 1n;

/** A native chat whose items are numbered and marked as `snapshot.rs` does it. The window's own part
    (streaming text, notices, cards) is the copy it published last, as there. */
class Chat {
  title = "Simulated";
  generation = 1;
  mask = 0;
  stored = [];
  kept = [];
  now = { live: [], notices: [], status: null, cards: [] };
  published = structuredClone(this.now);
  /** Few, so that short chats have what long ones have in the app. */
  most = 6;

  publish() { this.published = structuredClone(this.now); }
  get end() { return this.stored.length; }
  save(blocks, id) { this.stored.push({ id, blocks }); }

  get items() {
    const { live, notices, status, cards } = this.published;
    const items = [];
    const add = (message, block, label, text, state) => {
      const key = `${message}.${block}`;
      // A long message goes on in further items.
      (text.match(/.{1,12}/gs) ?? [""]).forEach((text, piece) => items.push(marked(`${key}.${piece}`, label, text, state)));
    };
    this.stored.forEach(({ blocks }, at) => blocks.forEach(({ label, text, waits }, block) => {
      add(at + 1, block, label, text, waits ? "call" : label !== "Tool" && at + 1 === this.end ? "changing" : "");
    }));
    const known = new Set(this.stored.map(message => message.id));
    live.forEach(({ id, text }, n) => { if (!known.has(id)) add(this.end + 1, n, "Assistant", text, "changing"); });
    this.kept.filter(piece => !known.has(piece.id)).forEach(({ at, text }, n) => {
      add(at, HALF / 2n + BigInt(n), "Assistant", text, "changing");
    });
    notices.slice(-3).forEach(({ at, text }, n) => add(at ?? this.end, HALF + BigInt(n), "Notice", text, "changing"));
    items.sort((a, b) => order(a.key, b.key));
    const last = items.length ? Number(items.at(-1).key.split(".")[0]) + 1 : 1;
    if (status) add(last, 0, "Notice", status, "changing");
    cards.forEach((text, n) => add(last, n + 1, "Permission", text, "changing"));
    return items;
  }
}

function marked(key, label, text, state) {
  const row = { key, label, tokens: [{ kind: "text", value: text }] };
  if (state === "call") row.pending = key;
  if (state === "changing") row.pending = `${key}:${createHash("sha1").update(label + text).digest("hex").slice(0, 16)}`;
  return row;
}

/** What the phone shows has to be the end of the chat as it is now, with nothing left out. */
function assertShown(phone, chat, why) {
  const want = chat.items.map(item => `${item.key} ${item.label}: ${item.tokens[0].value}`);
  const shown = phone.articles().map(node => {
    const [label, text] = node.children.map(child => child.textContent);
    return `${node.dataset.key} ${label}: ${text}`;
  });
  assert(shown.length >= Math.min(chat.most, want.length), why);
  assert.deepEqual(shown, want.slice(-shown.length), why);
  assert.equal(phone.byId.earlier.hidden, shown.length === want.length, why);
}

test("half of an answer does not stay as the whole of it after the phone slept", async () => {
  const phone = new Phone();
  const chat = new Chat();
  chat.most = 100;
  for (let n = 1; n <= 4; n += 1) chat.save([{ label: "Assistant", text: `Message ${n}` }], `m${n}`);
  chat.now.live = [{ id: "m5", text: "The first" }];
  chat.now.cards = ["Bash"];
  chat.publish();
  phone.server.tabs.set("1", chat);
  await phone.pass(2000);
  phone.tap("1");
  await phone.pass(2000);
  assert.deepEqual(phone.articles().map(node => node.dataset.key), ["1.0.0", "2.0.0", "3.0.0", "4.0.0", "5.0.0", "6.1.0"]);

  phone.document.hidden = true;
  phone.document.fire("visibilitychange");
  chat.save([{ label: "Assistant", text: "The first and the last." }], "m5");
  // The newest hundred begin with the message that has the card's key.
  chat.save([{ label: "Reasoning", text: "Hm" }, { label: "Assistant", text: "Next" }], "m6");
  for (let n = 7; n <= 105; n += 1) chat.save([{ label: "Assistant", text: `Message ${n}` }], `m${n}`);
  chat.now = { live: [], notices: [], status: null, cards: [] };
  chat.publish();
  phone.document.hidden = false;
  phone.document.fire("visibilitychange");
  await phone.pass(2000);
  assertShown(phone, chat);
  phone.byId.earlier.click();
  await phone.pass(100);
  assertShown(phone, chat);
  assert(phone.byId.earlier.hidden);
});

/** A chat that goes on by chance while the phone reads it, sleeps, wakes and loads what was before. */
async function simulate(seed) {
  let state = seed;
  const chance = below => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return Math.floor((state / 2 ** 32) * below);
  };
  const phone = new Phone();
  const chat = new Chat();
  let count = 0;
  const words = () => `w${count += 1} `.repeat(1 + chance(4));
  const message = () => chat.save(Array.from({ length: 1 + chance(3) }, () => ({ label: "Assistant", text: words() })), `m${count += 1}`);
  const { now } = chat;
  const steps = [
    () => { if (now.live.length) now.live.at(-1).text += words(); else now.live.push({ id: `m${count += 1}`, text: words() }); },
    () => { if (now.live.length < 3) now.live.push({ id: now.live[0]?.id ?? `m${count += 1}`, text: words() }); },
    // The agent stores the answer; the window's copy of it goes with the next one it publishes.
    () => {
      if (!now.live.length) return;
      const blocks = now.live.map(({ text }) => ({ label: "Assistant", text: text + words() }));
      if (chance(2)) blocks.push({ label: "Tool", text: "Bash", waits: true });
      chat.save(blocks, now.live[0].id);
      now.live.length = 0;
    },
    () => {
      const calls = chat.stored.flatMap(({ blocks }) => blocks).filter(block => block.waits);
      if (calls.length) Object.assign(calls[chance(calls.length)], { waits: false, text: `Bash ${words()}` });
    },
    message,
    () => { for (let n = chance(12); n > 0; n -= 1) message(); },
    () => { const text = chat.stored.at(-1)?.blocks.at(-1); if (text?.label === "Assistant") text.text += words(); },
    // Stopped: the window keeps what the conversation does not have, until it does.
    () => { if (now.live.length && chat.end) chat.kept.push({ ...now.live.pop(), at: chat.end }); },
    () => { if (chat.kept.length && chance(3) === 0) chat.save([{ label: "Assistant", text: words() }], chat.kept[0].id); },
    () => now.notices.push({ at: null, text: words() }),
    () => { for (const notice of now.notices) notice.at ??= chat.end; },
    () => { now.notices.splice(chance(3), 9); now.notices.push({ at: null, text: words() }); },
    () => { now.status = chance(2) ? words() : null; },
    () => { if (chance(2)) now.cards.push(words()); else now.cards.shift(); },
    () => { if (chance(8) === 0) chat.mask += 1; },
    () => { if (chance(8) === 0) { chat.generation += 1; chat.stored.splice(chance(chat.end + 1)); chat.kept = []; now.notices = []; } },
  ];
  message();
  chat.publish();
  phone.server.tabs.set("1", chat);
  await phone.pass(2000);
  phone.tap("1");
  await phone.pass(2000);
  for (let round = 0; round < 25; round += 1) {
    const asleep = chance(3) === 0;
    if (asleep) {
      phone.document.hidden = true;
      phone.document.fire("visibilitychange");
    }
    for (let n = 1 + chance(5); n > 0; n -= 1) steps[chance(steps.length)]();
    if (chance(4)) chat.publish();
    if (asleep) {
      phone.document.hidden = false;
      phone.document.fire("visibilitychange");
    } else {
      phone.update();
    }
    // Sometimes Earlier is pressed while the newest page is on its way.
    const early = chance(3) === 0 && !phone.byId.earlier.hidden && !phone.byId.earlier.disabled;
    if (early) phone.byId.earlier.click();
    await phone.pass(1100);
    assertShown(phone, chat, `seed ${seed}, round ${round}`);
    if (chance(4) === 0) {
      for (let n = 0; n < 200 && !phone.byId.earlier.hidden; n += 1) {
        phone.byId.earlier.click();
        await phone.settle();
        assertShown(phone, chat, `seed ${seed}, round ${round}, Earlier`);
      }
      assert(phone.byId.earlier.hidden, `seed ${seed}, round ${round}: Earlier reaches the start`);
    }
  }
}

test("whatever a chat does, the phone shows its end as it is now", async () => {
  // More by hand: `SEEDS=5000 node --test app.test.mjs`.
  for (let seed = 1; seed <= Number(process.env.SEEDS ?? 30); seed += 1) await simulate(seed);
});

/** The phone sleeps: nothing runs, and time goes on. */
function sleep(phone, ms) {
  phone.document.hidden = true;
  phone.document.fire("visibilitychange");
  phone.now += ms;
}

const MINUTE = 60_000;

test("the page clears itself when the sign-in ends, also without a connection", async () => {
  // The phone's clock is wrong, one way or the other.
  for (const ahead of [0, 7 * MINUTE, -7 * MINUTE]) {
    const phone = new Phone();
    phone.server.ahead = 20 * MINUTE + ahead;
    phone.server.ends = phone.server.ahead + 10 * MINUTE;
    phone.open("1", 5);
    await phone.pass(2000);
    phone.tap("1");
    await phone.pass(2000);
    phone.server.state = "down";
    await phone.pass(9 * MINUTE + 50_000);
    assert.deepEqual(phone.shown(), range(1, 5), "it lasts until then");
    await phone.pass(7000);
    assert.deepEqual([phone.shown(), phone.rows()], [[], []]);
    assert(!phone.byId.title.textContent.includes("Chat 1") && !phone.byId.signin.hidden);
    assert.match(phone.status(), /sign-in has ended/);
    const asked = phone.requests.length;
    await phone.pass(10 * MINUTE);
    assert.equal(phone.requests.length, asked);
  }
});

test("a phone that slept past the end of the sign-in clears the page before anything else", async () => {
  for (const wake of ["visibilitychange", "pageshow", "online"]) {
    const phone = await reading(5);
    phone.server.ends = 10 * MINUTE;
    phone.update();
    await phone.pass(2000);
    sleep(phone, 11 * MINUTE);
    phone.server.state = "down";
    phone.document.hidden = false;
    (wake === "visibilitychange" ? phone.document : phone.window).fire(wake);
    assert.deepEqual([phone.shown(), phone.rows()], [[], []], wake);
    assert.match(phone.status(), /sign-in has ended/);
  }
});

test("a new sign-in, or a very long one, is not cut short", async () => {
  const phone = await reading(5);
  phone.server.ends = 10 * MINUTE;
  phone.update();
  await phone.pass(2000);
  phone.server.ends = 40 * 24 * 60 * MINUTE;
  phone.update();
  await phone.pass(20 * MINUTE);
  assert.deepEqual(phone.shown(), range(1, 5));
  // Longer than a timer can wait.
  phone.server.state = "down";
  sleep(phone, 39 * 24 * 60 * MINUTE);
  phone.document.hidden = false;
  phone.document.fire("visibilitychange");
  await phone.pass(2000);
  assert.deepEqual(phone.shown(), range(1, 5));
});
