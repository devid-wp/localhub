const errors = {
  address: "Enter the hub’s HTTPS origin, including its LAN port.",
  fingerprint: "The CA file does not match the independent SHA-256 fingerprint.",
  certificate: "Import the hub’s public ca.der certificate.",
  pairing_code: "Enter a viewer code beginning with lhvc_.",
  pairing_rejected: "The hub rejected the pairing. Request a fresh viewer code and check the label.",
  unauthorized: "Viewer access ended. Ask the owner for a new code.",
  not_found: "This device is no longer available.",
  busy: "The hub is busy. Retrying shortly.",
  unreachable: "The hub could not be reached securely. Check Wi-Fi, address and certificate.",
  invalid_response: "The hub returned an unexpected response.",
  storage: "The Android credential store could not complete the operation.",
  cancelled: "Pairing cancelled.",
  already_paired: "Forget the current hub before pairing another.",
  invalid_qr: "This is not a valid LocalHub pairing QR. Scan a fresh code.",
  qr_expired: "The QR has expired or the clocks differ. Ask the owner for a fresh code.",
  qr_fingerprint: "The QR certificate does not match its fingerprint. Scan a fresh code from the owner.",
  camera_denied: "Camera access was denied. Allow it in Android settings or use manual connection.",
  camera_unavailable: "The camera is unavailable. Use manual connection.",
  scan_timed_out: "The camera timed out. Tap Scan QR to try again."
};

export function message(error) {
  return errors[error] || "LocalHub could not complete the operation.";
}

export function androidConnection(invoke) {
  return {
    load: () => invoke("connection_status"),
    scan: () => invoke("scan_viewer"),
    confirm: () => invoke("confirm_viewer"),
    discard: () => invoke("discard_scan"),
    enroll: async (origin, file, fingerprint, label) => {
      if (!file || file.size < 1 || file.size > 16384) throw "certificate";
      const ca = Array.from(new Uint8Array(await file.arrayBuffer()));
      return invoke("enroll_viewer", { origin, ca, fingerprint, label });
    },
    reconnect: origin => invoke("reconnect_viewer", { origin }),
    logout: () => invoke("logout_viewer"),
    devices: () => invoke("viewer_devices"),
    device: id => invoke("viewer_device", { id }),
    history: id => invoke("viewer_history", { id })
  };
}
