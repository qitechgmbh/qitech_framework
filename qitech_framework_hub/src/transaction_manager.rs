use std::collections::HashMap;

use qitech_framework_core::request::RuntimeRequest;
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
                let report = match report {
                    Ok(report) => report,
                    Err(broadcast::error::RecvError::Closed) => return,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "transaction manager lagged on reports");
                        pending.clear();
                        continue;
                    }
                };

                for response in &report.responses {
                    let Some(tx) = pending.remove(&response.request_id) else {
                        continue;
                    };

                    _ = tx.send(response.result.clone());
                }
            }
        }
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

    fn sample_command() -> RuntimeRequestKind {
        RuntimeRequestKind::ExecuteCommand {
            target: MachineInstanceIdentification {
                machine: MachineIdentification {
                    vendor_id: 1,
                    machine_id: 2,
                },
                serial: 3,
            },
            path: "mode.standby".to_string(),
        }
    }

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
    async fn fails_pending_requests_on_broadcast_lag_and_serves_subsequent_request() {
        let (report_tx, report_rx) = broadcast::channel(1);
        let (request_tx, request_rx) = mpsc::channel(8);
        let (dispatcher_tx, dispatcher_rx) = mpsc::channel(8);

        let task = tokio::spawn(super::run(report_rx, request_rx, dispatcher_rx));

        let (session_req_tx, mut session_req_rx) = mpsc::channel(8);
        dispatcher_tx
            .send(session_req_tx)
            .await
            .expect("dispatcher channel should stay open");

        // Request 1: its response is lost inside a lagged broadcast report.
        let (lost_tx, lost_rx) = oneshot::channel();
        request_tx
            .send((sample_command(), lost_tx))
            .await
            .expect("request channel should stay open");
        let lost_req = tokio::time::timeout(Duration::from_secs(1), session_req_rx.recv())
            .await
            .expect("request 1 should be dispatched promptly")
            .expect("session request sender should stay open");

        let mut dropped_response_report = RuntimeReport::default();
        dropped_response_report.responses.push(RuntimeResponse {
            request_id: lost_req.request_id,
            result: Ok(()),
        });
        report_tx
            .send(Arc::new(dropped_response_report))
            .expect("report receiver should stay alive");
        // Overwrite the capacity-1 ring slot so request 1's response is skipped.
        report_tx
            .send(Arc::new(RuntimeReport::default()))
            .expect("report receiver should stay alive");

        let lost_outcome = tokio::time::timeout(Duration::from_secs(1), lost_rx)
            .await
            .expect("lagged pending request must not hang forever");
        assert!(lost_outcome.is_err());

        // Request 2 sent after lag recovery still completes normally.
        let (ok_tx, ok_rx) = oneshot::channel();
        request_tx
            .send((sample_command(), ok_tx))
            .await
            .expect("request channel should stay open");
        let ok_req = tokio::time::timeout(Duration::from_secs(1), session_req_rx.recv())
            .await
            .expect("request 2 should be dispatched promptly")
            .expect("session request sender should stay open");

        let mut response_report = RuntimeReport::default();
        response_report.responses.push(RuntimeResponse {
            request_id: ok_req.request_id,
            result: Ok(()),
        });
        report_tx
            .send(Arc::new(response_report))
            .expect("report receiver should stay alive");

        let outcome = tokio::time::timeout(Duration::from_secs(1), ok_rx)
            .await
            .expect("subsequent response should arrive after lag recovery")
            .expect("responder should not be dropped");
        assert!(outcome.is_ok());

        drop(report_tx);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("transaction_manager should exit when report_tx closes")
            .expect("transaction_manager task should not panic");
    }
}
