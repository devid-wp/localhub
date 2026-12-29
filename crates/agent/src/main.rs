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
async fn run(id: Uuid) -> Result<(), Error> {
    let path = localhub_core::private_dir("agent")?.join("enrollment.json");
    let (client, url, token) = if path.try_exists()? {
        let enrollment: localhub_agent::transport::Enrollment =
            serde_json::from_slice(&localhub_core::private_read(&path)?)?;
        if enrollment.device_id != id {
            return Err("device-id does not match enrollment".into());
        }
        let client = localhub_agent::transport::tls(&enrollment.origin, &enrollment.ca)?;
        (
            client,
            format!("{}/api/v1/metrics", enrollment.origin),
            enrollment.token,
        )
    } else {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(4))
            .build()?;
        (
            client,
            format!("http://{}/api/v1/metrics", localhub_core::address()?),
            localhub_core::token()?,
        )
    };
    let seconds = match env::var("LOCALHUB_INTERVAL_SECS") {
        Ok(v) => v.parse::<u64>()?,
        Err(env::VarError::NotPresent) => 3,
        Err(e) => return Err(e.into()),
    };
    if !(1..=86400).contains(&seconds) {
        return Err("interval must be 1..=86400 seconds".into());
    }

    let collector = localhub_agent::Collector::default();
    let mut failures = 0u32;
    loop {
        let start = Instant::now();
        let mut sample = collector.sample(id).await;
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
            }
        }
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let mut args = env::args_os().skip(1);
    let cmd = args.next();
    let Some(cmd @ ("snapshot" | "run" | "pair")) = cmd
        .as_deref()
        .and_then(|s| s.to_str())
        .filter(|_| args.next().is_none())
    else {
        return Err("usage: localhub-agent snapshot|run|pair".into());
    };
    let id = device_id(localhub_core::state_dir()?)?;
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
