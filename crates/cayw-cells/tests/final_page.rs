//! A cell's final return value is committed as an output and then the cell is
//! marked terminal. A waiter must never be handed a page between those two
//! steps: it would be a non-terminal page with a live VM, and the model would
//! spend an extra `wait` turn on a cell that is already finishing.

use async_trait::async_trait;
use cayw_ai::{CancellationToken, ToolDefinition};
use cayw_cells::*;
use cayw_codemode::CapabilityError;
use serde_json::Value;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// Holds the VM task right after the final output is committed and observed,
/// which is exactly the window between the output and the terminal status.
struct Gate {
    committed: Mutex<mpsc::Sender<()>>,
    release: Mutex<mpsc::Receiver<()>>,
}
#[async_trait]
impl CellBackend for Gate {
    fn capabilities(&self) -> Vec<ToolDefinition> {
        vec![]
    }
    fn created(&self, _: &CellExecution) -> Result<(), CellError> {
        Ok(())
    }
    async fn call(
        &self,
        _: &CellExecution,
        _: u64,
        _: &str,
        _: Value,
        _: CancellationToken,
    ) -> Result<BackendResponse, CapabilityError> {
        Err(CapabilityError::new("no host execution in this fixture"))
    }
    fn finished(&self, _: &CellExecution, _: &CellTerminal) -> Result<(), CellError> {
        Ok(())
    }
    fn output(&self, _: &CellExecution, _: &OutputEntry) -> Result<(), CellError> {
        self.committed.lock().unwrap().send(()).unwrap();
        // This runs on a runtime worker. block_in_place hands the worker's
        // queued tasks (including the waiter this output just woke, which sits
        // in the worker's unstealable LIFO slot) to another worker.
        tokio::task::block_in_place(|| {
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30))
                .expect("the test did not release the cell");
        });
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiter_never_gets_a_page_between_the_final_output_and_the_terminal_status() {
    let dir = tempfile::tempdir().unwrap();
    let journal = Arc::new(SqliteJournal::open(dir.path().join("cells.sqlite")).unwrap());
    let (committed_tx, committed_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let backend = Arc::new(Gate {
        committed: Mutex::new(committed_tx),
        release: Mutex::new(release_rx),
    });
    let limits = CellLimits::default();
    let reads = ReadCoordinator::new(vec![], limits.clone()).unwrap();
    let manager = Arc::new(
        CellManager::new(
            CellIdentity {
                session_id: "final-page".into(),
                task_id: "task".into(),
                attempt_id: "attempt".into(),
                permission_context: "fixture".into(),
            },
            journal,
            backend,
            reads,
            limits,
            cayw_codemode::Limits::default(),
        )
        .unwrap(),
    );
    let exec = {
        let manager = manager.clone();
        tokio::spawn(async move {
            manager
                .exec(
                    ExecRequest {
                        script: "return 3".into(),
                        yield_time_ms: 30_000,
                        max_output_tokens: 16384,
                    },
                    "fixture-parent",
                    CancellationToken::new(),
                )
                .await
        })
    };
    tokio::task::spawn_blocking(move || committed_rx.recv_timeout(Duration::from_secs(30)))
        .await
        .unwrap()
        .expect("the final output was never committed");
    // The output is committed and observed, but the cell is not terminal yet.
    // The waiter must stay parked until the cell is terminal. Before the fix it
    // returned here with a Running page and a live VM.
    let mut exec = exec;
    let early = tokio::time::timeout(Duration::from_millis(500), &mut exec).await;
    if let Ok(joined) = &early {
        let page = joined.as_ref().unwrap().as_ref().unwrap();
        panic!(
            "waiter returned between the final output and the terminal status: status={:?} vm_alive={}",
            page.status, page.vm_alive
        );
    }
    release_tx.send(()).unwrap();
    let page = exec.await.unwrap().unwrap();
    assert_eq!(page.status, CellStatus::Completed);
    assert!(!page.vm_alive);
    assert!(!page.has_more);
    assert_eq!(page.outputs.len(), 1);
}
