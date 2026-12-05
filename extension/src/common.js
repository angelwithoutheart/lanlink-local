/* Shared LanLink browser API. Loaded by background.js and options.html. */
globalThis.LanLink = (() => {
  const api = globalThis.browser ?? globalThis.chrome;
  if (!api) {
    throw new Error("WebExtension API is unavailable");
  }
  const isGecko = Boolean(globalThis.browser);
  const DEFAULT_PORT = 47821;
  const PORT_KEY = "lanlink_port";
  const TOKEN_KEY = "lanlink_token";
  const BADGE_ALARM = "lanlink-badge-clear";
  const REQUEST_TIMEOUT_MS = 2500;

  const STATUS = {
    OK: { text: "OK", color: "#15803D" },
    WAIT: { text: "WAIT", color: "#B45309" },
    PAIR: { text: "PAIR", color: "#B45309" },
    OFF: { text: "OFF", color: "#4B5563" },
    ERR: { text: "ERR", color: "#B91C1C" }
  };

  /**
   * Gecko exposes promise-based browser.*; Chromium uses callbacks here.
   * Both paths are normalized to a Promise and never leak runtime.lastError.
   */
  function call(area, method, ...args) {
    if (!area || typeof area[method] !== "function") {
      return Promise.reject(new Error(`API method is unavailable: ${method}`));
    }
    if (isGecko) {
      try {
        return Promise.resolve(area[method](...args));
      } catch (error) {
        return Promise.reject(error);
      }
    }
    return new Promise((resolve, reject) => {
      let settled = false;
      const done = (value) => {
        if (settled) {
          return;
        }
        settled = true;
        const lastError = api.runtime && api.runtime.lastError;
        if (lastError) {
          reject(new Error(lastError.message));
        } else {
          resolve(value);
        }
      };
      try {
        const maybePromise = area[method](...args, done);
        if (maybePromise && typeof maybePromise.then === "function") {
          maybePromise.then(done, (error) => {
            if (!settled) {
              settled = true;
              reject(error);
            }
          });
        }
      } catch (error) {
        if (!settled) {
          settled = true;
          reject(error);
        }
      }
    });
  }

  async function storageGet(key) {
    const stored = await call(api.storage.local, "get", key);
    return stored ? stored[key] : undefined;
  }

  async function getPort() {
    const value = Number(await storageGet(PORT_KEY));
    return Number.isInteger(value) && value >= 1 && value <= 65535 ? value : DEFAULT_PORT;
  }

  async function setPort(port) {
    const value = Number(port);
    if (!Number.isInteger(value) || value < 1 || value > 65535) {
      throw new Error("Порт должен быть числом 1–65535");
    }
    await call(api.storage.local, "set", { [PORT_KEY]: value });
    return value;
  }

  async function getToken() {
    const value = await storageGet(TOKEN_KEY);
    return typeof value === "string" && value ? value : null;
  }

  async function setToken(token) {
    await call(api.storage.local, "set", { [TOKEN_KEY]: token });
  }

  async function clearToken() {
    await call(api.storage.local, "remove", TOKEN_KEY);
  }

  function baseUrl(port) {
    return `http://127.0.0.1:${port}`;
  }

  async function fetchWithTimeout(url, options = {}, timeoutMs = REQUEST_TIMEOUT_MS) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), timeoutMs);
    try {
      return await fetch(url, {
        ...options,
        signal: controller.signal,
        cache: "no-store"
      });
    } finally {
      clearTimeout(timer);
    }
  }

  function extensionHeaders(extra = {}) {
    return {
      "X-LanLink-Extension-Id": api.runtime.id,
      ...extra
    };
  }

  async function register(port) {
    const response = await fetchWithTimeout(`${baseUrl(port)}/v1/extension/register`, {
      method: "POST",
      headers: extensionHeaders({ "Content-Type": "application/json" }),
      body: JSON.stringify({
        v: 1,
        app_version: api.runtime.getManifest().version,
        request_id: newRequestId()
      })
    });
    if (!response.ok) {
      const error = new Error(`Регистрация: HTTP ${response.status}`);
      error.status = response.status;
      throw error;
    }
    const data = await response.json();
    if (!data || data.ok !== true || typeof data.token !== "string" || !data.token) {
      throw new Error("Сервер не вернул токен");
    }
    await setToken(data.token);
    await setPort(port);
    return data.token;
  }

  function handoff(port, token, payload) {
    return fetchWithTimeout(`${baseUrl(port)}/v1/handoff/to-phone`, {
      method: "POST",
      headers: extensionHeaders({
        "Content-Type": "application/json",
        Authorization: `Bearer ${token}`
      }),
      body: JSON.stringify(payload)
    });
  }

  async function health(port) {
    const response = await fetchWithTimeout(`${baseUrl(port)}/v1/health`, {
      method: "GET",
      headers: extensionHeaders()
    });
    if (!response.ok) {
      throw new Error(`HTTP ${response.status}`);
    }
    return response.json();
  }

  function newRequestId() {
    if (globalThis.crypto && typeof globalThis.crypto.randomUUID === "function") {
      return globalThis.crypto.randomUUID();
    }
    return `${Date.now()}-${Math.random().toString(16).slice(2)}`;
  }

  async function showStatus(name) {
    const status = STATUS[name] ?? STATUS.ERR;
    await call(api.action, "setBadgeBackgroundColor", { color: status.color });
    await call(api.action, "setBadgeText", { text: status.text });
    try {
      api.alarms.create(BADGE_ALARM, { when: Date.now() + 3000 });
    } catch (_) {
      // Badge is cosmetic; do not fail the handoff because of alarms.
    }
  }

  async function clearBadge() {
    await call(api.action, "setBadgeText", { text: "" });
  }

  function isSupportedUrl(url) {
    return typeof url === "string" && /^https?:\/\//i.test(url);
  }

  return {
    api,
    isGecko,
    DEFAULT_PORT,
    BADGE_ALARM,
    STATUS,
    call,
    getPort,
    setPort,
    getToken,
    setToken,
    clearToken,
    baseUrl,
    fetchWithTimeout,
    register,
    handoff,
    health,
    newRequestId,
    showStatus,
    clearBadge,
    isSupportedUrl
  };
})();
