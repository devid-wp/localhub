export const byId = id => document.getElementById(id);
const unknown = "N/A";
const number = (value, suffix = "", digits = 0) =>
  Number.isFinite(value) ? value.toFixed(digits) + suffix : unknown;
const percent = value => number(value, "%");
const temp = value => number(value, " °C", 1);
const rate = value => Number.isFinite(value) ? size(value) + "/s" : unknown;
const load = values => values?.map(value => number(value, "", 2)).join(" / ") || unknown;

function size(value) {
  if (!Number.isFinite(value)) return unknown;
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
  let i = 0;
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024;
    i++;
  }
  return number(value, " " + units[i], i ? 1 : 0);
}

function capacity(used, total) {
  return Number.isFinite(used) && Number.isFinite(total) ? size(used) + " / " + size(total) : unknown;
}

const used = cap => cap ? capacity(cap.total_bytes - cap.available_bytes, cap.total_bytes) : unknown;

function seen(ms) {
  if (!Number.isFinite(ms)) return "No sample yet";
  const seconds = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  if (seconds < 5) return "Seen just now";
  if (seconds < 60) return "Seen " + seconds + "s ago";
  if (seconds < 3600) return "Seen " + Math.floor(seconds / 60) + "m ago";
  return "Seen " + new Date(ms).toLocaleString();
}

export function text(node, value) {
  if (node.textContent !== value) node.textContent = value;
}

function el(tag, className, content) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (content) node.textContent = content;
  return node;
}

export function indicator(node, value, state) {
  text(node, value);
  if (node.dataset.state !== state) node.dataset.state = state;
}

function deviceState(node, online) {
  indicator(node, online ? "Online" : "Offline", online ? "online" : "offline");
}

function pairs(container, items, list = true) {
  for (const [index, [label, value]] of items.entries()) {
    let pair = container.children[index];
    if (!pair) {
      pair = el(list ? "div" : "span", list ? "row" : "metric");
      pair.append(el(list ? "dt" : "span", "metric-label"), el(list ? "dd" : "span", "metric-value"));
      container.append(pair);
    }
    text(pair.firstElementChild, label);
    text(pair.lastElementChild, value);
  }
  while (container.childElementCount > items.length) container.lastElementChild.remove();
}

export function deviceCards(open) {
  const nodes = new Map();
  return devices => {
    const ids = new Set(devices.map(d => d.device_id));
    for (const [id, card] of nodes) {
      if (ids.has(id)) continue;
      card.button.remove();
      nodes.delete(id);
    }
    let online = 0;
    for (const d of devices) {
      const id = d.device_id;
      let card = nodes.get(id);
      if (!card) {
        const button = el("button", "card");
        button.type = "button";
        button.addEventListener("click", () => open(id));
        const head = el("span", "card-head");
        const name = el("span", "card-name");
        const state = el("span", "pill");
        const last = el("span", "last-seen muted");
        const values = el("span", "metrics");
        head.append(name, state);
        button.append(head, last, values);
        byId("cards").append(button);
        card = { button, name, state, last, values };
        nodes.set(id, card);
      }
      online += Number(d.online);
      text(card.name, d.hostname || id.slice(0, 8));
      deviceState(card.state, d.online);
      text(card.last, seen(d.last_seen_ms));
      pairs(card.values, [
        ["CPU", percent(d.cpu_percent)], ["RAM", d.ram?.total_bytes > 0 ?
          percent((1 - d.ram.available_bytes / d.ram.total_bytes) * 100) : unknown],
        ["GPU", percent(d.gpu_percent)], ["VRAM", size(d.vram_used_bytes)],
        ["Temperature", temp(d.temperature_c)], ["Battery", percent(d.battery_percent)],
        ["Download", rate(d.rx_bps)], ["Upload", rate(d.tx_bps)]
      ], false);
    }
    text(byId("count"), devices.length ? online + " / " + devices.length + " online" : "");
    byId("empty").hidden = devices.length > 0;
  };
}

const sections = [
  ["CPU cores", "cores", core => [
    "Core " + core.id, [percent(core.percent), number(core.frequency_khz == null ? null : core.frequency_khz / 1000, " MHz")].join(" · ")
  ]],
  ["Storage mounts", "mounts", mount => [
    mount.path, mount.fs_type + " · " + capacity(mount.available_bytes, mount.total_bytes) + " available"
  ]],
  ["Disk activity", "disks", disk => [
    disk.name, "Read " + rate(disk.read_bps) + " · Write " + rate(disk.write_bps)
  ]],
  ["Network interfaces", "interfaces", nic => [
    nic.name, (nic.state || unknown) + " · ↓ " + rate(nic.rx_bps) + " · ↑ " + rate(nic.tx_bps)
  ]],
  ["Graphics", "graphics", gpu => [
    gpu.name, [percent(gpu.percent), capacity(gpu.used_bytes, gpu.total_bytes), temp(gpu.celsius),
      number(gpu.watts, " W", 1), "Fan " + number(gpu.fan_rpm, " RPM") + " / " + percent(gpu.fan_percent)].join(" · ")
  ]],
  ["Temperature sensors", "temperatures", sensor => [sensor.sensor, temp(sensor.celsius)]],
  ["Batteries", "batteries", battery => [
    battery.name, [percent(battery.percent), battery.status || unknown, number(battery.watts, " W", 1)].join(" · ")
  ]],
  ["Top processes by CPU", "cpu", process => [
    process.name + " (" + process.pid + ")", percent(process.cpu_percent) + " · " + size(process.rss_bytes)
  ]],
  ["Top processes by RAM", "ram", process => [
    process.name + " (" + process.pid + ")", size(process.rss_bytes) + " · " + percent(process.cpu_percent)
  ]]
];

export function deviceDetails() {
  const rows = sections.map(([label]) => {
    const section = el("section", "panel block");
    const list = el("dl", "rows");
    section.append(el("h2", "", label), list);
    byId("advanced").append(section);
    return list;
  });
  return d => {
    const s = d.snapshot;
    const a = s?.advanced;
    text(byId("device-name"), s?.hostname || d.device_id.slice(0, 8));
    text(byId("device-meta"), [s?.os, s?.kernel, seen(d.last_seen_ms)].filter(Boolean).join(" · "));
    deviceState(byId("device-state"), d.online);
    const note = byId("detail-note");
    note.hidden = Boolean(s && d.online);
    text(note, s ? "Device offline. Showing the last sample." : "No live sample has arrived.");
    byId("detail-data").hidden = false;
    pairs(byId("summary"), [
      ["CPU", percent(s?.cpu_percent)],
      ["Uptime", Number.isFinite(s?.uptime_seconds) ? number(s.uptime_seconds / 3600, " h", 1) : unknown],
      ["RAM used", used(s?.ram)], ["Swap used", used(s?.swap)],
      ["Root available", size(s?.root_disk?.available_bytes)],
      ["Load (1 / 5 / 15m)", load(a?.load)],
      ["Memory PSI some / full (10s)", percent(a?.memory_psi?.some?.[0]) + " / " + percent(a?.memory_psi?.full?.[0])],
      ["I/O PSI some / full (10s)", percent(a?.io_psi?.some?.[0]) + " / " + percent(a?.io_psi?.full?.[0])]
    ]);
    for (const [index, [, field, format]] of sections.entries()) {
      let values = a?.[field] || a?.processes?.[field];
      if (field === "graphics" && !values?.length) {
        values = s?.nvidia?.map((g, i) => ({
          name: "NVIDIA GPU " + (i + 1), percent: g.utilization_percent, used_bytes: g.vram_used_bytes,
          total_bytes: g.vram_total_bytes, celsius: g.temperature_c
        }));
      }
      pairs(rows[index], values?.length ? values.map(format) : [["Availability", unknown]]);
    }
  };
}

const graphs = [
  ["CPU", ["cpu_percent"], percent, 100],
  ["RAM used", ["ram_used_bytes"], size, null],
  ["GPU", ["gpu_percent"], percent, 100],
  ["Network", ["rx_bps", "tx_bps"], rate, null]
];
const colors = ["#c7aafc", "#89deb1"];

export function historyCharts() {
  let points = [];
  const charts = graphs.map(([label, keys, format, ceiling]) => {
    const chart = el("div", "panel chart");
    const header = el("div", "chart-head");
    const legend = el("span", "chart-key");
    const download = el("span");
    const upload = el("span", "chart-tx");
    legend.append(download, upload);
    header.append(el("strong", "", label), legend);
    const canvas = el("canvas");
    canvas.setAttribute("role", "img");
    const range = el("div", "chart-range");
    const first = el("span");
    const last = el("span");
    range.append(first, last);
    chart.append(header, canvas, range);
    byId("graphs").append(chart);
    return { label, keys, format, ceiling, canvas, download, upload, first, last };
  });

  function draw() {
    const time = ms => new Date(ms).toLocaleString([], {
      month: "short", day: "numeric", hour: "numeric", minute: "2-digit"
    });
    for (const c of charts) {
      const width = c.canvas.clientWidth;
      const height = c.canvas.clientHeight;
      if (!width || !height) continue;
      const ratio = Math.min(2, window.devicePixelRatio || 1);
      c.canvas.width = Math.round(width * ratio);
      c.canvas.height = Math.round(height * ratio);
      const ctx = c.canvas.getContext("2d");
      ctx.scale(ratio, ratio);
      ctx.strokeStyle = "#383444";
      ctx.lineWidth = 1;
      for (const y of [8, height / 2, height - 8]) {
        ctx.beginPath();
        ctx.moveTo(0, y);
        ctx.lineTo(width, y);
        ctx.stroke();
      }
      const values = points.flatMap(p => c.keys.map(key => p.mean?.[key])).filter(Number.isFinite);
      const last = points.at(-1);
      const latest = c.format(last?.mean?.[c.keys[0]]);
      const second = c.keys.length === 2 ? c.format(last?.mean?.[c.keys[1]]) : "";
      text(c.download, second ? "↓ " + latest : latest);
      text(c.upload, second ? " · ↑ " + second : "");
      c.canvas.setAttribute("aria-label", c.label + " history, " +
        (values.length ? "latest " + latest + (second ? " down, " + second + " up" : "") : unknown));
      text(c.first, values.length ? time(points[0].at_ms) : "");
      text(c.last, values.length && points.length > 1 ? time(last.at_ms) : "");
      if (!values.length) continue;
      const max = c.ceiling || Math.max(1, ...values);
      const firstTime = points[0].at_ms;
      const span = last.at_ms - firstTime;
      const gaps = points.slice(1).map((p, index) => p.at_ms - points[index].at_ms).sort((a, b) => a - b);
      const cadence = gaps[Math.floor(gaps.length / 2)] || 0;
      for (const [index, key] of c.keys.entries()) {
        ctx.strokeStyle = colors[index];
        ctx.fillStyle = colors[index];
        ctx.lineWidth = 1.6;
        let previous = null;
        for (const p of points) {
          const value = p.mean?.[key];
          if (!Number.isFinite(value)) {
            previous = null;
            continue;
          }
          const x = span ? 3 + (width - 6) * (p.at_ms - firstTime) / span : width / 2;
          const y = height - 8 - (height - 16) * Math.min(1, Math.max(0, value / max));
          ctx.beginPath();
          if (previous && p.at_ms - previous.ms <= cadence * 2) {
            ctx.moveTo(previous.x, previous.y);
            ctx.lineTo(x, y);
            ctx.stroke();
          } else {
            ctx.arc(x, y, 2, 0, 2 * Math.PI);
            ctx.fill();
          }
          previous = { x, y, ms: p.at_ms };
        }
      }
    }
  }

  new ResizeObserver(draw).observe(byId("graphs"));
  return samples => {
    points = samples.filter(p => Number.isFinite(p.at_ms)).slice(-120).sort((a, b) => a.at_ms - b.at_ms);
    draw();
  };
}
