//! The orchestration and real release processes come from tests/viewer.sh.
use localhub_core::fingerprint;
use localhub_viewer_client::{Failure, Monitor, VerifiedHub};
use std::{
    env, fs,
    process::Command,
    time::{Duration, Instant},
};
use uuid::Uuid;

fn cli(args: &[&str]) -> String {
    let output = Command::new(env::var_os("VIEWER_TEST_HUB_BIN").unwrap())
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "owner CLI command failed");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn signal(pid: &str, signal: &str) {
    assert!(
        Command::new("kill")
            .args([signal, pid])
            .status()
            .unwrap()
            .success()
    );
}
struct ResumeOnDrop(String);
impl Drop for ResumeOnDrop {
    fn drop(&mut self) {
        signal(&self.0, "-CONT");
    }
}

#[tokio::test]
#[ignore = "start real hub and agent with LOCALHUB_TEST_MOBILE=1 bash tests/viewer.sh"]
async fn real_hub() {
    let origin = env::var("VIEWER_TEST_ORIGIN").unwrap();
    let ca = fs::read(env::var_os("VIEWER_TEST_CA").unwrap()).unwrap();
    let fingerprint_hex = fingerprint(&ca);
    let foreign = fs::read(env::var_os("VIEWER_TEST_WRONG_CA").unwrap()).unwrap();
    assert_eq!(
        VerifiedHub::connect(&origin, ca.clone(), &fingerprint(&foreign))
            .await
            .err(),
        Some(Failure::Fingerprint),
    );
    assert_eq!(
        VerifiedHub::connect(&origin, foreign.clone(), &fingerprint(&foreign))
            .await
            .err(),
        Some(Failure::Unreachable),
    );
    let wrong_name = origin.replace("127.0.0.1", "localhost");
    assert_eq!(
        VerifiedHub::connect(&wrong_name, ca.clone(), &fingerprint_hex)
            .await
            .err(),
        Some(Failure::Unreachable),
    );
    let verified = VerifiedHub::connect(&origin, ca.clone(), &fingerprint_hex)
        .await
        .unwrap();
    let code = cli(&["viewer-code"]);
    let paired = verified.pair("Rust viewer test", &code).await.unwrap();
    let replay = VerifiedHub::connect(&origin, ca, &fingerprint_hex)
        .await
        .unwrap();
    assert_eq!(
        replay.pair("Rust viewer replay", &code).await.err(),
        Some(Failure::PairingRejected)
    );
    let restored = Monitor::restore(&paired.credential_payload().unwrap()).unwrap();
    let id: Uuid = env::var("VIEWER_TEST_DEVICE").unwrap().parse().unwrap();
    let devices = restored.devices().await.unwrap();
    assert_eq!(devices[0]["device_id"], id.to_string());
    assert_eq!(devices[0]["online"], true);
    assert_eq!(restored.device(id).await.unwrap()["snapshot"]["version"], 1);
    assert!(!restored.history(id).await.unwrap().is_empty());

    let pid = env::var("VIEWER_TEST_HUB_PID").unwrap();
    signal(&pid, "-STOP");
    let resume = ResumeOnDrop(pid.clone());
    assert_eq!(restored.devices().await, Err(Failure::Unreachable));
    drop(resume);
    let reconnected = restored.relocate(&origin).await.unwrap();
    assert_eq!(reconnected.devices().await.unwrap()[0]["online"], true);

    if env::var_os("LOCALHUB_TEST_PROFILE").is_some() {
        let pids = [pid, env::var("VIEWER_TEST_AGENT_PID").unwrap()];
        profile(&pids, None).await;
        profile(&pids, Some(&reconnected)).await;
    }
    let listing = cli(&["viewer-list"]);
    let viewer_id = listing
        .lines()
        .find(|line| line.contains("Rust viewer test"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    cli(&["viewer-revoke", viewer_id]);
    assert_eq!(reconnected.devices().await, Err(Failure::Unauthorized));
    assert_eq!(reconnected.history(id).await, Err(Failure::Unauthorized));
}

fn usage(pid: &str) -> (u64, u64) {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let rss = status
        .lines()
        .find(|line| line.starts_with("VmRSS:"))
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let ticks = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .skip(11)
        .take(2)
        .map(|n| n.parse::<u64>().unwrap())
        .sum();
    (rss, ticks)
}

async fn profile(pids: &[String; 2], monitor: Option<&Monitor>) {
    let hz = Command::new("getconf").arg("CLK_TCK").output().unwrap();
    let hz: f64 = String::from_utf8(hz.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let ticks = pids.each_ref().map(|pid| usage(pid).1);
    let mut rss = [0; 2];
    let start = Instant::now();
    let mut interval = tokio::time::interval(Duration::from_secs(3));
    for _ in 0..11 {
        interval.tick().await;
        if let Some(monitor) = monitor {
            assert!(!monitor.devices().await.unwrap().is_empty());
        }
        for (max, pid) in rss.iter_mut().zip(pids) {
            *max = (*max).max(usage(pid).0);
        }
    }
    let seconds = start.elapsed().as_secs_f64();
    let cpu = pids.each_ref().map(|pid| usage(pid).1);
    println!(
        "Viewer polling={} ({seconds:.2}s): hub peak RSS {} KiB, {:.3}% CPU; agent peak RSS {} KiB, {:.3}% CPU",
        monitor.is_some(),
        rss[0],
        (cpu[0] - ticks[0]) as f64 * 100.0 / hz / seconds,
        rss[1],
        (cpu[1] - ticks[1]) as f64 * 100.0 / hz / seconds
    );
}
