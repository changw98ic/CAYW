//! These checks protect startup validation. Network behavior is exercised via
//! real HTTP and authenticated IPC sockets in gateway.rs.
use cayw_webui::{DeviceRouter, GatewayLimits, IpcEndpoint, WebAccess, serve_configured};
use std::{io, sync::Arc};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn endpoint() -> IpcEndpoint {
    IpcEndpoint::new(
        "127.0.0.1:12345".parse().unwrap(),
        "fedcba9876543210fedcba9876543210",
    )
    .unwrap()
}

#[tokio::test]
async fn local_access_refuses_non_loopback_listener() {
    let listener = TcpListener::bind("0.0.0.0:0").await.unwrap();
    let error = serve_configured(
        listener,
        Arc::new(DeviceRouter::new(endpoint())),
        WebAccess::Local,
        GatewayLimits::default(),
        None,
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn startup_rejects_budgets_that_could_starve_control_requests() {
    for limits in [
        GatewayLimits {
            max_in_flight: 1,
            ..Default::default()
        },
        GatewayLimits {
            max_prompt_in_flight: 32,
            ..Default::default()
        },
        GatewayLimits {
            max_pending_requests: 0,
            ..Default::default()
        },
        GatewayLimits {
            max_request_bytes: 1,
            ..Default::default()
        },
        GatewayLimits {
            queue_timeout: std::time::Duration::ZERO,
            ..Default::default()
        },
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let error = serve_configured(
            listener,
            Arc::new(DeviceRouter::new(endpoint())),
            WebAccess::Local,
            limits,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}

#[test]
fn ipc_configuration_requires_an_explicit_loopback_and_debug_redacts_credentials() {
    assert!(
        IpcEndpoint::new(
            "192.0.2.1:42".parse().unwrap(),
            "fedcba9876543210fedcba9876543210"
        )
        .is_err()
    );
    assert!(IpcEndpoint::new("127.0.0.1:42".parse().unwrap(), "").is_err());
    assert!(!format!("{:?}", endpoint()).contains("fedcba9876543210fedcba9876543210"));
}
