//! Linux harness for the Android Rust transport, driven by tests/clipboard.sh.
use localhub_core::clipboard_client::Failure;
use localhub_viewer_client::Monitor;
use serde_json::json;
use std::{env, fs};

#[tokio::test]
#[ignore = "requires LOCALHUB_TEST_CLIPBOARD_MOBILE=1 bash tests/clipboard.sh"]
async fn viewer_round_trip() {
    let ca = fs::read(env::var_os("CLIP_TEST_CA").unwrap()).unwrap();
    let token = fs::read_to_string(env::var_os("CLIP_TEST_TOKEN").unwrap()).unwrap();
    let expected = fs::read_to_string(env::var_os("CLIP_FIXTURE_INPUT").unwrap()).unwrap();
    let payload = json!({
        "origin": env::var("CLIP_TEST_ORIGIN").unwrap(),
        "ca": ca,
        "token": token,
    });
    let monitor = Monitor::restore(&payload.to_string()).unwrap();
    let client = monitor.clipboard();
    let state = client.state().await.unwrap();
    assert!(state.enabled);
    assert_eq!(state.incoming.len(), 1);
    let item = &state.incoming[0];
    assert!(
        client
            .preview(item.id)
            .await
            .is_ok_and(|result| result.text == expected)
    );
    assert!(
        client
            .accept(item.id)
            .await
            .is_ok_and(|text| text == expected)
    );
    assert_eq!(client.accept(item.id).await, Err(Failure::Unavailable));
    let to = item.sender.peer;
    client
        .send(to, state.window_for(to).unwrap(), expected)
        .await
        .unwrap();
}
