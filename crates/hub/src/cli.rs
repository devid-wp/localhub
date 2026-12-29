use localhub_core::{
    Error, fingerprint, now_ms,
    viewer_qr::{MAX_TEXT, Pairing},
};
use qrcode::{EcLevel, QrCode, render::unicode::Dense1x2};
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;

fn client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
}
fn number(v: &Value, scale: f64) -> String {
    v.as_f64()
        .map(|n| format!("{:.1}", n / scale))
        .unwrap_or_else(|| "—".into())
}
fn status(device: &Value) -> Result<(), Error> {
    let id = device["device_id"].as_str().ok_or("invalid device ID")?;
    let name = device["snapshot"]["hostname"].as_str().unwrap_or("—");
    let state = if device["online"] == true {
        "online"
    } else {
        "offline"
    };
    let seen = device["last_seen_ms"]
        .as_u64()
        .map(|n| format!("{}s ago", now_ms().saturating_sub(n) / 1000))
        .unwrap_or_else(|| "no sample".into());
    println!("{id}  {state:<7}  {name}  {seen}");
    Ok(())
}
fn metrics(d: &Value) -> Result<(), Error> {
    status(d)?;
    if d["online"] != true {
        return Ok(());
    }
    let s = &d["snapshot"];
    let a = &s["advanced"];
    let gib = 1073741824.;
    println!(
        "CPU {}%   load (1m) {}   RAM available {} GiB   swap available {} GiB",
        number(&s["cpu_percent"], 1.),
        number(&a["load"][0], 1.),
        number(&s["ram"]["available_bytes"], gib),
        number(&s["swap"]["available_bytes"], gib)
    );
    println!(
        "Root available {} GiB   memory PSI {}%   I/O PSI {}%",
        number(&s["root_disk"]["available_bytes"], gib),
        number(&a["memory_psi"]["some"][0], 1.),
        number(&a["io_psi"]["some"][0], 1.)
    );
    for (key, first, second, label) in [
        ("interfaces", "rx_bps", "tx_bps", "RX/TX B/s"),
        ("disks", "read_bps", "write_bps", "read/write B/s"),
        ("graphics", "percent", "celsius", "GPU % / °C"),
        ("batteries", "percent", "watts", "charge % / W"),
    ] {
        for row in a[key].as_array().into_iter().flatten() {
            println!(
                "{}   {} / {}   {}",
                row["name"].as_str().unwrap_or("—"),
                number(&row[first], 1.),
                number(&row[second], 1.),
                label
            );
        }
    }
    Ok(())
}
fn history(rows: &[Value]) {
    println!("Unix ms        samples  CPU %   RAM used MiB   RX B/s   TX B/s");
    for row in rows {
        let m = &row["mean"];
        println!(
            "{}  {:>7}  {:>5}   {:>12}   {:>6}   {:>6}",
            row["at_ms"],
            row["samples"].as_u64().unwrap_or_default(),
            number(&m["cpu_percent"], 1.),
            number(&m["ram_used_bytes"], 1048576.),
            number(&m["rx_bps"], 1.),
            number(&m["tx_bps"], 1.)
        );
    }
    if rows.is_empty() {
        println!("No history in this range")
    }
}
async fn doctor(report: &Value) -> Result<(), Error> {
    println!("Owner API connected and authenticated");
    println!(
        "SQLite ready={}   dropped={}   batch={}s",
        report["storage"], report["dropped"], report["flush_secs"]
    );
    println!(
        "Storage errors={}   Last durable batch Unix ms {}",
        report["storage_errors"].as_u64().unwrap_or(0),
        report["last_commit_ms"]
            .as_u64()
            .map_or_else(|| "unavailable".into(), |n| n.to_string())
    );
    if let Ok(info) = rustix::fs::statvfs(localhub_core::private_dir("hub")?) {
        println!(
            "Hub state available {} MiB",
            info.f_frsize.saturating_mul(info.f_bavail) / 1048576
        );
    }
    for field in ["ca_expires_unix", "server_expires_unix"] {
        if let Some(epoch) = report["tls"][field].as_i64() {
            let expires = time::OffsetDateTime::from_unix_timestamp(epoch)?;
            let left = expires - time::OffsetDateTime::now_utc();
            println!(
                "{field}={epoch}   {}   {} days remaining",
                expires.date(),
                left.whole_days()
            );
        }
    }
    for tier in report["tiers"].as_array().into_iter().flatten() {
        println!(
            "{}s aggregates retained {} hours",
            tier[0],
            number(&tier[1], 3600000.)
        );
    }
    if let Some(addr) = report["lan"].as_str() {
        let addr: std::net::SocketAddrV4 = addr.parse()?;
        if !addr.ip().is_private() && !addr.ip().is_loopback() {
            return Err("invalid listener".into());
        }
        let ca = localhub_core::private_read(&localhub_core::private_dir("hub")?.join("ca.der"))?;
        let response = client()
            .https_only(true)
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_der(&ca)?)
            .build()?
            .get(format!("https://{addr}/health"))
            .send()
            .await?;
        if !response.status().is_success() {
            return Err("TLS health check failed".into());
        }
        println!("TLS verified on {addr}");
    } else {
        println!("Loopback only, LAN TLS disabled")
    }
    if report["storage"] != true {
        return Err("history storage unavailable".into());
    }
    Ok(())
}

fn symbol(text: &str) -> Result<QrCode, Error> {
    let qr = QrCode::with_error_correction_level(text, EcLevel::M)?;
    if qr.width() > 133 {
        return Err("Pairing QR exceeds the terminal size limit".into());
    }
    Ok(qr)
}

async fn viewer_qr(mut response: reqwest::Response) -> Result<(), Error> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > MAX_TEXT - body.len() {
            return Err("Pairing QR exceeds the payload size limit".into());
        }
        body.extend_from_slice(&chunk);
    }
    let text = std::str::from_utf8(&body)?;
    let pairing = Pairing::decode(text, now_ms())?;
    let qr = symbol(text)?;
    let rendered = qr.render::<Dense1x2>().build();
    println!(
        "Scan from this trusted display. Connect to {}.",
        pairing.origin()
    );
    println!("CA SHA-256  {}", fingerprint(&pairing.ca));
    println!(
        "Expires in {}s. Requires {} terminal columns.",
        pairing.expires_at_ms.saturating_sub(now_ms()) / 1000,
        qr.width() + 8
    );
    for row in rendered.lines() {
        println!("\x1b[30;47m{row}\x1b[0m");
    }
    Ok(())
}

pub async fn admin(args: &[String]) -> Result<(), Error> {
    let base = format!("http://{}", localhub_core::address()?);
    let api = format!("{base}/api/v1/devices");
    let client = client().build()?;
    const USAGE: &str = "usage: localhub-hub [doctor|status|metrics UUID|history UUID [STEP]|code|list|revoke UUID|viewer-code|viewer-qr|viewer-list|viewer-revoke UUID|clipboard-list|clipboard-grant KIND UUID|clipboard-revoke KIND UUID|inventory|inspect UUID|rename UUID NAME|forget UUID]";
    let request = match args {
        [cmd] if cmd == "inventory" => client.get(format!("{base}/api/v1/registry")),
        [cmd, id] if cmd == "inspect" => {
            client.get(format!("{base}/api/v1/registry/{}", id.parse::<Uuid>()?))
        }
        [cmd, id, name] if cmd == "rename" => client
            .post(format!("{base}/api/v1/registry/{}", id.parse::<Uuid>()?))
            .json(&serde_json::json!({"name":name})),
        [cmd, id] if cmd == "forget" => {
            client.delete(format!("{base}/api/v1/registry/{}", id.parse::<Uuid>()?))
        }
        [cmd] if cmd == "clipboard-list" => client.get(format!("{base}/admin/clipboard")),
        [cmd, kind, id] if matches!(cmd.as_str(), "clipboard-grant" | "clipboard-revoke") => {
            let kind: localhub_core::clipboard::Kind = kind.parse()?;
            let url = format!(
                "{base}/admin/clipboard/{}/{}",
                kind.as_str(),
                id.parse::<Uuid>()?
            );
            if cmd == "clipboard-grant" {
                client.post(url)
            } else {
                client.delete(url)
            }
        }
        [cmd] if cmd == "viewer-qr" => client.post(format!("{base}/admin/viewer-qr")),
        [cmd] if cmd == "viewer-code" => client.post(format!("{base}/admin/viewer-code")),
        [cmd] if cmd == "viewer-list" => client.get(format!("{base}/admin/viewers")),
        [cmd, id] if cmd == "viewer-revoke" => {
            client.delete(format!("{base}/admin/viewers/{}", id.parse::<Uuid>()?))
        }
        [cmd] if cmd == "code" => client.post(format!("{base}/admin/code")),
        [cmd] if cmd == "list" => client.get(format!("{base}/admin/devices")),
        [cmd] if cmd == "doctor" => client.get(format!("{base}/admin/history")),
        [cmd] if cmd == "status" => client.get(&api),
        [cmd, id] if cmd == "metrics" => client.get(format!("{api}/{}", id.parse::<Uuid>()?)),
        [cmd, id, rest @ ..] if cmd == "history" && rest.len() <= 1 => {
            let mut url = format!("{api}/{}/history", id.parse::<Uuid>()?);
            if let Some(step) = rest.first() {
                url.push_str(&format!("?step={}", step.parse::<u64>()?))
            }
            client.get(url)
        }
        [cmd, id] if cmd == "revoke" => {
            client.delete(format!("{base}/admin/devices/{}", id.parse::<Uuid>()?))
        }
        _ => return Err(USAGE.into()),
    };
    let response = request
        .bearer_auth(localhub_core::token()?)
        .send()
        .await?
        .error_for_status()?;
    match args[0].as_str() {
        "list" | "status" => {
            for record in response.json::<Vec<Value>>().await? {
                status(&record)?
            }
        }
        "inventory" | "inspect" => {
            println!(
                "{}",
                serde_json::to_string_pretty(&response.json::<Value>().await?)?
            );
        }
        "clipboard-list" => {
            for item in response
                .json::<Vec<localhub_core::clipboard::Recipient>>()
                .await?
            {
                println!(
                    "{}  {}  {}",
                    item.peer.kind.as_str(),
                    item.peer.id,
                    item.label
                );
            }
        }
        "viewer-list" => {
            for viewer in response.json::<Vec<Value>>().await? {
                println!(
                    "{}  {}  paired at Unix ms {}",
                    viewer["id"].as_str().ok_or("invalid viewer ID")?,
                    viewer["label"].as_str().ok_or("invalid viewer label")?,
                    viewer["paired_at_ms"]
                        .as_u64()
                        .ok_or("invalid viewer timestamp")?
                );
            }
        }
        "viewer-qr" => viewer_qr(response).await?,
        "code" | "viewer-code" => println!("{}", response.text().await?),
        "doctor" => doctor(&response.json().await?).await?,
        "metrics" => metrics(&response.json().await?)?,
        "history" => history(&response.json::<Vec<Value>>().await?),
        _ => (),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_qr_decodes() {
        let cert = rcgen::generate_simple_self_signed(vec!["Test fixture".into()]).unwrap();
        let pairing = Pairing {
            address: "192.168.7.10:8788".parse().unwrap(),
            expires_at_ms: 5000,
            ca: cert.cert.der().to_vec(),
            code: format!("lhvc_{}", "1f".repeat(32)),
        };
        let text = pairing.encode(1).unwrap();
        let qr = symbol(&text).unwrap();
        let terminal = qr.render::<Dense1x2>().build();
        let rows = terminal.lines().collect::<Vec<_>>();
        let width = rows[0].chars().count();
        assert_eq!(width, qr.width() + 8);
        let scale = 4;
        let mut pixels = Vec::new();
        for row in &rows {
            for dark in ["▀█", "▄█"] {
                let scanline = row
                    .chars()
                    .flat_map(|cell| {
                        std::iter::repeat_n(if dark.contains(cell) { 0 } else { 255 }, scale)
                    })
                    .collect::<Vec<_>>();
                for _ in 0..scale {
                    pixels.extend(&scanline);
                }
            }
        }
        let mut decoder = quircs::Quirc::default();
        let decoded = decoder
            .identify(width * scale, rows.len() * 2 * scale, &pixels)
            .next()
            .unwrap()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.payload, text.as_bytes());
    }
}
