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
        // Hub may already have exited and dropped the receiver.
        let _ = runtime_done_tx.send(());
        result
    });

    drive_hub_until_runtime_done(
        qitech_framework_hub::run(config_hub, provider_controller),
        runtime_done_rx,
        HUB_SHUTDOWN_GRACE_PERIOD,
        || join_runtime_thread(runtime_thread),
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

async fn drive_hub_until_runtime_done<F, J, JFut>(
    hub_fut: F,
    mut runtime_done_rx: tokio::sync::oneshot::Receiver<()>,
    grace_period: Duration,
    join_runtime: J,
) -> anyhow::Result<()>
where
    F: Future<Output = Result<(), i64>>,
    J: FnOnce() -> JFut,
    JFut: Future<Output = anyhow::Result<()>>,
{
    tokio::pin!(hub_fut);

    tokio::select! {
        hub_result = &mut hub_fut => {
            await_runtime_after_hub_exit(hub_result, runtime_done_rx, grace_period, join_runtime)
                .await
        }
        _ = &mut runtime_done_rx => {
            // Allow the hub a brief window to deliver on_runtime_disconnected()
            // and let actors flush (e.g. Socket.IO) before dropping the hub future.
            await_hub_grace_shutdown(hub_fut, grace_period).await;
            join_runtime().await
        }
    }
}

async fn await_runtime_after_hub_exit<J, JFut>(
    hub_result: Result<(), i64>,
    runtime_done_rx: tokio::sync::oneshot::Receiver<()>,
    grace_period: Duration,
    join_runtime: J,
) -> anyhow::Result<()>
where
    J: FnOnce() -> JFut,
    JFut: Future<Output = anyhow::Result<()>>,
{
    hub_result.map_err(|code| anyhow::anyhow!("hub exited with error code {code}"))?;
    if tokio::time::timeout(grace_period, runtime_done_rx)
        .await
        .is_ok()
    {
        return join_runtime().await;
    }
    Ok(())
}

async fn await_hub_grace_shutdown<F>(hub_fut: F, grace_period: Duration)
where
    F: Future<Output = Result<(), i64>>,
{
    let Ok(hub_result) = tokio::time::timeout(grace_period, hub_fut).await else {
        tracing::warn!(
            grace_period_ms = u64::try_from(grace_period.as_millis()).unwrap_or(u64::MAX),
            "hub did not exit within shutdown grace period"
        );
        return;
    };

    if let Err(code) = hub_result {
        tracing::warn!(code, "hub exited with error during runtime shutdown");
    } else {
        tracing::debug!("hub exited cleanly within shutdown grace period");
    }
}

async fn join_runtime_thread(
    runtime_thread: thread::JoinHandle<anyhow::Result<()>>,
) -> anyhow::Result<()> {
    let join_result = tokio::task::spawn_blocking(move || runtime_thread.join())
        .await
        .map_err(|err| anyhow::anyhow!("failed to join runtime thread task: {err}"))?;
    join_result.map_err(|_| anyhow::anyhow!("runtime thread panicked"))?
}

#[cfg(test)]
mod tests {
    use std::future;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;

    use tokio::sync::Notify;
    use tokio::sync::oneshot;

    use super::drive_hub_until_runtime_done;
    use super::join_runtime_thread;

    #[tokio::test(start_paused = true)]
    async fn runtime_exit_allows_hub_graceful_flush_and_returns_runtime_error() {
        let (tx, rx) = oneshot::channel();
        let (allow_flush_tx, allow_flush_rx) = oneshot::channel();
        let flushed = Arc::new(AtomicBool::new(false));
        let flushed_clone = Arc::clone(&flushed);

        let hub_fut = async move {
            allow_flush_rx
                .await
                .expect("flush trigger should be delivered");
            flushed_clone.store(true, Ordering::SeqCst);
            Ok(())
        };

        tx.send(()).expect("runtime done receiver should be live");
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            allow_flush_tx
                .send(())
                .expect("hub future should await flush trigger");
        });

        let err = drive_hub_until_runtime_done(hub_fut, rx, Duration::from_millis(250), || async {
            Err(anyhow::anyhow!("ethercat controller died"))
        })
        .await
        .expect_err("runtime error must propagate after hub flush");

        assert!(flushed.load(Ordering::SeqCst));
        assert!(err.to_string().contains("ethercat controller died"));
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_exit_bounds_hanging_hub_and_returns_runtime_error() {
        let (tx, rx) = oneshot::channel();
        tx.send(()).expect("runtime done receiver should be live");

        let err = drive_hub_until_runtime_done(
            future::pending::<Result<(), i64>>(),
            rx,
            Duration::from_millis(30),
            || async { Err(anyhow::anyhow!("runtime failed")) },
        )
        .await
        .expect_err("runtime error must propagate after grace timeout");

        assert!(err.to_string().contains("runtime failed"));
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_exit_still_returns_runtime_error_when_hub_errors_during_grace_period() {
        let (tx, rx) = oneshot::channel();
        let allow_hub_exit = Arc::new(Notify::new());
        let allow_hub_exit_waiter = Arc::clone(&allow_hub_exit);

        let hub_fut = async move {
            allow_hub_exit_waiter.notified().await;
            Err(99)
        };

        tx.send(()).expect("runtime done receiver should be live");
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            allow_hub_exit.notify_one();
        });

        let err = drive_hub_until_runtime_done(hub_fut, rx, Duration::from_millis(100), || async {
            Err(anyhow::anyhow!("runtime failed first"))
        })
        .await
        .expect_err("runtime error must not be masked by hub error during grace period");

        assert!(err.to_string().contains("runtime failed first"));
    }

    #[tokio::test(start_paused = true)]
    async fn hub_error_propagates_when_hub_exits_first() {
        let (_tx, rx) = oneshot::channel();

        let err = drive_hub_until_runtime_done(
            async { Err(42) },
            rx,
            Duration::from_millis(50),
            || async { Ok(()) },
        )
        .await
        .expect_err("hub error code must propagate");

        assert!(err.to_string().contains("42"));
    }

    #[tokio::test(start_paused = true)]
    async fn hub_clean_exit_before_runtime_signal_still_propagates_runtime_error() {
        let (tx, rx) = oneshot::channel();
        let hub_exited = Arc::new(Notify::new());
        let hub_exited_waiter = Arc::clone(&hub_exited);

        tokio::spawn(async move {
            hub_exited_waiter.notified().await;
            tx.send(())
                .expect("driver should still await runtime signal after hub exit");
        });

        let hub_fut = async move {
            hub_exited.notify_one();
            Ok(())
        };

        let err = drive_hub_until_runtime_done(hub_fut, rx, Duration::from_millis(100), || async {
            Err(anyhow::anyhow!("runtime crashed before hub exit"))
        })
        .await
        .expect_err("runtime error must propagate when hub exits cleanly first");

        assert!(err.to_string().contains("runtime crashed before hub exit"));
    }

    #[tokio::test]
    async fn join_runtime_thread_reports_panic_as_error() {
        let handle = thread::spawn(|| -> anyhow::Result<()> {
            panic!("simulated runtime panic");
        });

        let err = join_runtime_thread(handle)
            .await
            .expect_err("panicked runtime thread must return error");

        assert!(err.to_string().contains("runtime thread panicked"));
    }
}
