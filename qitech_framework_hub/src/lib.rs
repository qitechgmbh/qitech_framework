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
        let Err(error) = result else {
            continue;
        };
        if error.is_panic() {
            tracing::error!(%error, "hub task panicked");
        } else {
            tracing::debug!(%error, "hub task cancelled");
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arc_swap::ArcSwap;
    use qitech_framework_core::ident::MachineIdentification;
    use qitech_framework_core::ident::MachineInstanceIdentification;
    use qitech_framework_core::request::RuntimeRequestKind;
    use tokio::sync::mpsc;

    use crate::ActorContext;
    use crate::MachineRegistry;
    use crate::SchemaRegistry;

    #[tokio::test]
    async fn actor_send_request_returns_recv_error_when_transaction_manager_dropped() {
        let (request_tx, request_rx) = mpsc::channel(1);
        drop(request_rx);
        let ctx = ActorContext {
            schemas: Arc::new(ArcSwap::from_pointee(SchemaRegistry::default())),
            machines: Arc::new(ArcSwap::from_pointee(MachineRegistry::default())),
            request_tx,
        };
        let target = MachineInstanceIdentification {
            machine: MachineIdentification {
                vendor_id: 1,
                machine_id: 2,
            },
            serial: 3,
        };
        let res = ctx
            .send_request(RuntimeRequestKind::ExecuteCommand {
                target,
                path: "mode.standby".to_string(),
            })
            .await;
        assert!(res.is_err());
    }
}
