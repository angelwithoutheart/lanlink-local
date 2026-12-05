if (typeof LanLink === "undefined") {
  importScripts("common.js");
}

const L = globalThis.LanLink;
const { api, call } = L;

api.action.onClicked.addListener((tab) => {
  void sendTab(tab);
});

api.commands.onCommand.addListener((command, tab) => {
  if (command === "send-current-tab") {
    void sendTab(tab ?? null);
  }
});

api.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === L.BADGE_ALARM) {
    void L.clearBadge();
  }
});

api.runtime.onStartup.addListener(() => {
  void L.clearBadge();
});

async function sendTab(providedTab) {
  try {
    const tab = await resolveTab(providedTab);
    if (!tab || typeof tab.id !== "number") {
      throw new Error("Не найдена активная вкладка");
    }
    if (!L.isSupportedUrl(tab.url)) {
      await L.showStatus("OFF");
      return;
    }

    const port = await L.getPort();
    const video = await probeVideo(tab.id);
    const payload = {
      v: 1,
      url: tab.url,
      title: tab.title || "",
      video_found: Boolean(video && video.video_found),
      request_id: L.newRequestId()
    };
    if (video && video.video_found && Number.isFinite(video.position_ms)) {
      payload.position_ms = Math.max(0, Math.floor(video.position_ms));
    }

    let token = await L.getToken();
    if (!token) {
      token = await L.register(port);
    }
    let response = await L.handoff(port, token, payload);
    if (response.status === 401) {
      await L.clearToken();
      token = await L.register(port);
      response = await L.handoff(port, token, payload);
    }
    if (response.status === 409) {
      await L.showStatus("PAIR");
      return;
    }
    if (!response.ok) {
      throw new Error(`Handoff: HTTP ${response.status}`);
    }
    const data = await response.json();
    if (!data || data.ok !== true) {
      throw new Error("Некорректный ответ сервера");
    }
    await L.showStatus(data.status === "queued" ? "WAIT" : "OK");
  } catch (error) {
    console.error("LanLink:", error);
    const offline =
      error &&
      (error.name === "AbortError" ||
        error instanceof TypeError ||
        /Failed to fetch|NetworkError|Load failed/i.test(String(error.message)));
    await L.showStatus(offline ? "OFF" : "ERR");
  }
}

async function resolveTab(providedTab) {
  if (providedTab && typeof providedTab.id === "number") {
    return providedTab;
  }
  const tabs = await call(api.tabs, "query", { active: true, currentWindow: true });
  return Array.isArray(tabs) ? tabs[0] : null;
}

async function probeVideo(tabId) {
  let results;
  try {
    results = await inspectFrames(tabId, "collect");
  } catch (error) {
    console.warn("LanLink: allFrames injection failed, retrying top frame", error);
    try {
      results = await inspectTopFrame(tabId, "collect");
    } catch (fallbackError) {
      console.warn("LanLink: video inspection unavailable", fallbackError);
      return null;
    }
  }

  const candidates = (Array.isArray(results) ? results : [])
    .map((entry) => ({
      frameId: entry.frameId,
      result: entry.result
    }))
    .filter((entry) => entry.result && entry.result.video_found)
    .sort((left, right) => videoScore(right.result) - videoScore(left.result));

  if (candidates.length === 0) {
    return null;
  }

  const winner = candidates[0];
  try {
    const paused = await pauseInFrame(tabId, winner.frameId);
    const result = paused && paused[0] ? paused[0].result : null;
    if (result && result.video_found) {
      return {
        video_found: true,
        position_ms: result.position_ms
      };
    }
  } catch (error) {
    console.warn("LanLink: pause in selected frame failed", error);
  }
  return {
    video_found: true,
    position_ms: winner.result.current_time_ms
  };
}

function videoScore(result) {
  return (
    (result.playing ? 1_000_000_000 : 0) +
    (result.current_time_ms > 0 ? 1_000_000 : 0) +
    (Number.isFinite(result.area) ? result.area : 0)
  );
}

function inspectFrames(tabId, mode) {
  return call(api.scripting, "executeScript", {
    target: { tabId, allFrames: true },
    func: lanlinkVideoProbe,
    args: [mode]
  });
}

function inspectTopFrame(tabId, mode) {
  return call(api.scripting, "executeScript", {
    target: { tabId },
    func: lanlinkVideoProbe,
    args: [mode]
  });
}

function pauseInFrame(tabId, frameId) {
  return call(api.scripting, "executeScript", {
    target: { tabId, frameIds: [frameId] },
    func: lanlinkVideoProbe,
    args: ["pause"]
  });
}

/**
 * Self-contained injected probe. It must not reference background.js scope.
 * Runs in every accessible frame and inspects open shadow roots.
 */
function lanlinkVideoProbe(mode) {
  const seen = new Set();
  const videos = [];

  const visit = (root) => {
    if (!root || typeof root.querySelectorAll !== "function") {
      return;
    }
    for (const video of root.querySelectorAll("video")) {
      if (!seen.has(video)) {
        seen.add(video);
        videos.push(video);
      }
    }
    for (const element of root.querySelectorAll("*")) {
      if (element.shadowRoot) {
        visit(element.shadowRoot);
      }
    }
  };

  const visibleArea = (video) => {
    const rect = video.getBoundingClientRect();
    if (!rect || rect.width < 2 || rect.height < 2) {
      return 0;
    }
    const style = getComputedStyle(video);
    if (
      style.display === "none" ||
      style.visibility === "hidden" ||
      Number(style.opacity) === 0
    ) {
      return 0;
    }
    const left = Math.max(0, rect.left);
    const top = Math.max(0, rect.top);
    const right = Math.min(window.innerWidth, rect.right);
    const bottom = Math.min(window.innerHeight, rect.bottom);
    return Math.max(0, right - left) * Math.max(0, bottom - top);
  };

  const isPlaying = (video) => !video.paused && !video.ended;

  const choose = () => {
    visit(document);
    let best = null;
    let bestScore = -1;
    let bestArea = 0;
    for (const video of videos) {
      const area = visibleArea(video);
      if (area <= 0) {
        continue;
      }
      const playing = isPlaying(video);
      const currentTime = Number.isFinite(video.currentTime) ? video.currentTime : 0;
      const score =
        (playing ? 1_000_000_000 : 0) +
        (currentTime > 0 ? 1_000_000 : 0) +
        area;
      if (score > bestScore) {
        best = video;
        bestScore = score;
        bestArea = area;
      }
    }
    if (!best) {
      return null;
    }
    return {
      video: best,
      playing: isPlaying(best),
      area: bestArea,
      current_time_ms: Math.max(0, Math.floor(Number(best.currentTime || 0) * 1000))
    };
  };

  const selected = choose();
  if (!selected) {
    return { video_found: false };
  }
  if (mode === "pause") {
    try {
      selected.video.pause();
    } catch (_) {
      // Some players reject pause(); still report the current position.
    }
    return {
      video_found: true,
      paused: selected.video.paused,
      position_ms: Math.max(
        0,
        Math.floor(Number(selected.video.currentTime || 0) * 1000)
      )
    };
  }
  return {
    video_found: true,
    playing: selected.playing,
    area: selected.area,
    current_time_ms: selected.current_time_ms
  };
}
