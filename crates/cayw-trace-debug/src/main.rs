use cayw_trace_debug::{Error, TraceStore};
use std::{env, net::SocketAddr, path::PathBuf, process::ExitCode, sync::Arc, time::Duration};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const HELP: &str = "Trace Debug 本机插件\n\n运行：cayw-trace-debug --store PATH --session SESSION_ID [--workspace DIR] [--workspace-id ID] [--ipc-addr 127.0.0.1:PORT] [--web-addr 127.0.0.1:PORT]\n\n环境变量：CAYW_IPC_ADDR、CAYW_IPC_TOKEN、CAYW_TRACE_WEB_TOKEN、CAYW_WORKSPACE。\n网页令牌须与 IPC 令牌不同，均至少32位不含空白的ASCII字符。令牌仅从环境读取，打开网页后手动输入网页令牌。\n--workspace（或 CAYW_WORKSPACE）为工程根；默认当前目录。ingest 时从该根读取 implementation 路径并经 codeintel 生产者写入符号桥。\n连接本地 Client 时用 --workspace-id ID 路由到工作区；独立 Headless 连接不传此参数。一个进程只采集同一工作区。\n--session 可重复，分别保存连续游标。只观察事件；节点保存只在本地重放，不创建Runtime任务，不重复业务写入。\n追踪文件含运行输入、源码与结果，仅保存本机。Ctrl+C 停止插件。\n";

struct Config {
    ipc: SocketAddr,
    web: SocketAddr,
    ipc_token: String,
    web_token: String,
    store: PathBuf,
    workspace: PathBuf,
    workspace_id: Option<String>,
    sessions: Vec<String>,
}
impl Config {
    fn parse() -> Result<Self, Error> {
        let mut args = env::args().skip(1);
        let mut ipc = env::var("CAYW_IPC_ADDR").ok();
        let mut web = "127.0.0.1:0".to_owned();
        let mut store = None;
        let mut workspace = env::var_os("CAYW_WORKSPACE").map(PathBuf::from);
        let mut workspace_id = None;
        let mut sessions = vec![];
        while let Some(name) = args.next() {
            let value = args
                .next()
                .ok_or_else(|| Error::Invalid("参数缺少值，使用 --help 查看用法".into()))?;
            match name.as_str() {
                "--store" => store = Some(PathBuf::from(value)),
                "--workspace" => workspace = Some(PathBuf::from(value)),
                "--workspace-id" if !value.is_empty() && workspace_id.is_none() => {
                    workspace_id = Some(value);
                }
                "--session" if !value.is_empty() && value.len() <= 128 => sessions.push(value),
                "--ipc-addr" => ipc = Some(value),
                "--web-addr" => web = value,
                _ => return Err(Error::Invalid("参数无效，使用 --help 查看用法".into())),
            }
        }
        fn address(value: &str) -> Result<SocketAddr, Error> {
            let addr: SocketAddr = value
                .parse()
                .map_err(|_| Error::Invalid("地址必须是本机 IP:端口".into()))?;
            if !addr.ip().is_loopback() {
                return Err(Error::Invalid("只接受本机 loopback 地址".into()));
            }
            Ok(addr)
        }
        fn token(name: &str) -> Result<String, Error> {
            let value = env::var(name).map_err(|_| Error::Invalid(format!("缺少 {name}")))?;
            if !(32..=4096).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(Error::Invalid(format!(
                    "{name} 需要32..4096位不含空白的ASCII字符"
                )));
            }
            Ok(value)
        }
        sessions.sort();
        sessions.dedup();
        if sessions.is_empty() {
            return Err(Error::Invalid("至少需要一个 --session".into()));
        }
        let ipc_token = token("CAYW_IPC_TOKEN")?;
        let web_token = token("CAYW_TRACE_WEB_TOKEN")?;
        if ipc_token == web_token {
            return Err(Error::Invalid("网页令牌必须与IPC令牌不同".into()));
        }
        Ok(Self {
            ipc: address(
                &ipc.ok_or_else(|| Error::Invalid("缺少 CAYW_IPC_ADDR 或 --ipc-addr".into()))?,
            )?,
            web: address(&web)?,
            ipc_token,
            web_token,
            store: store.ok_or_else(|| Error::Invalid("缺少 --store".into()))?,
            workspace: workspace
                .filter(|p| !p.as_os_str().is_empty())
                .or_else(|| env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from(".")),
            workspace_id,
            sessions,
        })
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    if env::args()
        .skip(1)
        .any(|arg| arg == "--help" || arg == "-h")
    {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Trace 插件停止：{error}");
            ExitCode::FAILURE
        }
    }
}

fn target_request<'a>(
    workspace_id: Option<&str>,
    method: &'a str,
    params: serde_json::Value,
) -> (&'a str, serde_json::Value) {
    match workspace_id {
        Some(id) => (
            "client.workspace.call",
            serde_json::json!({"workspace_id": id, "rpc": {"method": method, "params": params}}),
        ),
        None => (method, params),
    }
}

pub(crate) async fn observe(
    store: Arc<TraceStore>,
    address: SocketAddr,
    token: String,
    session: String,
    workspace_id: Option<String>,
    cancel: CancellationToken,
) -> Result<(), Error> {
    let mut backoff = Duration::from_millis(200);
    while !cancel.is_cancelled() {
        let client = match cayw_ipc::Client::connect(address, token.clone()).await {
            Ok(client) => client,
            Err(error) => {
                store.connection_error(
                    &session,
                    Some(format!(
                        "运行事件连接中断（{}）；正在按已保存游标重连",
                        error.code
                    )),
                )?;
                tokio::select! { _ = cancel.cancelled() => break, _ = tokio::time::sleep(backoff) => {} }
                backoff = (backoff * 2).min(Duration::from_secs(5));
                continue;
            }
        };
        let (method, params) = target_request(
            workspace_id.as_deref(),
            "runtime.health",
            serde_json::json!({}),
        );
        let health = match client
            .request_with_cancel(method, params, cancel.clone())
            .await
        {
            Ok(health) => health,
            Err(error) => {
                client.close().await;
                if cancel.is_cancelled() {
                    break;
                }
                return Err(Error::Invalid(format!("无法检查目标 Runtime：{error}")));
            }
        };
        if health["protocol_version"] != cayw_core::PROTOCOL_VERSION {
            client.close().await;
            return Err(Error::Invalid(
                "Runtime 事件协议不受支持，未开始采集".into(),
            ));
        }
        backoff = Duration::from_millis(200);
        let mut limit = 32_u64;
        loop {
            let after = store.session_cursor(&session);
            let (method, params) = target_request(
                workspace_id.as_deref(),
                "session.events",
                serde_json::json!({"session_id":session,"after":after,"limit":limit,"wait_ms":1000}),
            );
            let response = client
                .request_with_cancel(method, params, cancel.clone())
                .await;
            if cancel.is_cancelled() {
                break;
            }
            match response {
                Ok(value) => {
                    let events: Vec<cayw_core::EventRecord> = serde_json::from_value(value)?;
                    store.ingest(&events)?;
                    store.connection_error(&session, None)?;
                    limit = 32;
                }
                Err(error)
                    if matches!(
                        error.code.as_str(),
                        "response_too_large" | "response_too_large_outcome_unknown"
                    ) && limit > 1 =>
                {
                    // This read produced no event. Ask for fewer events at the same cursor.
                    limit /= 2;
                }
                Err(error)
                    if matches!(
                        error.code.as_str(),
                        "response_too_large" | "response_too_large_outcome_unknown"
                    ) =>
                {
                    store.connection_error(
                        &session,
                        Some(format!(
                            "单条事件超过 IPC 响应上限（{}）；游标保留为 {after}",
                            error.code
                        )),
                    )?;
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                    }
                }
                Err(error) => {
                    store.connection_error(
                        &session,
                        Some(format!(
                            "事件采集暂停（{}）；游标保留为 {after}",
                            error.code
                        )),
                    )?;
                    break;
                }
            }
        }
        client.close().await;
        tokio::select! { _ = cancel.cancelled() => break, _ = tokio::time::sleep(backoff) => {} }
    }
    Ok(())
}

async fn run() -> Result<(), Error> {
    let config = Config::parse()?;
    let store = TraceStore::open_with_workspace(config.store, config.workspace)?;
    let listener = TcpListener::bind(config.web).await?;
    let address = listener.local_addr()?;
    let cancel = CancellationToken::new();
    let signal_cancel = cancel.clone();
    let signal = tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        signal_cancel.cancel();
    });
    let mut collectors = tokio::task::JoinSet::new();
    for session in config.sessions {
        let store = store.clone();
        let token = config.ipc_token.clone();
        let cancel = cancel.clone();
        collectors.spawn(observe(
            store,
            config.ipc,
            token,
            session,
            config.workspace_id.clone(),
            cancel,
        ));
    }
    println!(
        "{}",
        serde_json::json!({"web_url":format!("http://{address}/"),"mode":"trace_debug","schema":"cayw.trace.v1"})
    );
    let service =
        cayw_trace_debug::server::serve(listener, store, config.web_token, cancel.clone());
    tokio::pin!(service);
    let result = tokio::select! {
        result = &mut service => result,
        result = collectors.join_next() => {
            cancel.cancel();
            let _ = service.await;
            match result {
                Some(Ok(result)) => result,
                Some(Err(_)) => Err(Error::Invalid("事件采集任务停止".into())),
                None => Ok(()),
            }
        }
    };
    cancel.cancel();
    while let Some(joined) = collectors.join_next().await {
        if let Ok(Err(error)) = joined {
            eprintln!("事件采集已停止：{error}");
        }
    }
    signal.abort();
    result
}

#[cfg(test)]
mod routing_tests {
    use super::target_request;
    use serde_json::json;

    #[test]
    fn health_and_events_share_the_explicit_client_workspace() {
        for (method, params) in [
            ("runtime.health", json!({})),
            (
                "session.events",
                json!({"session_id":"session","after":7,"limit":32,"wait_ms":1000}),
            ),
        ] {
            assert_eq!(
                target_request(Some("workspace-main"), method, params.clone()),
                (
                    "client.workspace.call",
                    json!({"workspace_id":"workspace-main","rpc":{"method":method,"params":params}})
                )
            );
            assert_eq!(
                target_request(None, method, params.clone()),
                (method, params)
            );
        }
    }
}
