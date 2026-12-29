import { androidConnection } from "./connection.js";
import { startMonitor } from "./monitor.js";

const invoke = window.__TAURI__?.core?.invoke;
if (invoke) startMonitor(androidConnection(invoke));
