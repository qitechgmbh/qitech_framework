use std::collections::HashMap;
use std::sync::Arc;

use qitech_framework_core::report::RuntimeReport;
use qitech_framework_core::request::RuntimeRequest;
use qitech_framework_core::request::RuntimeResponse;
use tokio::sync::broadcast;
use tokio::sync::mpsc;

use crate::RuntimeReportReceiver;
use crate::RuntimeRequestReceiver;
use crate::RuntimeRequestResponder;

#[tracing::instrument(skip_all)]
pub async fn run(
    mut report_rx: RuntimeReportReceiver,
    mut request_receiver: RuntimeRequestReceiver,
    mut request_dispatcher_rx: mpsc::Receiver<mpsc::Sender<RuntimeRequest>>,
) {
    let mut request_counter = 0u64;
    let mut request_tx = None;
    let mut pending: HashMap<u64, RuntimeRequestResponder> = HashMap::new();

    loop {
        tokio::select! {
            biased;

            sender = request_dispatcher_rx.recv() => {
                let Some(sender) = sender else {
                    return;
                };
                request_tx = Some(sender);
            }

            request = request_receiver.recv() => {
                let Some((kind, responder)) = request else {
                    // no more request senders, exit
                    return;
                };

                let Some(tx) = request_tx.as_mut() else {
                    // drop responder to signal that no request can be made
                    _ = responder;
                    continue;
                };

                let request_id = request_counter;
                request_counter += 1;

                let request = RuntimeRequest { request_id, kind };

                if tx.send(request).await.is_err() {
                    // session was terminated, cannot send new requests.
                    // But can still respond to pending ones
                    request_tx = None;
                    continue;
                }

                pending.insert(request_id, responder);
            }

            report = report_rx.recv() => {
                if !handle_report_message(report, &mut pending) {
                    return;
                }
            }
        }
    }
}

fn handle_report_message(
    result: Result<Arc<RuntimeReport>, broadcast::error::RecvError>,
    pending: &mut HashMap<u64, RuntimeRequestResponder>,
) -> bool {
    result.map_or_else(handle_report_recv_error, |report| {
        dispatch_report_responses(&report.responses, pending);
        true
    })
}

fn handle_report_recv_error(err: broadcast::error::RecvError) -> bool {
    match err {
        broadcast::error::RecvError::Closed => false,
        broadcast::error::RecvError::Lagged(skipped) => {
            tracing::warn!(skipped, "transaction manager lagged on reports");
            true
        }
    }
}

fn dispatch_report_responses(
    responses: &[RuntimeResponse],
    pending: &mut HashMap<u64, RuntimeRequestResponder>,
) {
    for response in responses {
        let Some(tx) = pending.remove(&response.request_id) else {
            continue;
        };

        // Caller may have dropped its response receiver.
        let _ = tx.send(response.result.clone());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use qitech_framework_core::ident::MachineIdentification;
    use qitech_framework_core::ident::MachineInstanceIdentification;
    use qitech_framework_core::report::RuntimeReport;
    use qitech_framework_core::request::RuntimeRequestKind;
    use qitech_framework_core::request::RuntimeResponse;
    use tokio::sync::broadcast;
    use tokio::sync::mpsc;
    use tokio::sync::oneshot;

    #[tokio::test(start_paused = true)]
    async fn exits_cleanly_when_request_dispatcher_channel_closes() {
        let (_report_tx, report_rx) = broadcast::channel(8);
        let (_request_tx, request_rx) = mpsc::channel(8);
        let (dispatcher_tx, dispatcher_rx) = mpsc::channel(8);

        drop(dispatcher_tx);

        tokio::time::timeout(
            Duration::from_secs(1),
            super::run(report_rx, request_rx, dispatcher_rx),
        )
        .await
        .expect("transaction_manager did not exit when dispatcher channel closed");
    }

    #[tokio::test(start_paused = true)]
    async fn exits_cleanly_when_report_channel_closes() {
        let (report_tx, report_rx) = broadcast::channel(8);
        let (_request_tx, request_rx) = mpsc::channel(8);
        let (_dispatcher_tx, dispatcher_rx) = mpsc::channel(8);

        drop(report_tx);

        tokio::time::timeout(
            Duration::from_secs(1),
            super::run(report_rx, request_rx, dispatcher_rx),
        )
        .await
        .expect("transaction_manager did not exit when report channel closed");
    }

    #[tokio::test(start_paused = true)]
    async fn continues_after_broadcast_lag_and_delivers_subsequent_response() {
        let (report_tx, report_rx) = broadcast::channel(1);
        let (request_tx, request_rx) = mpsc::channel(8);
        let (dispatcher_tx, dispatcher_rx) = mpsc::channel(8);

        let task = tokio::spawn(super::run(report_rx, request_rx, dispatcher_rx));

        let (session_req_tx, mut session_req_rx) = mpsc::channel(8);
        dispatcher_tx
            .send(session_req_tx)
            .await
            .expect("dispatcher channel should stay open");

        let target = MachineInstanceIdentification {
            machine: MachineIdentification {
                vendor_id: 1,
                machine_id: 2,
            },
            serial: 3,
        };
        let (responder_tx, responder_rx) = oneshot::channel();
        request_tx
            .send((
                RuntimeRequestKind::ExecuteCommand {
                    target,
                    path: "mode.standby".to_string(),
                },
                responder_tx,
            ))
            .await
            .expect("request channel should stay open");

        let dispatched = tokio::time::timeout(Duration::from_secs(1), session_req_rx.recv())
            .await
            .expect("request should be dispatched promptly")
            .expect("session request sender should stay open");

        // Overflow the capacity-1 broadcast channel before the task polls report_rx again.
        report_tx
            .send(Arc::new(RuntimeReport::default()))
            .expect("report receiver should stay alive");
        report_tx
            .send(Arc::new(RuntimeReport::default()))
            .expect("report receiver should stay alive");

        let mut response_report = RuntimeReport::default();
        response_report.responses.push(RuntimeResponse {
            request_id: dispatched.request_id,
            result: Ok(()),
        });
        report_tx
            .send(Arc::new(response_report))
            .expect("report receiver should stay alive");

        let outcome = tokio::time::timeout(Duration::from_secs(1), responder_rx)
            .await
            .expect("response should arrive after broadcast lag")
            .expect("responder should not be dropped");
        assert!(outcome.is_ok());

        drop(report_tx);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("transaction_manager should exit when report_tx closes")
            .expect("transaction_manager task should not panic");
    }
}
