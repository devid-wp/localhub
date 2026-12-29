import { message } from "./connection.js";
import { clipboardView } from "./clipboard.js";
import { byId, text, indicator, deviceCards, deviceDetails, historyCharts } from "./views.js";

const REFRESH_MS = 3000;
const HISTORY_MS = 15000;
const MAX_BACKOFF_MS = 30000;

export function startMonitor(client) {
  const setup = byId("setup");
  const status = byId("status");
  const tabs = byId("tabbar");
  const refresh = byId("refresh");
  const notice = byId("notice");
  const enrollment = byId("enrollment");
  const relocate = byId("relocate");
  const reset = byId("reset");
  const scan = byId("scan");
  const scanAgain = byId("scan-again");
  const confirm = byId("confirm");
  const discard = byId("discard");

  let origin = null;
  let route = { screen: "overview" };
  let routeRevision = 0;
  let historyDue = 0;
  let backoff = REFRESH_MS;
  let timer;
  let pending = false;
  let queued = false;
  let active = true;
  let changingConnection = false;
  const cards = deviceCards(id => navigate({ screen: "detail", id }));
  const details = deviceDetails();
  const graph = historyCharts();
  const clipboard = clipboardView(client.clipboard, requestRefresh,
    () => route.screen === "clipboard" && canPoll());

  function report(value = "") {
    text(notice, value);
    notice.hidden = !value;
    notice.dataset.docked = String(Boolean(origin));
    // Move actionable errors beside the form; a sticky footer is easier to see on Devices.
    const section = origin ? byId(route.screen) : setup;
    if (!origin || route.screen === "settings") section.prepend(notice);
    else section.append(notice);
  }

  function show() {
    setup.hidden = Boolean(origin);
    tabs.hidden = !origin;
    refresh.hidden = !origin;
    for (const screen of ["overview", "detail", "clipboard", "settings"]) {
      byId(screen).hidden = !origin || route.screen !== screen;
    }
    for (const [id, current] of [
      ["tab-devices", route.screen === "overview" || route.screen === "detail"],
      ["tab-clipboard", route.screen === "clipboard"], ["tab-connection", route.screen === "settings"]
    ]) {
      if (current) byId(id).setAttribute("aria-current", "page");
      else byId(id).removeAttribute("aria-current");
    }
    if (origin && route.screen === "settings") relocate.elements.origin.value = origin;
  }

  function applyRoute(next) {
    const changedDevice = route.id !== next.id;
    if (route.screen === "clipboard" && next.screen !== "clipboard") clipboard.clear();
    route = next;
    routeRevision++;
    show();
    report();
    if (changedDevice && next.screen === "detail") {
      text(byId("device-name"), "Device");
      text(byId("device-meta"), "");
      indicator(byId("device-state"), "Waiting", "wait");
      byId("detail-data").hidden = true;
      byId("detail-note").hidden = true;
      text(byId("history-note"), "Loading hub aggregates…");
      graph([]);
      historyDue = 0;
    }
    window.scrollTo(0, 0);
    requestRefresh();
  }

  function navigate(next) {
    if (next.screen === route.screen && next.id === route.id) return;
    if (next.screen === "overview") {
      window.history.back();
      return;
    }
    if (route.screen === "overview") window.history.pushState(next, "");
    else window.history.replaceState(next, "");
    applyRoute(next);
  }

  function canPoll() {
    return origin && active && !document.hidden && !changingConnection;
  }

  function requestRefresh() {
    clearTimeout(timer);
    if (!canPoll()) return;
    if (pending) queued = true;
    else void poll();
  }

  function setForeground(value) {
    active = value;
    if (value) {
      backoff = REFRESH_MS;
      requestRefresh();
    } else {
      clipboard.clear();
      queued = false;
      clearTimeout(timer);
    }
  }

  async function poll() {
    if (!canPoll() || pending) return;
    pending = true;
    refresh.disabled = true;
    const current = route;
    const revision = routeRevision;
    let delay = REFRESH_MS;
    try {
      if (current.screen === "detail") {
        const device = await client.device(current.id);
        if (revision !== routeRevision || !canPoll()) return;
        details(device);
        if (performance.now() >= historyDue) {
          historyDue = performance.now() + HISTORY_MS;
          try {
            const points = await client.history(current.id);
            if (revision !== routeRevision || !canPoll()) return;
            graph(points);
            text(byId("history-note"), points.length ? "Hub aggregates · up to 120 points" : "No stored history yet.");
          } catch (error) {
            if (error === "unauthorized") throw error;
            if (revision === routeRevision && canPoll()) {
              text(byId("history-note"), "History unavailable. Retrying shortly.");
            }
          }
        }
      } else if (current.screen === "clipboard") {
        const inbox = await client.clipboard.state();
        if (revision !== routeRevision || !canPoll()) return;
        clipboard.show(inbox);
      } else {
        const devices = await client.devices();
        if (revision !== routeRevision || !canPoll()) return;
        cards(devices);
      }
      indicator(status, "Connected", "online");
      backoff = REFRESH_MS;
      if (!notice.hidden && notice.dataset.poll === "true") report();
    } catch (error) {
      if (revision !== routeRevision || !canPoll()) return;
      if (current.screen === "clipboard") clipboard.clear();
      if (error === "unauthorized") {
        await logout(message(error));
      } else if (error === "not_found" && current.screen === "detail") {
        indicator(status, "Connected", "online");
        indicator(byId("device-state"), "Unavailable", "offline");
        byId("detail-data").hidden = true;
        byId("detail-note").hidden = false;
        text(byId("detail-note"), message(error));
      } else {
        delay = Math.min(backoff * 2, MAX_BACKOFF_MS);
        backoff = delay;
        indicator(status, "Reconnecting", "offline");
        notice.dataset.poll = "true";
        report(message(error));
      }
    } finally {
      pending = false;
      refresh.disabled = false;
      const next = queued ? 0 : delay;
      queued = false;
      if (canPoll()) timer = setTimeout(poll, next);
    }
  }

  function showReview(data) {
    byId("scan-start").hidden = Boolean(data);
    byId("scan-confirm").hidden = !data;
    text(byId("qr-origin"), data?.origin || "");
    text(byId("qr-fingerprint"), data?.fingerprint || "");
  }

  function connected(value) {
    origin = value;
    changingConnection = false;
    if (value) {
      indicator(status, "Connecting", "wait");
      requestRefresh();
    } else {
      indicator(status, "Setup needed", "wait");
    }
    show();
  }

  async function logout(reason = "") {
    changingConnection = true;
    clearTimeout(timer);
    queued = false;
    routeRevision++;
    origin = null;
    showReview(null);
    cards([]);
    graph([]);
    clipboard.clear();
    route = { screen: "overview" };
    window.history.replaceState(route, "");
    show();
    try {
      await client.logout();
      reset.hidden = true;
      connected(null);
      report(reason);
    } catch (error) {
      reset.hidden = false;
      connected(null);
      report(message(error));
    }
  }

  async function perform(button, operation, accept = connected) {
    if (changingConnection || button.disabled) return;
    button.disabled = true;
    changingConnection = true;
    clearTimeout(timer);
    queued = false;
    routeRevision++;
    report();
    delete notice.dataset.poll;
    try {
      const value = await operation();
      changingConnection = false;
      accept(value);
    } catch (error) {
      changingConnection = false;
      if (error === "unauthorized") {
        await logout(message(error));
      } else {
        report(message(error));
        requestRefresh();
      }
    } finally {
      button.disabled = false;
    }
  }

  for (const button of [scan, scanAgain]) {
    button.addEventListener("click", () => {
      void perform(button, async () => {
        showReview(null);
        return client.scan();
      }, showReview);
    });
  }
  confirm.addEventListener("click", () => {
    void perform(confirm, async () => {
      try {
        return await client.confirm();
      } finally {
        showReview(null);
      }
    });
  });
  discard.addEventListener("click", () => void perform(discard, client.discard, () => showReview(null)));
  enrollment.addEventListener("submit", event => {
    event.preventDefault();
    void perform(enrollment.querySelector("button[type=submit]"), async () => {
      const fields = enrollment.elements;
      const value = await client.enroll(fields.origin.value, fields.certificate.files[0],
        fields.fingerprint.value, fields.label.value);
      enrollment.reset();
      return value;
    });
  });
  relocate.addEventListener("submit", event => {
    event.preventDefault();
    void perform(relocate.querySelector("button[type=submit]"), () => client.reconnect(relocate.elements.origin.value));
  });
  byId("logout").addEventListener("click", () => void logout());
  reset.addEventListener("click", () => void logout());
  refresh.addEventListener("click", () => {
    backoff = REFRESH_MS;
    historyDue = 0;
    requestRefresh();
  });
  byId("tab-devices").addEventListener("click", () => navigate({ screen: "overview" }));
  byId("tab-clipboard").addEventListener("click", () => navigate({ screen: "clipboard" }));
  byId("tab-connection").addEventListener("click", () => navigate({ screen: "settings" }));
  byId("back").addEventListener("click", () => navigate({ screen: "overview" }));
  window.addEventListener("popstate", event => applyRoute(event.state || { screen: "overview" }));
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) clipboard.clear();
    requestRefresh();
  });
  window.addEventListener("localhub-pause", () => setForeground(false));
  window.addEventListener("localhub-resume", () => setForeground(true));
  window.history.replaceState(route, "");

  void client.load().then(connected).catch(error => {
    reset.hidden = false;
    connected(null);
    report(message(error));
  });
}
