use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::thread::sleep;
use std::time::Duration;
use std::time::Instant;

use bitvec::view::BitView;
use chrono::Utc;
use qitech_framework_core::ident::MachineInstanceIdentification;
use qitech_framework_core::report::CommandEvent;
use qitech_framework_core::report::EtherCATReport;
use qitech_framework_core::report::LogLevel;
use qitech_framework_core::report::LogRecord;
use qitech_framework_core::report::LogSource;
use qitech_framework_core::report::MeasurementSnapshot;
use qitech_framework_core::report::RuntimeEvent;
use qitech_framework_core::report::RuntimeReport;
use qitech_framework_core::report::error::ActErrorImpact;
use qitech_framework_core::session::RuntimeTransport;
use qitech_framework_core::session::runtime::SessionRunning;
use qitech_lib::ethercat_hal::OpCycleError;
use qitech_lib::ethercat_hal::OpCycleFailure;
use qitech_lib::ethercat_hal::is_subdevice_operational_in_mask;
use qitech_lib::xtrem::XtremBusHandle;
use types::Config;

pub mod error;

mod types;
use types::EtherCATController;
use types::EtherCATSubDevice;
use types::HardwareRegistry;
use types::MachineInstance;
use types::MachineRegistry;

mod ethercat;
mod init;
mod modbus_rtu;
mod utils;
mod xtrem;

mod config;
pub use config::EtherCATConfig;
use config::ModbusRtuConfig;
pub use config::RuntimeConfiguration;
pub use config::XtremConfig;
pub use xtrem::XtremDeviceBuild;

use crate::machine::Hardware;
use crate::machine::hardware::ModbusRTUDeviceIdentified;
use crate::resource::Journals;
use crate::resource::ResourceRegistry;
use crate::runtime::error::RuntimeError;
mod request;

pub struct Runtime<T: RuntimeTransport> {
    report: RuntimeReport,
    session: SessionRunning<T>,

    // --- resource managers ---
    journals: Journals,
    resources: ResourceRegistry,

    // --- registries ---
    machine_registry: MachineRegistry,
    hardware_registry: HardwareRegistry,

    // --- instances ---
    machine_instances: Vec<MachineInstance>,
    sub_devices: Vec<EtherCATSubDevice>,
    ecat_controller: Option<EtherCATController>,

    _xtrem_bus: Option<XtremBusHandle>,
    modbus: Option<modbus_rtu::ModbusManager>,
    modbus_config: Option<ModbusRtuConfig>,

    // --- misc ---
    config: Config,
    last_export_ts: Instant,

    /// how many reports have we exported
    export_count: Rc<Cell<u64>>,

    /// live snapshot of `controller.check_all_op()` shared with machine instances
    ethercat_all_op: Rc<Cell<bool>>,

    last_ecat_error_milestone_bucket: u64,
    ecat_health_tracker: EcatHealthTracker,

    config_mode: bool,
}

impl<T: RuntimeTransport> Runtime<T> {
    pub fn run(mut self) -> Result<(), RuntimeError> {
        let mut last_update = Instant::now();

        loop {
            let now = Instant::now();
            let dt = now.duration_since(last_update);
            last_update = now;
            self.tick(now, dt)?;
        }
    }

    fn tick(&mut self, now: Instant, dt: Duration) -> Result<(), RuntimeError> {
        // --- drain first, so a fatal failure is logged before we bail out below ---
        self.drain_ecat_cycle_errors();

        if self.controller_finished() {
            return Err(RuntimeError::EtherCATControllerDied);
        }

        if let Some(controller) = &self.ecat_controller {
            let all_op = controller.check_all_op();
            self.ethercat_all_op.set(all_op);
            self.report.ethercat.all_subdevices_operational = all_op;
        }

        if !self.config_mode {
            self.write_ecat_inputs();
        }

        self.process_requests();

        if !self.config_mode {
            self.update_modbus();
            self.run_machines(dt);
        }

        // --- sync cache so subscribed properties get the latest data next cycle ---
        self.resources.config_properties.sync_cache();
        self.resources.state_properties.sync_cache();
        self.resources.measurements.sync_cache();

        if !self.config_mode {
            self.write_ecat_outputs();
        }

        // --- record timings ---
        self.report
            .timings
            .record(now.elapsed(), self.config.cycle_period);

        // --- export if due ---
        self.export_report_if_due(now);

        // --- sleep remaining duration ---
        let elapsed = now.elapsed();
        if let Some(remaining) = self.config.cycle_period.checked_sub(elapsed) {
            sleep(remaining);
        }

        Ok(())
    }

    fn update_modbus(&mut self) {
        let Some(modbus) = &mut self.modbus else {
            return;
        };

        let mut events = Vec::new();
        modbus.update(|ident, event| events.push((ident, event.clone())));

        let mut hardware_added = false;

        for (ident, event) in events {
            match event {
                modbus_rtu::WatchEvent::Detached { binding, device } => {
                    tracing::warn!(%ident, binding, device, "modbus rtu device detached");

                    if self.remove_modbus_hardware(ident, &binding) {
                        self.remove_machine(ident);
                    }
                }

                modbus_rtu::WatchEvent::Attached { binding, device } => {
                    tracing::info!(%ident, binding, device, "modbus rtu device attached");

                    // --- drop a stale device still bound to this path ---
                    if self.remove_modbus_hardware(ident, &binding) {
                        self.remove_machine(ident);
                    }

                    let Some(entry) = self
                        .modbus_config
                        .as_ref()
                        .and_then(|config| config.entries.get(&binding))
                    else {
                        continue;
                    };

                    let device = match (entry.init)(device) {
                        Ok(v) => v,
                        Err(e) => {
                            tracing::error!(%ident, binding, e, "modbus rtu device init failed");
                            continue;
                        }
                    };

                    self.hardware_registry
                        .entry(ident)
                        .or_default()
                        .push(Hardware::ModbusRTU(ModbusRTUDeviceIdentified {
                            device,
                            binding,
                        }));

                    hardware_added = true;
                }
            }
        }

        if hardware_added {
            self.build_machines();
        }
    }

    /// Removes the modbus rtu hardware bound to `binding` from `ident`, returns if any was removed
    fn remove_modbus_hardware(
        &mut self,
        ident: MachineInstanceIdentification,
        binding: &str,
    ) -> bool {
        let Some(hardware) = self.hardware_registry.get_mut(&ident) else {
            return false;
        };

        let len = hardware.len();
        hardware.retain(|hw| !matches!(hw, Hardware::ModbusRTU(m) if m.binding == binding));
        let removed = hardware.len() != len;

        if hardware.is_empty() {
            self.hardware_registry.remove(&ident);
        }

        removed
    }

    fn remove_machine(&mut self, ident: MachineInstanceIdentification) {
        let Some(i) = self.machine_instances.iter().position(|m| m.ident == ident) else {
            return;
        };

        self.machine_instances.swap_remove(i);
        self.report
            .events
            .push(RuntimeEvent::RemovedMachine { ident });
    }

    /// Builds every machine in the hardware registry that has no instance yet
    fn build_machines(&mut self) {
        let results = utils::build_machines(utils::BuildMachinesContext {
            export_count: &self.export_count,
            ethercat_all_op: &self.ethercat_all_op,
            machine_registry: &self.machine_registry,
            hardware_registry: &self.hardware_registry,
            ecat_interface: self.ecat_controller.as_ref().map(|c| c.get_channel()),
            journals: &mut self.journals,
            resources: &mut self.resources,
            machine_instances: &mut self.machine_instances,
        });

        for (ident, result) in results {
            match result {
                Ok(()) => self
                    .report
                    .events
                    .push(RuntimeEvent::AddedMachine { ident }),
                Err(e) => tracing::warn!(%ident, %e, "failed to build machine"),
            }
        }
    }

    fn controller_finished(&self) -> bool {
        self.ecat_controller
            .as_ref()
            .and_then(|c| c.join_handle.as_ref())
            .is_some_and(|h| h.is_finished())
    }

    fn export_report_if_due(&mut self, now: Instant) {
        // --- check if export is due ---
        if now.duration_since(self.last_export_ts) < self.config.export_interval {
            return;
        }

        // --- collect data ---
        self.report.timestamp = Utc::now();

        // --- extract config property events ---
        self.journals.config_property.drain_with(|x| {
            self.report.machines.config_property_records.push(x);
        });

        // --- extract state property events ---
        self.journals.state_property.drain_with(|x| {
            self.report.machines.state_property_records.push(x);
        });

        // --- sample measurements ---
        for descriptor in self.resources.measurements.iter() {
            let convert = descriptor.metadata;
            let value = unsafe { (convert)(descriptor.p_value) };

            // TODO: faster way to eliminate slots !
            if !self
                .machine_instances
                .iter()
                .any(|x| x.ident == descriptor.ident)
            {
                // machine is disabled, skip
                continue;
            }

            self.report
                .machines
                .measurement_snapshots
                .push(MeasurementSnapshot {
                    machine: descriptor.ident,
                    path: descriptor.resource.to_string(),
                    value,
                });
        }

        // --- scan for capability updates ---
        for instance in &mut self.machine_instances {
            for (path, handle) in &mut instance.commands {
                if let Some(get_capability) = &handle.can_execute_fn {
                    let capability = (get_capability)(instance.machine.as_ref());

                    if capability != handle.capability_prev {
                        self.journals.command.record(
                            instance.ident,
                            path,
                            CommandEvent::CapabilityChanged(capability.clone()),
                        );
                    }

                    handle.capability_prev = capability;
                }
            }
        }

        self.journals.command.drain_with(|x| {
            self.report.machines.command_records.push(x);
        });

        // --- collect emitted events ---
        self.journals.event.drain_with(|x| {
            self.report.machines.event_records.push(x);
        });

        // --- export report ---
        self.session.send_report(self.report.clone()).unwrap();

        // --- reset report data ---
        self.report.reset();

        // --- reset timer ---
        self.last_export_ts = now;
        self.export_count.set(self.export_count.get() + 1);
    }

    fn run_machines(&mut self, dt: Duration) {
        let mut i = 0;

        while i < self.machine_instances.len() {
            match self.machine_instances[i].machine.act(dt) {
                Ok(()) => i += 1,

                Err(e) if e.impact != ActErrorImpact::Irrecoverable => i += 1,

                Err(_) => {
                    // --- machine cannot recover, remove it ---
                    let MachineInstance { ident, .. } = self.machine_instances.swap_remove(i);

                    // --- record the change ---
                    self.report
                        .events
                        .push(RuntimeEvent::RemovedMachine { ident });
                }
            }
        }
    }

    // --- ethercat managment ---

    fn drain_ecat_cycle_errors(&mut self) {
        let Some(controller) = &self.ecat_controller else {
            return;
        };

        let last_bucket = &mut self.last_ecat_error_milestone_bucket;
        let logs = &mut self.report.logs;
        self.ecat_health_tracker.drain_errors(
            || controller.get_current_cycle(),
            || controller.try_recv_op_error(),
            &mut self.report.ethercat,
            |err| log_ecat_cycle_error(err, last_bucket, logs),
        );
    }

    fn write_ecat_inputs(&mut self) {
        let Some(controller) = &mut self.ecat_controller else {
            return;
        };

        let op_mask = controller.subdevice_op_mask();
        let inputs = controller
            .get_inputs()
            .expect("There should always be an input (latest state)");

        for i in 0..self.sub_devices.len() {
            let (meta_dev, dev) = &self.sub_devices[i];
            let input_bits_slice = &inputs.view_bits()[meta_dev.start_tx..meta_dev.end_tx];
            let operational = is_subdevice_operational_in_mask(op_mask, meta_dev.device_address);

            let mut dev = dev.borrow_mut();
            dev.set_bus_operational(operational);
            _ = dev.input(input_bits_slice);
            _ = dev.input_post_process();
        }
    }

    fn write_ecat_outputs(&mut self) {
        let Some(controller) = &mut self.ecat_controller else {
            return;
        };

        let Some(outputs) = controller.write_outputs() else {
            return;
        };

        for i in 0..self.sub_devices.len() {
            let (meta_dev, dev) = &self.sub_devices[i];
            let output_bit_slice = &mut outputs.view_bits_mut()[meta_dev.start_rx..meta_dev.end_rx];

            let mut dev = dev.borrow_mut();
            _ = dev.output_pre_process();
            _ = dev.output(output_bit_slice);
        }

        controller.send_outputs();
    }
}

/// Classifies `OpCycleError` streams into frame losses (including rescued retries while carrier is
/// up) vs distinct link-drop episodes (including delayed carrier-down transitions mid-outage).
#[derive(Default)]
struct EcatHealthTracker {
    episode_saw_carrier_down: bool,
    last_error_cycle: Option<u64>,
}

impl EcatHealthTracker {
    /// Samples the controller cycle counter *before* draining pending OP errors so any error
    /// published prior to `increment_cycle()` (`Ordering::Release`) is drained in this pass.
    fn drain_errors(
        &mut self,
        observe_cycle: impl FnOnce() -> u64,
        mut next_error: impl FnMut() -> Option<OpCycleError>,
        report: &mut EtherCATReport,
        mut on_error: impl FnMut(&OpCycleError),
    ) {
        let observed_cycle = observe_cycle();
        let mut drained_any = false;
        while let Some(err) = next_error() {
            drained_any = true;
            self.record_event(&err, report);
            on_error(&err);
        }

        if !drained_any {
            self.on_cycle_observed(observed_cycle, report);
        }
    }

    fn record_event(&mut self, err: &OpCycleError, report: &mut EtherCATReport) {
        let is_new_episode = self
            .last_error_cycle
            .is_some_and(|prev| (err.cycle.wrapping_sub(prev) as i64) >= 2);
        if is_new_episode {
            self.episode_saw_carrier_down = false;
        }
        if self
            .last_error_cycle
            .is_none_or(|prev| (err.cycle.wrapping_sub(prev) as i64) >= 0)
        {
            self.last_error_cycle = Some(err.cycle);
        }

        if matches!(err.failure, OpCycleFailure::RescuedRetry) {
            let retries = u64::from(err.rescued_retries.max(1));
            report.rescued_retries_total += retries;
            self.record_carrier_status(err.carrier_down, retries, report);
            return;
        }

        report.record_failed_cycle(err.consecutive_failures);
        self.record_carrier_status(err.carrier_down, 1, report);
    }

    fn record_carrier_status(
        &mut self,
        carrier_down: bool,
        frame_loss_increment: u64,
        report: &mut EtherCATReport,
    ) {
        if !carrier_down {
            report.frame_losses_total += frame_loss_increment;
            report.carrier_down = false;
            return;
        }

        if !self.episode_saw_carrier_down {
            self.episode_saw_carrier_down = true;
            report.link_drops_total += 1;
        }
        report.carrier_down = true;
    }

    /// Clears an active link-drop episode once the master cycle counter has advanced by at least
    /// two cycles past the last error with no further errors (proving at least one clean `tx_rx`).
    fn on_cycle_observed(&mut self, observed_cycle: u64, report: &mut EtherCATReport) {
        let Some(last_err_cycle) = self.last_error_cycle else {
            return;
        };
        if (observed_cycle.wrapping_sub(last_err_cycle) as i64) >= 2 {
            self.last_error_cycle = None;
            self.episode_saw_carrier_down = false;
            report.carrier_down = false;
        }
    }
}

fn log_ecat_cycle_error(
    err: &OpCycleError,
    last_milestone_bucket: &mut u64,
    logs: &mut Vec<LogRecord>,
) {
    let Some(failure) = format_hard_failure(&err.failure) else {
        tracing::debug!(
            cycle = err.cycle,
            rescued_retries = err.rescued_retries,
            carrier_down = err.carrier_down,
            "ethercat cycle succeeded after internal PDU retries"
        );
        return;
    };

    if !should_emit_ecat_cycle_error_log(
        err.consecutive_failures,
        err.failure_duration,
        err.fatal,
        last_milestone_bucket,
    ) {
        return;
    }

    let failure_duration_ms = u64::try_from(err.failure_duration.as_millis()).unwrap_or(u64::MAX);
    if err.fatal {
        tracing::error!(
            cycle = err.cycle,
            consecutive_failures = err.consecutive_failures,
            failure_duration_ms,
            carrier_down = err.carrier_down,
            failure,
            "ethercat cycle failed, controller stopped"
        );
        return;
    }

    tracing::warn!(
        cycle = err.cycle,
        consecutive_failures = err.consecutive_failures,
        failure_duration_ms,
        carrier_down = err.carrier_down,
        failure,
        "ethercat cycle failed, frame lost"
    );

    logs.push(build_ecat_cycle_error_log(
        err,
        failure_duration_ms,
        &failure,
    ));
}

fn format_hard_failure(failure: &OpCycleFailure) -> Option<String> {
    match failure {
        OpCycleFailure::RescuedRetry => None,
        OpCycleFailure::TxRx(error) => Some(error.to_string()),
        OpCycleFailure::TxRxThreadExited(reason) => Some(format!("tx/rx thread exited: {reason}")),
    }
}

fn build_ecat_cycle_error_log(
    err: &OpCycleError,
    failure_duration_ms: u64,
    failure: &str,
) -> LogRecord {
    let attributes = HashMap::from([
        ("cycle".to_string(), err.cycle.to_string()),
        (
            "consecutive_failures".to_string(),
            err.consecutive_failures.to_string(),
        ),
        (
            "failure_duration_ms".to_string(),
            failure_duration_ms.to_string(),
        ),
        ("carrier_down".to_string(), err.carrier_down.to_string()),
    ]);

    LogRecord {
        timestamp: Utc::now(),
        level: LogLevel::Warn,
        source: LogSource::Runtime,
        message: format!("ethercat cycle {} failed: {failure}", err.cycle),
        attributes,
    }
}

/// Throttles OP cycle error logging to streak milestones (first, 10th, every 500 ms, and fatal).
fn should_emit_ecat_cycle_error_log(
    consecutive_failures: u32,
    failure_duration: Duration,
    fatal: bool,
    last_milestone_bucket: &mut u64,
) -> bool {
    if consecutive_failures == 1 {
        *last_milestone_bucket = 0;
        return true;
    }
    let duration_ms = u64::try_from(failure_duration.as_millis()).unwrap_or(u64::MAX);
    let bucket = duration_ms / 500;
    if fatal || consecutive_failures == 10 {
        *last_milestone_bucket = (*last_milestone_bucket).max(bucket);
        return true;
    }
    if bucket > *last_milestone_bucket {
        *last_milestone_bucket = bucket;
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use qitech_framework_core::report::EtherCATReport;
    use qitech_lib::ethercat_hal::OpCycleError;
    use qitech_lib::ethercat_hal::OpCycleFailure;

    use super::EcatHealthTracker;
    use super::log_ecat_cycle_error;
    use super::should_emit_ecat_cycle_error_log;

    fn hard_failure(cycle: u64, consecutive: u32, carrier_down: bool) -> OpCycleError {
        OpCycleError {
            cycle,
            failure: OpCycleFailure::TxRxThreadExited("sim".to_string()),
            consecutive_failures: consecutive,
            failure_duration: Duration::from_millis(u64::from(consecutive) * 75),
            fatal: false,
            rescued_retries: 0,
            carrier_down,
        }
    }

    fn rescued(cycle: u64, count: u32, carrier_down: bool) -> OpCycleError {
        OpCycleError {
            cycle,
            failure: OpCycleFailure::RescuedRetry,
            consecutive_failures: 0,
            failure_duration: Duration::ZERO,
            fatal: false,
            rescued_retries: count,
            carrier_down,
        }
    }

    #[test]
    fn ecat_cycle_error_logging_throttles_and_avoids_double_log_at_500ms() {
        let mut bucket = 99u64;
        let check = |n, ms, fatal, b: &mut u64| {
            should_emit_ecat_cycle_error_log(n, Duration::from_millis(ms), fatal, b)
        };

        assert!(check(1, 50, false, &mut bucket));
        assert_eq!(bucket, 0);
        for n in 2..=9 {
            assert!(!check(n, u64::from(n) * 50, false, &mut bucket));
        }

        assert!(check(10, 500, false, &mut bucket));
        assert_eq!(bucket, 1);
        assert!(!check(11, 550, false, &mut bucket));
        assert!(check(20, 1000, false, &mut bucket));
        assert_eq!(bucket, 2);

        assert!(check(21, 1010, true, &mut bucket));
        assert!(should_emit_ecat_cycle_error_log(
            22,
            Duration::MAX,
            false,
            &mut bucket
        ));
        assert_eq!(bucket, u64::MAX / 500);
        assert!(check(1, 0, false, &mut bucket));
        assert_eq!(bucket, 0);
    }

    #[test]
    fn ecat_health_tracker_separates_frame_losses_rescued_retries_and_delayed_link_drops() {
        let mut tracker = EcatHealthTracker::default();
        let mut report = EtherCATReport::default();
        assert!(!report.all_subdevices_operational);

        tracker.record_event(&rescued(10, 2, false), &mut report);
        assert_eq!(report.rescued_retries_total, 2);
        assert_eq!(report.frame_losses_total, 2);
        assert_eq!(report.failed_cycles_total, 0);
        assert_eq!(report.link_drops_total, 0);
        assert!(!report.carrier_down);

        tracker.record_event(&hard_failure(20, 1, false), &mut report);
        tracker.record_event(&hard_failure(21, 2, false), &mut report);
        assert_eq!(report.frame_losses_total, 4);
        assert_eq!(report.link_drops_total, 0);
        assert!(!report.carrier_down);

        tracker.record_event(&hard_failure(22, 3, true), &mut report);
        tracker.record_event(&hard_failure(23, 4, true), &mut report);
        tracker.record_event(&hard_failure(24, 5, true), &mut report);
        assert_eq!(report.link_drops_total, 1);
        assert_eq!(report.frame_losses_total, 4);
        assert!(report.carrier_down);

        // Stuck in cycle 25 (last_error + 1): carrier_down remains active.
        tracker.on_cycle_observed(25, &mut report);
        assert!(report.carrier_down);

        // Cycle 26 proves cycle 25 succeeded cleanly: episode closes.
        tracker.on_cycle_observed(26, &mut report);
        assert!(!report.carrier_down);

        tracker.record_event(&hard_failure(100, 1, true), &mut report);
        assert_eq!(report.link_drops_total, 2);
        assert!(report.carrier_down);

        report.all_subdevices_operational = false;
        report.reset();
        assert_eq!(report.failed_cycles, 0);
        assert_eq!(report.max_consecutive_failures, 0);
        assert_eq!(report.frame_losses_total, 4);
        assert_eq!(report.rescued_retries_total, 2);
        assert_eq!(report.link_drops_total, 2);
        assert!(report.carrier_down);
        assert!(!report.all_subdevices_operational);
    }

    #[test]
    fn ecat_health_tracker_rescued_then_hard_failure_counts_single_link_drop() {
        let mut tracker = EcatHealthTracker::default();
        let mut report = EtherCATReport::default();

        tracker.record_event(&rescued(20, 1, true), &mut report);
        tracker.record_event(&hard_failure(21, 1, true), &mut report);
        assert_eq!(report.link_drops_total, 1);
        assert_eq!(report.rescued_retries_total, 1);
        assert_eq!(report.failed_cycles_total, 1);
        assert!(report.carrier_down);

        tracker.on_cycle_observed(23, &mut report);
        assert!(!report.carrier_down);

        // Adjacent rescued retries with carrier down also belong to one link-drop episode.
        tracker.record_event(&rescued(30, 1, true), &mut report);
        tracker.record_event(&rescued(31, 1, true), &mut report);
        assert_eq!(report.link_drops_total, 2);
        assert_eq!(report.rescued_retries_total, 3);
        assert!(report.carrier_down);
    }

    #[test]
    fn ecat_health_tracker_mid_outage_carrier_flap_counts_single_link_drop() {
        let mut tracker = EcatHealthTracker::default();
        let mut report = EtherCATReport::default();

        tracker.record_event(&hard_failure(20, 1, true), &mut report);
        tracker.record_event(&hard_failure(21, 2, false), &mut report);
        assert!(!report.carrier_down);
        assert_eq!(report.frame_losses_total, 1);
        assert_eq!(report.link_drops_total, 1);

        tracker.record_event(&hard_failure(22, 3, true), &mut report);
        assert!(report.carrier_down);
        assert_eq!(report.link_drops_total, 1);
    }

    #[test]
    fn ecat_health_tracker_clean_cycle_closes_episode_while_in_progress_cycle_does_not() {
        let mut tracker = EcatHealthTracker::default();
        let mut report = EtherCATReport::default();

        tracker.record_event(&hard_failure(20, 1, true), &mut report);
        assert_eq!(report.link_drops_total, 1);

        // Cycle 21 is still in progress: carrier_down stays active and failing cycle 21 stays in episode 1.
        tracker.on_cycle_observed(21, &mut report);
        assert!(report.carrier_down);
        tracker.record_event(&hard_failure(21, 2, true), &mut report);
        assert_eq!(report.link_drops_total, 1);

        // Observing cycle 23 proves cycle 22 succeeded cleanly, ending episode 1.
        tracker.on_cycle_observed(23, &mut report);
        assert!(!report.carrier_down);
        tracker.record_event(&hard_failure(24, 1, true), &mut report);
        assert_eq!(report.link_drops_total, 2);

        // Clean cycle 25 between failures 24 and 26 starts a new episode even if drained in one batch.
        tracker.record_event(&hard_failure(26, 1, true), &mut report);
        assert_eq!(report.link_drops_total, 3);
    }

    #[test]
    fn ecat_health_tracker_sample_before_drain_prevents_toctou_double_count() {
        let mut tracker = EcatHealthTracker::default();
        let mut report = EtherCATReport::default();
        let cycle = AtomicU64::new(25);
        let mut queue = VecDeque::new();

        tracker.record_event(&hard_failure(24, 1, true), &mut report);
        assert_eq!(report.link_drops_total, 1);
        assert!(report.carrier_down);

        // Simulate controller finishing cycle 25 right after Runtime observes cycle=25 and before
        // draining: master enqueues cycle 25 and bumps cycle to 26 while drain sees an empty queue.
        tracker.drain_errors(
            || cycle.load(Ordering::Acquire),
            || {
                cycle.store(26, Ordering::Release);
                None
            },
            &mut report,
            |_| {},
        );
        assert!(report.carrier_down);
        assert_eq!(report.link_drops_total, 1);

        // Next tick drains cycle 25's failure; link_drops_total must NOT double-count.
        queue.push_back(hard_failure(25, 2, true));
        tracker.drain_errors(
            || cycle.load(Ordering::Acquire),
            || queue.pop_front(),
            &mut report,
            |_| {},
        );
        assert!(report.carrier_down);
        assert_eq!(report.link_drops_total, 1);

        // Stale observed_cycle <= last_error_cycle must never underflow-clear carrier_down.
        tracker.on_cycle_observed(24, &mut report);
        tracker.on_cycle_observed(25, &mut report);
        assert!(report.carrier_down);

        // Wrap-around across u64::MAX preserves adjacent episode and closes at +2.
        tracker.on_cycle_observed(27, &mut report);
        assert!(!report.carrier_down);

        tracker.record_event(&hard_failure(u64::MAX, 1, true), &mut report);
        assert_eq!(report.link_drops_total, 2);
        tracker.on_cycle_observed(u64::MAX, &mut report);
        tracker.on_cycle_observed(0, &mut report);
        assert!(report.carrier_down);

        tracker.record_event(&hard_failure(0, 2, true), &mut report);
        assert_eq!(report.link_drops_total, 2);
        tracker.on_cycle_observed(2, &mut report);
        assert!(!report.carrier_down);
    }

    #[test]
    fn ecat_health_tracker_discriminates_rescued_retry_by_variant_not_zero_sentinel() {
        let mut tracker = EcatHealthTracker::default();
        let mut report = EtherCATReport::default();
        let mut bucket = 0u64;
        let mut logs = Vec::new();

        let err = rescued(40, 0, false);
        tracker.record_event(&err, &mut report);
        log_ecat_cycle_error(&err, &mut bucket, &mut logs);

        assert_eq!(report.rescued_retries_total, 1);
        assert_eq!(report.frame_losses_total, 1);
        assert_eq!(report.failed_cycles_total, 0);
        assert!(logs.is_empty());
    }
}
