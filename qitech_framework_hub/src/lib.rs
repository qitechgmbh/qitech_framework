use qitech_framework_core::session::ControllerSessionProvider;
use qitech_framework_core::session::ControllerTransport;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

mod types;
use types::MachineRegistry;
use types::RuntimeReportReceiver;
use types::RuntimeReportSender;
use types::RuntimeRequestReceiver;
use types::RuntimeRequestResponder;
use types::RuntimeRequestSender;
use types::SchemaRegistry;
use types::Swappable;

mod config;
pub use config::HubConfiguration;

mod modules;
pub use modules::Actor;
pub use modules::ActorContext;
pub use modules::Listener;

mod session_manager;
mod transaction_manager;

pub async fn run<T: ControllerTransport + 'static>(
    config: HubConfiguration,
    provider: impl ControllerSessionProvider<Transport = T> + 'static,
) -> Result<(), i64> {
    let (request_dispatcher_tx, request_dispatcher_rx) = mpsc::channel(1024);
    let mut tasks = JoinSet::new();

    tasks.spawn(session_manager::run(
        provider,
        config.schemas.clone(),
        config.report_tx.clone(),
        request_dispatcher_tx,
        config.listeners,
    ));

    tasks.spawn(transaction_manager::run(
        config.report_tx.subscribe(),
        config.request_rx,
        request_dispatcher_rx,
    ));

    // --- start actors ---
    for actor in config.actors {
        tasks.spawn(actor);
    }

    // --- wait for tasks to finish ---
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok(()) => {}
            Err(error) if error.is_panic() => {
                tracing::error!(%error, "hub task panicked");
            }
            Err(error) => {
                tracing::debug!(%error, "hub task cancelled");
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use qitech_framework_core::session;
    use tokio::sync::watch;

    use crate::Actor;
    use crate::ActorContext;
    use crate::HubConfiguration;
    use crate::Listener;

    struct DisconnectListener {
        calls: Arc<AtomicUsize>,
        lost_tx: watch::Sender<bool>,
    }

    impl Listener for DisconnectListener {
        fn on_runtime_disconnected(&mut self) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            _ = self.lost_tx.send(true);
        }
    }

    struct FlushActor {
        lost_rx: watch::Receiver<bool>,
        flushed: Arc<AtomicUsize>,
    }

    impl Actor for FlushActor {
        async fn run(mut self, _ctx: ActorContext) {
            while !*self.lost_rx.borrow_and_update() {
                if self.lost_rx.changed().await.is_err() {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.flushed.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn hub_notifies_disconnect_and_exits_cleanly_when_runtime_provider_drops() {
        let (provider_runtime, provider_controller) = session::mpsc(8);
        let calls = Arc::new(AtomicUsize::new(0));
        let flushed = Arc::new(AtomicUsize::new(0));
        let (lost_tx, lost_rx) = watch::channel(false);

        let config = HubConfiguration::new()
            .listener(DisconnectListener {
                calls: calls.clone(),
                lost_tx,
            })
            .actor(FlushActor {
                lost_rx,
                flushed: flushed.clone(),
            });

        drop(provider_runtime);

        let result = tokio::time::timeout(
            Duration::from_secs(1),
            crate::run(config, provider_controller),
        )
        .await
        .expect("hub did not exit after runtime disconnect");

        assert!(result.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(flushed.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn actor_send_request_returns_recv_error_when_transaction_manager_dropped() {
        let (request_tx, request_rx) = tokio::sync::mpsc::channel(1);
        drop(request_rx);
        let ctx = ActorContext {
            schemas: Arc::new(arc_swap::ArcSwap::from_pointee(
                crate::SchemaRegistry::default(),
            )),
            machines: Arc::new(arc_swap::ArcSwap::from_pointee(
                crate::MachineRegistry::default(),
            )),
            request_tx,
        };
        let target = qitech_framework_core::ident::MachineInstanceIdentification {
            machine: qitech_framework_core::ident::MachineIdentification {
                vendor_id: 1,
                machine_id: 2,
            },
            serial: 3,
        };
        let res = ctx
            .send_request(
                qitech_framework_core::request::RuntimeRequestKind::ExecuteCommand {
                    target,
                    path: "mode.standby".to_string(),
                },
            )
            .await;
        assert!(res.is_err());
    }
}
