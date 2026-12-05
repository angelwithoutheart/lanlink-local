const L = globalThis.LanLink;
const { api } = L;

const portInput = document.getElementById("port");
const savePortButton = document.getElementById("save-port");
const testButton = document.getElementById("test-connection");
const reregisterButton = document.getElementById("reregister");
const connectionStatus = document.getElementById("connection-status");
const connectionDot = document.getElementById("connection-dot");
const tokenStatus = document.getElementById("token-status");
const tokenDot = document.getElementById("token-dot");
const extensionId = document.getElementById("extension-id");
const engineBadge = document.getElementById("engine-badge");
const version = document.getElementById("version");

function setTone(element, tone) {
  element.dataset.tone = tone;
}

function setConnection(text, tone) {
  connectionStatus.textContent = text;
  setTone(connectionStatus, tone);
  setTone(connectionDot, tone);
}

function setToken(text, tone) {
  tokenStatus.textContent = text;
  setTone(tokenDot, tone);
}

function readPort() {
  const value = Number(portInput.value);
  if (!Number.isInteger(value) || value < 1 || value > 65535) {
    throw new Error("Порт должен быть числом 1–65535");
  }
  return value;
}

async function refreshToken() {
  const token = await L.getToken();
  if (token) {
    setToken(`сохранён · …${token.slice(-4)}`, "ok");
  } else {
    setToken("не получен", "warn");
  }
}

async function savePort() {
  try {
    const port = readPort();
    await L.setPort(port);
    setConnection(`Порт ${port} сохранён.`, "ok");
  } catch (error) {
    setConnection(String(error.message || error), "error");
  }
}

async function testConnection() {
  testButton.disabled = true;
  setConnection("Проверяю 127.0.0.1…", "idle");
  try {
    const port = readPort();
    const data = await L.health(port);
    const paired = data.paired ? "телефон сопряжён" : "телефон не сопряжён";
    setConnection(
      `Связь есть: ${data.pc_name || "PC"} · ${paired}`,
      data.paired ? "ok" : "warn"
    );
  } catch (error) {
    setConnection(`Нет связи: ${error.message || error}`, "error");
  } finally {
    testButton.disabled = false;
  }
}

async function reregister() {
  reregisterButton.disabled = true;
  setToken("перерегистрация…", "idle");
  try {
    const port = readPort();
    await L.clearToken();
    const token = await L.register(port);
    setToken(`сохранён · …${token.slice(-4)}`, "ok");
    setConnection(`Токен обновлён для порта ${port}.`, "ok");
  } catch (error) {
    setToken("не получен", "error");
    setConnection(`Ошибка регистрации: ${error.message || error}`, "error");
  } finally {
    reregisterButton.disabled = false;
  }
}

async function init() {
  portInput.value = String(await L.getPort());
  extensionId.textContent = api.runtime.id;
  engineBadge.textContent = L.isGecko ? "Zen / Gecko" : "Chrome / Chromium";
  version.textContent = `LanLink ${api.runtime.getManifest().version}`;
  await refreshToken();
  savePortButton.addEventListener("click", () => void savePort());
  testButton.addEventListener("click", () => void testConnection());
  reregisterButton.addEventListener("click", () => void reregister());
  portInput.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      void savePort();
    }
  });
}

void init();
