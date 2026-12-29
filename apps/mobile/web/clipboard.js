import { message } from "./connection.js";
import { byId, text } from "./views.js";

function element(tag, label) {
  const node = document.createElement(tag);
  if (label) node.textContent = label;
  return node;
}

function button(label, action) {
  const node = element("button", label);
  node.type = "button";
  node.addEventListener("click", action);
  return node;
}

export function clipboardView(api, refresh, visible) {
  const form = byId("clipboard-send");
  const selector = byId("clipboard-recipient");
  const sendButton = byId("clipboard-paste");
  const note = byId("clipboard-state");
  const feedback = byId("clipboard-feedback");
  const container = byId("clipboard-messages");
  const inbox = byId("clipboard-inbox");
  let recipientKey = "";
  let recipients = new Map();
  let rows = new Map();
  let preview;
  let timer;
  let busy = false;
  let revision = 0;

  function report(value = "") {
    text(feedback, value);
    feedback.hidden = !value;
  }

  function closePreview() {
    clearTimeout(timer);
    if (preview) {
      preview.output.textContent = "";
      preview.output.hidden = true;
      preview = undefined;
    }
  }

  function controls() {
    sendButton.disabled = busy || !recipients.has(selector.value);
    for (const row of rows.values()) {
      for (const control of row.controls) control.disabled = busy;
    }
  }

  async function action(operation) {
    if (busy || !visible()) return;
    const before = revision;
    busy = true;
    controls();
    report();
    try {
      await operation(before);
    } catch (error) {
      closePreview();
      if (before === revision && visible()) report(message(error));
      refresh();
    } finally {
      busy = false;
      controls();
    }
  }

  function createRow(id) {
    const root = element("article");
    root.className = "clipboard-message";
    const sender = element("strong");
    const info = element("p");
    info.className = "muted";
    const output = element("pre");
    output.className = "clipboard-preview";
    output.hidden = true;
    const actions = element("div");
    actions.className = "scan-actions";
    const controls = [
      button("Preview", () => void action(async before => {
        closePreview();
        const start = performance.now();
        const result = await api.preview(id);
        if (!visible() || revision !== before || !rows.has(id)) return;
        const remaining = result.remaining_ms - (performance.now() - start);
        if (remaining <= 0) {
          report("This transfer has expired.");
          refresh();
          return;
        }
        text(output, result.text);
        output.hidden = false;
        preview = { id, output };
        timer = setTimeout(() => {
          closePreview();
          refresh();
        }, remaining);
      })),
      button("Copy", () => void action(async before => {
        closePreview();
        await api.accept(id);
        if (revision === before && visible()) report("Copied to the clipboard.");
        refresh();
      })),
      button("Dismiss", () => void action(async before => {
        closePreview();
        await api.dismiss(id);
        if (revision === before && visible()) report("Transfer dismissed.");
        refresh();
      }))
    ];
    actions.append(...controls);
    root.append(sender, info, output, actions);
    container.append(root);
    return { root, sender, info, controls };
  }

  function show(state) {
    text(note, state.enabled ? "Send or receive plain text." : "Clipboard is disabled for this phone. Ask the hub owner to grant access.");
    form.hidden = !state.enabled;
    inbox.hidden = !state.enabled;
    const key = JSON.stringify(state.recipients);
    if (key !== recipientKey) {
      recipientKey = key;
      const selected = selector.value;
      const placeholder = element("option", "Choose a device");
      placeholder.value = "";
      selector.replaceChildren(placeholder);
      recipients = new Map();
      for (const { label, peer } of state.recipients) {
        const option = element("option", label + " · " + peer.kind + " " + peer.id.slice(0, 8));
        const id = peer.kind + ":" + peer.id;
        option.value = id;
        selector.append(option);
        recipients.set(id, peer);
      }
      selector.value = recipients.has(selected) ? selected : "";
    }
    const active = new Set(state.incoming.map(item => item.id));
    for (const [id, row] of rows) {
      if (active.has(id)) continue;
      if (preview?.id === id) closePreview();
      row.root.remove();
      rows.delete(id);
    }
    for (const item of state.incoming) {
      const row = rows.get(item.id) || createRow(item.id);
      rows.set(item.id, row);
      text(row.sender, item.sender.label);
      text(row.info, item.bytes + " bytes · " + Math.ceil(item.remaining_ms / 1000) + "s left");
    }
    byId("clipboard-empty").hidden = rows.size > 0;
    controls();
  }

  function clear() {
    revision++;
    closePreview();
    rows = new Map();
    container.replaceChildren();
    form.hidden = true;
    inbox.hidden = true;
    text(note, "Checking clipboard access…");
    report();
  }

  selector.addEventListener("change", controls);
  form.addEventListener("submit", event => {
    event.preventDefault();
    const to = recipients.get(selector.value);
    if (!to) return;
    void action(async before => {
      await api.send(to);
      if (revision === before && visible()) report("Text sent. It expires in 60 seconds.");
      refresh();
    });
  });

  return { show, clear };
}
