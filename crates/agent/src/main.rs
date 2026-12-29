use localhub_agent::{device_id, snapshot};
use localhub_core::Error;
use std::{env, path::PathBuf, time::Duration};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::{Instant, sleep, sleep_until},
};
use uuid::Uuid;

fn state_dir() -> Result<PathBuf, Error> {
    let path = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".local/state"))
        })
        .ok_or("set an absolute XDG_STATE_HOME or HOME")?;
    Ok(path.join("localhub"))
}
fn retry(failures: u32) -> Duration {
    Duration::from_secs((1u64 << failures.min(5)).min(30))
}
async fn run(id: Uuid) -> Result<(), Error> {
    let url = format!("http://{}/api/v1/metrics", localhub_core::address()?);
    let token = localhub_core::token()?;
    let seconds = match env::var("LOCALHUB_INTERVAL_SECS") {
        Ok(v) => v.parse::<u64>()?,
        Err(env::VarError::NotPresent) => 3,
        Err(e) => return Err(e.into()),
    };
    if !(1..=86400).contains(&seconds) {
        return Err("interval must be 1..=86400 seconds".into());
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(4))
        .build()?;
    let mut failures = 0u32;
    loop {
        let start = Instant::now();
        let sample = snapshot(id).await;
        let result = client
            .post(&url)
            .header("x-localhub-interval", seconds)
            .bearer_auth(&token)
            .json(&sample)
            .send()
            .await;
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
    let Some(cmd @ ("snapshot" | "run")) = cmd
        .as_deref()
        .and_then(|s| s.to_str())
        .filter(|_| args.next().is_none())
    else {
        return Err("usage: localhub-agent snapshot|run".into());
    };
    let id = device_id(state_dir()?)?;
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
