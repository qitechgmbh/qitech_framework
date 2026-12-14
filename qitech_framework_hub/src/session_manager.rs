use std::sync::Arc;

use qitech_framework_core::request::RuntimeRequest;
use qitech_framework_core::session::ControllerSessionProvider;
use qitech_framework_core::session::ControllerTransport;
use qitech_framework_core::session::controller::SessionHandshake;
use qitech_framework_core::session::error::SchemaSyncError;
use qitech_framework_core::session::error::TransportError;
use tokio::sync::mpsc;

use crate::Listener;
use crate::types::RuntimeReportSender;
use crate::types::SchemaRegistry;
use crate::types::Swappable;

#[tracing::instrument(skip_all)]
pub async fn run<T: ControllerTransport>(
    mut provider: impl ControllerSessionProvider<Transport = T>,
    schema_registry: Swappable<SchemaRegistry>,
    report_sender: RuntimeReportSender,
    request_dispatcher_tx: mpsc::Sender<mpsc::Sender<RuntimeRequest>>,
    mut listeners: Vec<Box<dyn Listener>>,
) {
    let mut notified_disconnect = false;

    loop {
        tracing::info!("connecting to runtime");

        let connect_outcome =
            connect_runtime_session(&mut provider, &mut listeners, &mut notified_disconnect).await;
        let session = match connect_outcome {
            ConnectOutcome::Connected(session) => session,
            ConnectOutcome::Retry => continue,
            ConnectOutcome::Disconnected => return,
        };

        let session = match session.complete().await {
            Ok(session) => {
                tracing::info!("runtime handshake completed");
                session
            }
            Err(err) => {
                tracing::warn!(%err, "runtime handshake failed");
                continue;
            }
        };

        tracing::debug!("synchronizing runtime schemas");

        let mut schemas = (*schema_registry.load_full()).clone();

        let session = match session
            .sync(|schema| {
                tracing::debug!(
                    ?schema.identification,
                    "received runtime schema"
                );

                let ident = schema.identification;

                for listener in &mut listeners {
                    listener.on_schema_sync(&schema);
                }

                if schemas.insert(ident, schema).is_some() {
                    tracing::warn!(?ident, "runtime sent duplicate schema");
                    return Err(SchemaSyncError::DuplicateItem);
                }

                Ok(())
            })
            .await
        {
            Ok(session) => session,
            Err(err) => {
                tracing::warn!(%err, "runtime schema synchronization failed");
                continue;
            }
        };

        let schema_count = schemas.len();
        schema_registry.store(Arc::new(schemas));

        tracing::info!(schema_count, "runtime schema synchronization completed");

        let mut session = match session
            .complete(|event| {
                tracing::debug!(?event, "received runtime initialization event");

                for listener in &mut listeners {
                    listener.on_init_event_received(&event);
                }
            })
            .await
        {
            Ok(session) => session,
            Err(err) => {
                tracing::warn!(%err, "runtime initialization failed");
                continue;
            }
        };

        tracing::info!("runtime session ready");

        let (tx, mut rx) = mpsc::channel(64);
        request_dispatcher_tx
            .send(tx)
            .await
            .expect("transaction manager dropped receiver");

        loop {
            tokio::select! {
                biased;

                report = session.recv_report() => {
                    let report = match report {
                        Ok(report) => report,
                        Err(err) => {
                            notify_runtime_disconnected(&mut listeners, &mut notified_disconnect);
                            tracing::warn!(%err, "runtime connection lost while receiving report");
                            break;
                        }
                    };

                    tracing::debug!(
                        response_count = report.responses.len(),
                        "received runtime report"
                    );

                    let report = Arc::new(report);

                    report_sender
                        .send(report.clone())
                        .expect("report receiver must live for the lifetime of the program");

                    for listener in &mut listeners {
                        listener.on_report_received(&report);
                    }
                }

                request = rx.recv() => {
                    let request = request.expect("transaction manager dropped sender");

                    let request_id = request.request_id;

                    if let Err(err) = session
                        .send_request(request)
                        .await
                    {
                        tracing::warn!(
                            %err,
                            request_id,
                            "failed to send request to runtime"
                        );

                        break;
                    }
                }
            }
        }

        tracing::info!("runtime session ended; reconnecting");
    }
}

enum ConnectOutcome<T> {
    Connected(SessionHandshake<T>),
    Retry,
    Disconnected,
}

async fn connect_runtime_session<T: ControllerTransport>(
    provider: &mut impl ControllerSessionProvider<Transport = T>,
    listeners: &mut [Box<dyn Listener>],
    notified_disconnect: &mut bool,
) -> ConnectOutcome<T> {
    let outcome = provider
        .provide()
        .await
        .map(ConnectOutcome::Connected)
        .unwrap_or_else(|err| handle_connect_error(err, listeners, notified_disconnect));

    if matches!(outcome, ConnectOutcome::Connected(_)) {
        *notified_disconnect = false;
        tracing::info!("runtime connection established");
    }
    outcome
}

fn handle_connect_error<T>(
    err: TransportError,
    listeners: &mut [Box<dyn Listener>],
    notified_disconnect: &mut bool,
) -> ConnectOutcome<T> {
    if matches!(err, TransportError::Disconnected) {
        notify_runtime_disconnected(listeners, notified_disconnect);
        tracing::info!("provider lost connection, stopping SessionManager");
        return ConnectOutcome::Disconnected;
    }
    tracing::error!(%err, "failed to connect to runtime");
    ConnectOutcome::Retry
}

fn notify_runtime_disconnected(
    listeners: &mut [Box<dyn Listener>],
    notified_disconnect: &mut bool,
) {
    if *notified_disconnect {
        return;
    }
    *notified_disconnect = true;
    for listener in listeners {
        listener.on_runtime_disconnected();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use arc_swap::ArcSwap;
    use qitech_framework_core::report::RuntimeReport;
    use qitech_framework_core::session;
    use qitech_framework_core::session::RuntimeSessionProvider;
    use tokio::sync::Notify;
    use tokio::sync::broadcast;
    use tokio::sync::mpsc;

    use crate::Listener;
    use crate::types::SchemaRegistry;

    struct CountingListener {
        reports: Arc<AtomicUsize>,
        disconnects: Arc<AtomicUsize>,
        report_seen: Arc<Notify>,
    }

    impl Listener for CountingListener {
        fn on_report_received(&mut self, _report: &RuntimeReport) {
            self.reports.fetch_add(1, Ordering::SeqCst);
            self.report_seen.notify_one();
        }

        fn on_runtime_disconnected(&mut self) {
            self.disconnects.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn notifies_disconnect_once_after_running_session_drops_and_provider_disconnects() {
        let (mut runtime_provider, controller_provider) = session::mpsc(8);
        let schema_registry = Arc::new(ArcSwap::from_pointee(SchemaRegistry::default()));
        let (report_tx, _report_rx) = broadcast::channel(8);
        let (dispatcher_tx, _dispatcher_rx) = mpsc::channel(8);

        let reports = Arc::new(AtomicUsize::new(0));
        let disconnects = Arc::new(AtomicUsize::new(0));
        let report_seen = Arc::new(Notify::new());
        let drop_runtime = Arc::new(Notify::new());

        let listener: Box<dyn Listener> = Box::new(CountingListener {
            reports: Arc::clone(&reports),
            disconnects: Arc::clone(&disconnects),
            report_seen: Arc::clone(&report_seen),
        });

        let session_task = tokio::spawn(super::run(
            controller_provider,
            schema_registry,
            report_tx,
            dispatcher_tx,
            vec![listener],
        ));

        let drop_runtime_waiter = Arc::clone(&drop_runtime);
        let runtime_task = tokio::task::spawn_blocking(move || {
            let mut running = runtime_provider
                .provide()
                .expect("runtime provider must yield initial session")
                .begin_sync()
                .expect("handshake should succeed")
                .begin_initialization()
                .expect("schema sync should succeed")
                .upgrade()
                .expect("session upgrade should succeed");

            running
                .send_report(RuntimeReport::default())
                .expect("initial report should send");

            tokio::runtime::Handle::current().block_on(drop_runtime_waiter.notified());
            drop(running);
        });

        tokio::time::timeout(Duration::from_secs(2), report_seen.notified())
            .await
            .expect("session_manager must deliver report before disconnect");

        drop_runtime.notify_one();
        runtime_task
            .await
            .expect("runtime test task should exit cleanly");

        tokio::time::timeout(Duration::from_secs(2), session_task)
            .await
            .expect("session_manager must exit after provider disconnect")
            .expect("session_manager task should not panic");

        assert_eq!(reports.load(Ordering::SeqCst), 1);
        assert_eq!(disconnects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn notifies_disconnect_once_when_provider_disconnects_before_first_session() {
        let (runtime_provider, controller_provider) = session::mpsc(8);
        drop(runtime_provider);

        let schema_registry = Arc::new(ArcSwap::from_pointee(SchemaRegistry::default()));
        let (report_tx, _report_rx) = broadcast::channel(8);
        let (dispatcher_tx, _dispatcher_rx) = mpsc::channel(8);

        let reports = Arc::new(AtomicUsize::new(0));
        let disconnects = Arc::new(AtomicUsize::new(0));
        let report_seen = Arc::new(Notify::new());

        let listener: Box<dyn Listener> = Box::new(CountingListener {
            reports: Arc::clone(&reports),
            disconnects: Arc::clone(&disconnects),
            report_seen,
        });

        tokio::time::timeout(
            Duration::from_secs(2),
            super::run(
                controller_provider,
                schema_registry,
                report_tx,
                dispatcher_tx,
                vec![listener],
            ),
        )
        .await
        .expect("session_manager must exit when provider is disconnected");

        assert_eq!(reports.load(Ordering::SeqCst), 0);
        assert_eq!(disconnects.load(Ordering::SeqCst), 1);
    }
}
