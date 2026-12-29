mod clipboard;

use localhub_agent::{device_id, snapshot};
use localhub_core::Error;
use std::{env, time::Duration};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::{Instant, sleep, sleep_until},
};
use uuid::Uuid;

fn retry(failures: u32) -> Duration {
    Duration::from_secs((1u64 << failures.min(5)).min(30))
}
async fn connection(id: Uuid) -> Result<(reqwest::Client, String, String), Error> {
    let path = localhub_core::private_dir("agent")?.join("enrollment.json");
    Ok(if path.try_exists()? {
        let enrollment = localhub_agent::transport::Enrollment::load(&path, id)?;
        let (client, origin) = enrollment.connection().await?;
        (client, origin, enrollment.token)
    } else {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(4))
            .build()?;
        (
            client,
            format!("http://{}", localhub_core::address()?),
            localhub_core::token()?,
        )
    })
}
fn interval() -> Result<u64, Error> {
    for name in ["LOCALHUB_PROCESSES", "LOCALHUB_LOOPBACK"] {
        if let Some(value) = env::var_os(name)
            && value != "0"
            && value != "1"
        {
            return Err(format!("{name} must be 0 or 1").into());
        }
    }
    let seconds = match env::var("LOCALHUB_INTERVAL_SECS") {
        Ok(v) => v.parse::<u64>()?,
        Err(env::VarError::NotPresent) => 3,
        Err(e) => return Err(e.into()),
    };
    if !(1..=86400).contains(&seconds) {
        return Err("interval must be 1..=86400 seconds".into());
    }

    Ok(seconds)
}
async fn doctor(id: Uuid) -> Result<(), Error> {
    println!("Device {id}  interval {}s", interval()?);
    let snapshot = snapshot(id).await;
    let data = serde_json::to_value(&snapshot)?;
    for key in ["cpu_percent", "ram", "swap", "root_disk", "nvidia"] {
        println!(
            "{key:<20} {}",
            if data[key].is_null() {
                "unavailable"
            } else {
                "available"
            }
        );
    }
    if let Some(a) = data["advanced"].as_object() {
        for (key, v) in a {
            let status = match v {
                serde_json::Value::Null
                    if key == "processes"
                        && env::var("LOCALHUB_PROCESSES").as_deref() != Ok("1") =>
                {
                    "disabled".to_owned()
                }
                serde_json::Value::Null => "unavailable".to_owned(),
                serde_json::Value::Array(v) => format!("{} entries", v.len()),
                _ => "available".to_owned(),
            };
            println!("{key:<20} {status}");
        }
    }
    let bytes = serde_json::to_vec(&snapshot)?.len();
    println!("Sample {bytes} bytes  valid={}", snapshot.valid());
    let dir = localhub_core::private_dir("agent")?;
    let stat = rustix::fs::statvfs(&dir)?;
    println!(
        "Agent state {} MiB available",
        stat.f_bavail.saturating_mul(stat.f_frsize) / 1048576
    );
    let (client, origin, token) = connection(id).await?;
    let tls = origin.starts_with("https://");
    let path = if tls {
        format!("/api/v1/identity/{id}")
    } else {
        "/api/v1/devices".to_owned()
    };
    let response = client
        .head(format!("{origin}{path}"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| "connection failed. Check hub address, connectivity, CA and TLS name")?;
    if !response.status().is_success() {
        return Err(format!(
            "credential check failed (HTTP {})",
            response.status().as_u16()
        )
        .into());
    }
    println!(
        "Authenticated over {}",
        if tls { "verified TLS" } else { "loopback HTTP" }
    );
    if !snapshot.valid() {
        return Err("invalid collector output".into());
    }
    Ok(())
}
async fn run(id: Uuid) -> Result<(), Error> {
    let (mut client, mut origin, token) = connection(id).await?;
    let enrollment = if localhub_core::discovery::enabled()? && origin.starts_with("https://") {
        Some(localhub_agent::transport::Enrollment::load(
            &localhub_core::private_dir("agent")?.join("enrollment.json"),
            id,
        )?)
    } else {
        None
    };
    let seconds = interval()?;
    let collector = localhub_agent::Collector::default();
    let mut failures = 0u32;
    loop {
        let start = Instant::now();
        let mut sample = collector.sample(id).await;
        let url = format!("{origin}/api/v1/metrics");
        let submit = |s: &localhub_core::Snapshot| {
            client
                .post(&url)
                .header("x-localhub-interval", seconds)
                .bearer_auth(&token)
                .json(s)
                .send()
        };
        let mut result = submit(&sample).await;
        if result
            .as_ref()
            .is_ok_and(|r| matches!(r.status().as_u16(), 413 | 422))
        {
            sample.advanced = None;
            result = submit(&sample).await;
        }
        match result {
            Ok(r) if r.status().is_success() => {
                if failures > 0 {
                    eprintln!("Hub reconnected")
                }
                failures = 0;
                sleep_until(start + Duration::from_secs(seconds)).await;
            }
            other => {
                let delay = retry(failures);
                failures = failures.saturating_add(1);
                match other {
                    Ok(r) => eprintln!("Hub returned HTTP {}", r.status().as_u16()),
                    Err(e) if e.is_timeout() => eprintln!("Hub request timed out"),
                    Err(_) => eprintln!("Hub request failed"),
                }
                eprintln!("Retrying in {}s", delay.as_secs());
                sleep(delay).await;
                if let Some(enrollment) = &enrollment {
                    if let Ok(Some((next, discovered))) = enrollment.discover().await {
                        client = next;
                        origin = discovered;
                    } else {
                        client =
                            localhub_agent::transport::tls(&enrollment.origin, &enrollment.ca)?;
                        origin.clone_from(&enrollment.origin);
                    }
                }
            }
        }
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let mut args = env::args_os().skip(1);
    let cmd = args.next();
    if cmd.as_deref().and_then(|arg| arg.to_str()) == Some("discover") && args.next().is_none() {
        for endpoint in localhub_core::discovery::browse(None, Duration::from_secs(2)).await? {
            println!(
                "{}  {}  unverified",
                endpoint.origin(),
                endpoint.address.ip()
            );
        }
        return Ok(());
    }
    if cmd.as_deref().and_then(|arg| arg.to_str()) == Some("clipboard") {
        let args = args
            .map(|arg| arg.into_string().map_err(|_| "invalid argument"))
            .collect::<Result<Vec<_>, _>>()?;
        return clipboard::run(device_id(localhub_core::state_dir()?)?, &args).await;
    }
    let Some(cmd @ ("snapshot" | "run" | "pair" | "doctor" | "check" | "relocate")) = cmd
        .as_deref()
        .and_then(|s| s.to_str())
        .filter(|_| args.next().is_none())
    else {
        return Err(
            "usage: localhub-agent snapshot|run|pair|doctor|check|relocate|discover|clipboard"
                .into(),
        );
    };
    let id = device_id(localhub_core::state_dir()?)?;
    if cmd == "check" {
        interval()?;
        connection(id).await?;
        println!("Agent configuration valid");
        return Ok(());
    }
    if cmd == "relocate" {
        return localhub_agent::transport::relocate(id).await;
    }
    if cmd == "doctor" {
        return doctor(id).await;
    }
    if cmd == "pair" {
        return localhub_agent::transport::pair(id).await;
    }
    if cmd == "snapshot" {
        serde_json::to_writer(std::io::stdout(), &snapshot(id).await)?;
        println!();
        return Ok(());
    }
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::select! {result=run(id)=>result,_=term.recv()=>Ok(()),_=interrupt.recv()=>Ok(())}
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backoff_is_bounded() {
        assert_eq!(
            [0, 1, 2, 3, 4, 5, u32::MAX].map(|i| retry(i).as_secs()),
            [1, 2, 4, 8, 16, 30, 30]
        );
    }
}
