//! Run against a release hub on a private interface with tests/viewer-qr.sh.
use localhub_core::{now_ms, viewer_qr::Pairing};
use localhub_viewer_client::{Failure, Monitor, ScannedPairing};
use std::{env, fs, time::Duration};

fn fixture(name: &str) -> String {
    fs::read_to_string(env::var_os(name).unwrap()).unwrap()
}

#[tokio::test]
#[ignore = "requires tests/viewer-qr.sh"]
async fn redeem() {
    let raw = fixture("QR_TEST_PAYLOAD");
    let mut descriptor = Pairing::decode(&raw, now_ms()).unwrap();
    let scanned = ScannedPairing::parse(&raw).unwrap();
    assert_eq!(scanned.origin(), descriptor.origin());
    assert_eq!(
        scanned.fingerprint(),
        localhub_core::fingerprint(&descriptor.ca)
    );

    let issued_ca = descriptor.ca;
    descriptor.ca = fs::read(env::var_os("QR_TEST_WRONG_CA").unwrap()).unwrap();
    let wrong_trust = descriptor.encode(now_ms()).unwrap();
    let untrusted = ScannedPairing::parse(&wrong_trust).unwrap();
    assert_eq!(
        untrusted.enroll("Untrusted QR fixture").await.err(),
        Some(Failure::Unreachable)
    );
    descriptor.ca = issued_ca;

    let now = now_ms();
    descriptor.expires_at_ms = now + 500;
    let expiring_text = descriptor.encode(now).unwrap();
    let expiring = ScannedPairing::parse(&expiring_text).unwrap();
    tokio::time::sleep(Duration::from_millis(520)).await;
    assert_eq!(
        ScannedPairing::parse(&expiring_text).err(),
        Some(Failure::QrExpired)
    );
    assert_eq!(
        expiring.enroll("Expired QR fixture").await.err(),
        Some(Failure::QrExpired)
    );

    // The valid payload still works after both failed attempts.
    let paired = scanned.enroll("QR integration viewer").await.unwrap();
    assert!(paired.devices().await.is_ok());
    let replay = ScannedPairing::parse(&raw).unwrap();
    assert_eq!(
        replay.enroll("Replayed QR fixture").await.err(),
        Some(Failure::PairingRejected)
    );
    fs::write(
        env::var_os("QR_TEST_CREDENTIAL").unwrap(),
        paired.credential_payload().unwrap(),
    )
    .unwrap();
}

#[tokio::test]
#[ignore = "requires credential from redeem"]
async fn restored() {
    let persisted = Monitor::restore(&fixture("QR_TEST_CREDENTIAL")).unwrap();
    assert!(persisted.devices().await.is_ok());
    let reconnected = persisted.relocate(persisted.origin()).await.unwrap();
    assert!(reconnected.devices().await.is_ok());
}

#[tokio::test]
#[ignore = "requires revoked credential from redeem"]
async fn revoked() {
    let persisted = Monitor::restore(&fixture("QR_TEST_CREDENTIAL")).unwrap();
    assert_eq!(persisted.devices().await, Err(Failure::Unauthorized));
}
