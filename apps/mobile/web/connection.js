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
  already_paired: "Log out before pairing another hub."
};

export function message(error) {
  return errors[error] || "LocalHub could not complete the operation.";
}

export function androidConnection(invoke) {
  return {
    load: () => invoke("connection_status"),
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
