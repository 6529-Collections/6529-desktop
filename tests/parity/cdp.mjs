// Minimal Chrome DevTools Protocol client. No dependencies: Node 22+ has a
// global WebSocket and fetch. Works against WebView2 (6529 Desktop started
// with --remote-debugging-port) and against any Chromium started the same way.

export async function listTargets(port, host = "127.0.0.1") {
  const res = await fetch(`http://${host}:${port}/json/list`);
  if (!res.ok) throw new Error(`CDP /json/list answered ${res.status}`);
  return res.json();
}

/** Waits until the debug port answers with a page whose URL starts with `prefix`. */
export async function waitForPage(port, prefix, timeoutMs = 90_000) {
  const deadline = Date.now() + timeoutMs;
  let last = [];
  while (Date.now() < deadline) {
    try {
      last = await listTargets(port);
      const page = last.find((t) => t.type === "page" && t.url.startsWith(prefix));
      if (page) return page;
    } catch {
      // port not open yet
    }
    await sleep(500);
  }
  throw new Error(`no page target ${prefix}* on port ${port}; saw ${last.map((t) => t.url).join(", ")}`);
}

export function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export class CdpSession {
  #ws;
  #nextId = 1;
  #pending = new Map();
  #listeners = new Map();
  #closed = false;

  get closed() {
    return this.#closed;
  }

  static async connect(webSocketUrl) {
    const session = new CdpSession();
    session.#ws = new WebSocket(webSocketUrl);
    await new Promise((resolve, reject) => {
      session.#ws.onopen = resolve;
      session.#ws.onerror = () => reject(new Error(`could not open ${webSocketUrl}`));
    });
    session.#ws.onmessage = (event) => session.#onMessage(JSON.parse(event.data));
    session.#ws.onclose = () => {
      session.#closed = true;
      for (const { reject } of session.#pending.values()) reject(new Error("CDP socket closed"));
      session.#pending.clear();
    };
    return session;
  }

  #onMessage(msg) {
    if (msg.id !== undefined) {
      const entry = this.#pending.get(msg.id);
      if (!entry) return;
      this.#pending.delete(msg.id);
      if (msg.error) entry.reject(new Error(`${entry.method}: ${msg.error.message}`));
      else entry.resolve(msg.result);
      return;
    }
    for (const fn of this.#listeners.get(msg.method) ?? []) {
      try {
        fn(msg.params ?? {});
      } catch (err) {
        console.error(`listener for ${msg.method} failed:`, err);
      }
    }
  }

  send(method, params = {}, timeoutMs = 60_000) {
    const id = this.#nextId++;
    if (this.#closed) return Promise.reject(new Error("CDP socket closed"));
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        if (this.#pending.delete(id)) reject(new Error(`${method}: timed out after ${timeoutMs} ms`));
      }, timeoutMs);
      this.#pending.set(id, {
        method,
        resolve: (v) => (clearTimeout(timer), resolve(v)),
        reject: (e) => (clearTimeout(timer), reject(e)),
      });
      this.#ws.send(JSON.stringify({ id, method, params }));
    });
  }

  on(method, fn) {
    if (!this.#listeners.has(method)) this.#listeners.set(method, new Set());
    this.#listeners.get(method).add(fn);
    return () => this.#listeners.get(method)?.delete(fn);
  }

  /** Resolves with the next event `method` matching `predicate`, or rejects after `timeoutMs`. */
  waitFor(method, predicate = () => true, timeoutMs = 30_000) {
    return new Promise((resolve, reject) => {
      const off = this.on(method, (params) => {
        if (!predicate(params)) return;
        clearTimeout(timer);
        off();
        resolve(params);
      });
      const timer = setTimeout(() => {
        off();
        reject(new Error(`timed out waiting for ${method}`));
      }, timeoutMs);
    });
  }

  /** Runtime.evaluate with awaitPromise; returns the value or throws the page exception. */
  async evaluate(expression, { timeoutMs = 30_000, userGesture = false } = {}) {
    const r = await this.send(
      "Runtime.evaluate",
      { expression, awaitPromise: true, returnByValue: true, userGesture },
      timeoutMs,
    );
    if (r.exceptionDetails) {
      const d = r.exceptionDetails;
      throw new Error(d.exception?.description ?? d.text ?? "evaluation failed");
    }
    return r.result?.value;
  }

  close() {
    try {
      this.#ws.close();
    } catch {
      // already closed
    }
  }
}
