use std::future::Future;
use std::thread;
use std::time::Duration;

pub use qitech_framework_core::ScalarValue;
pub use qitech_framework_core::ident;
pub use qitech_framework_core::ident::DeviceHardwareIdentification;
pub use qitech_framework_core::ident::MachineIdentification;
pub use qitech_framework_core::ident::MachineInstanceIdentification;
pub use qitech_framework_core::report::ConfigPropertyEvent;
pub use qitech_framework_core::report::ConfigPropertyWriteOutcome;
pub use qitech_framework_core::report::Constraints;
pub use qitech_framework_core::report::EtherCATDeviceMetadata;
pub use qitech_framework_core::report::EtherCATReport;
pub use qitech_framework_core::report::EtherCATStatus;
use qitech_framework_core::report::EventRecord;
pub use qitech_framework_core::report::MachinesReport;
pub use qitech_framework_core::report::RuntimeEvent;
pub use qitech_framework_core::report::RuntimeInitEvent;
pub use qitech_framework_core::report::RuntimeReport;
pub use qitech_framework_core::report::StatePropertyEvent;
pub use qitech_framework_core::request::RuntimeRequestKind;
pub use qitech_framework_core::schema::MachineSchema;
pub use qitech_framework_core::session;
use qitech_framework_core::session::debug::DebugRuntimeSessionProvider;
pub use qitech_framework_core::vendors;
pub use qitech_framework_hub::HubConfiguration;
pub use qitech_framework_macros::*;
use qitech_framework_tui::Tui;
pub use qitech_framework_tui::TuiConfiguration;
pub use qitech_lib::units;

use crate::runtime::Runtime;
use crate::runtime::RuntimeConfiguration;

pub mod machine;
mod resource;

pub mod runtime;

pub type ConfigPropertyEventRecord = EventRecord<ConfigPropertyEvent>;
pub type StatePropertyEventRecord = EventRecord<StatePropertyEvent>;

#[doc(hidden)]
/// exposed for proc macros
pub mod __private {
    pub use qitech_framework_core::ScalarValue;
    pub use qitech_framework_core::ScalarValueTypeMismatchError;
    pub use qitech_framework_core::report::ConstraintViolationError;
    pub use qitech_framework_core::report::Constraints;
    pub use qitech_framework_core::schema::MeasurementDefinition;
    pub use qitech_framework_core::schema::ScalarPropertyDefinition;

    pub use crate::machine::MachineDescriptor;
    pub use crate::resource::constraints::EnumConstraints;
    pub use crate::resource::conversion::PropertyAdapter;
    pub use crate::resource::conversion::PropertyType;
}

pub fn run_debug(config: RuntimeConfiguration) {
    let runtime = Runtime::init(config, DebugRuntimeSessionProvider).unwrap();
    runtime.run().unwrap();
}

pub async fn run_with_hub(
    config_runtime: RuntimeConfiguration,
    config_hub: HubConfiguration,
) -> anyhow::Result<()> {
    let (provider_runtime, provider_controller) = session::mpsc(64);

    // Signals the hub side once the runtime thread is done. If the thread
    // panics, the sender is dropped, which also wakes the receiver.
    let (runtime_done_tx, runtime_done_rx) = tokio::sync::oneshot::channel();

    let runtime_thread = thread::spawn(move || {
        let result = (|| -> anyhow::Result<()> {
            let runtime = Runtime::init(config_runtime, provider_runtime)?;
            runtime.run()?;
            Ok(())
        })();
        _ = runtime_done_tx.send(());
        result
    });

    drive_hub_until_runtime_done(
        qitech_framework_hub::run(config_hub, provider_controller),
        runtime_done_rx,
        HUB_SHUTDOWN_GRACE_PERIOD,
        runtime_thread,
    )
    .await
}

pub async fn run_with_tui(
    runtime_config: RuntimeConfiguration,
    tui_config: TuiConfiguration,
) -> anyhow::Result<()> {
    let (runtime_provider, tui_provider) = session::mpsc(64);

    let runtime_thread = thread::spawn(move || -> anyhow::Result<()> {
        let runtime = Runtime::init(runtime_config, runtime_provider)?;
        runtime.run().unwrap();
        Ok(())
    });

    let tui_result = match Tui::create(tui_config) {
        Ok(tui) => tui.run(tui_provider).await,
        Err(err) => Err(err),
    };

    let runtime_result = runtime_thread.join().unwrap();

    tui_result?;
    runtime_result?;

    Ok(())
}

const HUB_SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_millis(500);

async fn drive_hub_until_runtime_done<F>(
    hub_fut: F,
    mut runtime_done_rx: tokio::sync::oneshot::Receiver<()>,
    grace_period: Duration,
    runtime_thread: thread::JoinHandle<anyhow::Result<()>>,
) -> anyhow::Result<()>
where
    F: Future<Output = Result<(), i64>>,
{
    tokio::pin!(hub_fut);

    tokio::select! {
        hub_result = &mut hub_fut => {
            hub_result.map_err(|code| anyhow::anyhow!("hub exited with error code {code}"))?;
            _ = tokio::time::timeout(grace_period, &mut runtime_done_rx)
                .await
                .map_err(|_| anyhow::anyhow!("hub exited while the runtime was still running"))?;
        }
        _ = &mut runtime_done_rx => {
            // Allow the hub a brief window to deliver on_runtime_disconnected()
            // and let actors flush (e.g. Socket.IO) before dropping the hub future.
            match tokio::time::timeout(grace_period, &mut hub_fut).await {
                Ok(Ok(())) => tracing::debug!("hub exited cleanly within shutdown grace period"),
                Ok(Err(code)) => {
                    tracing::warn!(code, "hub exited with error during runtime shutdown");
                }
                Err(_) => tracing::debug!(
                    ?grace_period,
                    "hub did not exit within shutdown grace period"
                ),
            }
        }
    }

    runtime_thread
        .join()
        .map_err(|_| anyhow::anyhow!("runtime thread panicked"))?
}

#[cfg(test)]
mod tests {
    use std::future;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;

    use tokio::sync::oneshot;

    use super::drive_hub_until_runtime_done;

    fn finished_runtime(
        result: anyhow::Result<()>,
    ) -> (
        oneshot::Receiver<()>,
        thread::JoinHandle<anyhow::Result<()>>,
    ) {
        let (tx, rx) = oneshot::channel();
        let handle = thread::spawn(move || result);
        _ = tx.send(());
        (rx, handle)
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_exit_allows_hub_graceful_flush_and_returns_runtime_error() {
        let (rx, handle) = finished_runtime(Err(anyhow::anyhow!("ethercat controller died")));
        let flushed = Arc::new(AtomicBool::new(false));
        let flushed_clone = Arc::clone(&flushed);

        let hub_fut = async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            flushed_clone.store(true, Ordering::SeqCst);
            Ok(())
        };

        let err = drive_hub_until_runtime_done(hub_fut, rx, Duration::from_millis(250), handle)
            .await
            .expect_err("runtime error must propagate after hub flush");

        assert!(flushed.load(Ordering::SeqCst));
        assert!(err.to_string().contains("ethercat controller died"));
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_exit_bounds_hanging_hub_and_returns_runtime_error() {
        let (rx, handle) = finished_runtime(Err(anyhow::anyhow!("runtime failed")));

        let err = drive_hub_until_runtime_done(
            future::pending::<Result<(), i64>>(),
            rx,
            Duration::from_millis(30),
            handle,
        )
        .await
        .expect_err("runtime error must propagate after grace timeout");

        assert!(err.to_string().contains("runtime failed"));
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_exit_still_returns_runtime_error_when_hub_errors_during_grace_period() {
        let (rx, handle) = finished_runtime(Err(anyhow::anyhow!("runtime failed first")));

        let hub_fut = async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Err(99)
        };

        let err = drive_hub_until_runtime_done(hub_fut, rx, Duration::from_millis(100), handle)
            .await
            .expect_err("runtime error must not be masked by hub error during grace period");

        assert!(err.to_string().contains("runtime failed first"));
    }

    #[tokio::test(start_paused = true)]
    async fn hub_clean_exit_before_runtime_signal_still_propagates_runtime_error() {
        let (tx, rx) = oneshot::channel();
        let handle = thread::spawn(|| Err(anyhow::anyhow!("runtime crashed before hub exit")));

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            _ = tx.send(());
        });

        let err =
            drive_hub_until_runtime_done(async { Ok(()) }, rx, Duration::from_millis(100), handle)
                .await
                .expect_err("runtime error must propagate when hub exits cleanly first");

        assert!(err.to_string().contains("runtime crashed before hub exit"));
    }

    #[tokio::test(start_paused = true)]
    async fn hub_clean_exit_returns_error_when_runtime_does_not_finish_in_time() {
        let (_tx, rx) = oneshot::channel();
        let handle = thread::spawn(|| Ok(()));

        let err =
            drive_hub_until_runtime_done(async { Ok(()) }, rx, Duration::from_millis(50), handle)
                .await
                .expect_err("must not return Ok(()) if hub exited while runtime is still running");

        assert!(err.to_string().contains("hub exited while the runtime"));
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_panic_propagates_as_error() {
        let (tx, rx) = oneshot::channel();
        let handle = thread::spawn(move || -> anyhow::Result<()> {
            let _guard = tx;
            panic!("simulated runtime panic");
        });

        let err = drive_hub_until_runtime_done(
            future::pending::<Result<(), i64>>(),
            rx,
            Duration::from_millis(50),
            handle,
        )
        .await
        .expect_err("panicked runtime thread must return error");

        assert!(err.to_string().contains("runtime thread panicked"));
    }
}
