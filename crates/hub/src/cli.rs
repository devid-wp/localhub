use localhub_core::{Error, now_ms};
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

pub async fn admin(args: &[String]) -> Result<(), Error> {
    let base = format!("http://{}", localhub_core::address()?);
    let api = format!("{base}/api/v1/devices");
    let client = client().build()?;
    const USAGE: &str = "usage: localhub-hub [doctor|status|metrics UUID|history UUID [STEP]|code|list|revoke UUID|viewer-code|viewer-list|viewer-revoke UUID]";
    let request = match args {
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
        "code" | "viewer-code" => println!("{}", response.text().await?),
        "doctor" => doctor(&response.json().await?).await?,
        "metrics" => metrics(&response.json().await?)?,
        "history" => history(&response.json::<Vec<Value>>().await?),
        _ => (),
    }
    Ok(())
}
