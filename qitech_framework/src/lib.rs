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

const HUB_SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_millis(500);

async fn drive_hub_until_runtime_done<F>(
    hub_fut: F,
    mut runtime_done_rx: tokio::sync::oneshot::Receiver<()>,
    grace_period: Duration,
    join_runtime: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()>
where
    F: Future<Output = Result<(), i64>>,
{
    tokio::pin!(hub_fut);

    tokio::select! {
        hub_result = &mut hub_fut => {
            hub_result.map_err(|code| anyhow::anyhow!("hub exited with error code {code}"))?;
            if tokio::time::timeout(grace_period, &mut runtime_done_rx).await.is_ok() {
                return join_runtime();
            }
            Ok(())
        }
        _ = &mut runtime_done_rx => {
            // Allow the hub a brief window to deliver on_runtime_disconnected()
            // and let actors flush (e.g. Socket.IO) before dropping the hub future.
            _ = tokio::time::timeout(grace_period, &mut hub_fut).await;
            join_runtime()
        }
    }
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
        move || match runtime_thread.join() {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!("runtime thread panicked")),
        },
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::drive_hub_until_runtime_done;

    #[tokio::test]
    async fn runtime_exit_allows_hub_graceful_flush_and_returns_runtime_error() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let flushed = Arc::new(AtomicBool::new(false));
        let flushed_clone = flushed.clone();

        let hub_fut = async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            flushed_clone.store(true, Ordering::SeqCst);
            Ok(())
        };

        tx.send(()).unwrap();

        let err = drive_hub_until_runtime_done(hub_fut, rx, Duration::from_millis(250), || {
            Err(anyhow::anyhow!("ethercat controller died"))
        })
        .await
        .unwrap_err();

        assert!(flushed.load(Ordering::SeqCst));
        assert!(err.to_string().contains("ethercat controller died"));
    }

    #[tokio::test]
    async fn runtime_exit_bounds_hanging_hub_and_returns_runtime_error() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        tx.send(()).unwrap();

        let err = drive_hub_until_runtime_done(
            std::future::pending::<Result<(), i64>>(),
            rx,
            Duration::from_millis(30),
            || Err(anyhow::anyhow!("runtime failed")),
        )
        .await
        .unwrap_err();

        assert!(err.to_string().contains("runtime failed"));
    }

    #[tokio::test]
    async fn hub_error_propagates_when_hub_exits_first() {
        let (_tx, rx) = tokio::sync::oneshot::channel();

        let err =
            drive_hub_until_runtime_done(async { Err(42) }, rx, Duration::from_millis(50), || {
                Ok(())
            })
            .await
            .unwrap_err();

        assert!(err.to_string().contains("42"));
    }

    #[tokio::test]
    async fn hub_clean_exit_before_runtime_signal_still_propagates_runtime_error() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            _ = tx.send(());
        });

        let err =
            drive_hub_until_runtime_done(async { Ok(()) }, rx, Duration::from_millis(100), || {
                Err(anyhow::anyhow!("runtime crashed before hub exit"))
            })
            .await
            .unwrap_err();

        assert!(err.to_string().contains("runtime crashed before hub exit"));
    }
}
