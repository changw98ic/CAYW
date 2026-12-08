//! `sandbox` section of the headless configuration file.
use cayw_runtime::HeadlessConfig;
use serde_json::json;
use std::path::PathBuf;

fn load(value: serde_json::Value) -> Result<cayw_runtime::RuntimeConfig, String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    HeadlessConfig::load(path)
        .and_then(HeadlessConfig::into_runtime_config)
        .map_err(|error| error.to_string())
}

#[test]
fn absent_sandbox_section_defaults_to_auto_and_off_is_an_explicit_opt_out() {
    let config = load(json!({})).unwrap();
    assert_eq!(config.host.sandbox, cayw_host::SandboxConfig::default());
    assert_eq!(config.host.sandbox.mode, cayw_host::SandboxMode::Auto);
    let empty = load(json!({"sandbox": {}})).unwrap();
    assert_eq!(empty.host.sandbox.mode, cayw_host::SandboxMode::Auto);
    let off = load(json!({"sandbox": {"mode": "off"}})).unwrap();
    assert_eq!(off.host.sandbox.mode, cayw_host::SandboxMode::Off);
}

#[test]
fn sandbox_section_maps_every_field() {
    let config = load(json!({"sandbox": {
        "mode": "required",
        "srt_program": "/opt/srt/bin/srt",
        "node_program": "/opt/node/bin/node",
        "allow_write": ["/var/tmp/cayw-cache"],
        "allowed_domains": ["crates.io", "*.crates.io"],
        "deny_read": ["/home/me/.ssh"]
    }}))
    .unwrap();
    assert_eq!(
        config.host.sandbox,
        cayw_host::SandboxConfig {
            mode: cayw_host::SandboxMode::Required,
            srt_program: Some(PathBuf::from("/opt/srt/bin/srt")),
            node_program: Some(PathBuf::from("/opt/node/bin/node")),
            allow_write: vec![PathBuf::from("/var/tmp/cayw-cache")],
            allowed_domains: vec!["crates.io".into(), "*.crates.io".into()],
            deny_read: vec![PathBuf::from("/home/me/.ssh")],
            default_tool_caches: true,
        }
    );
    let auto = load(json!({"sandbox": {"mode": "auto"}})).unwrap();
    assert_eq!(auto.host.sandbox.mode, cayw_host::SandboxMode::Auto);
}

#[test]
fn invalid_sandbox_sections_are_rejected() {
    for section in [
        json!({"mode": "maybe"}),
        json!({"mode": "auto", "unknown": true}),
        json!({"mode": "auto", "allow_write": ["relative/path"]}),
        json!({"mode": "auto", "srt_program": "srt"}),
        json!({"mode": "auto", "allowed_domains": ["*"]}),
    ] {
        let Err(error) = load(json!({ "sandbox": section })) else {
            panic!("sandbox section was accepted");
        };
        assert!(error.contains("headless configuration"), "{error}");
    }
}

#[test]
fn default_tool_caches_are_on_unless_the_section_turns_them_off() {
    assert!(load(json!({})).unwrap().host.sandbox.default_tool_caches);
    assert!(
        load(json!({"sandbox": {"mode": "auto"}}))
            .unwrap()
            .host
            .sandbox
            .default_tool_caches
    );
    let off = load(json!({"sandbox": {"default_tool_caches": false}})).unwrap();
    assert!(!off.host.sandbox.default_tool_caches);
    assert_eq!(off.host.sandbox.mode, cayw_host::SandboxMode::Auto);
}
