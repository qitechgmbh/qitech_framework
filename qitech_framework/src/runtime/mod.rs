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
use qitech_framework_core::report::LogLevel;
use qitech_framework_core::report::LogRecord;
use qitech_framework_core::report::LogSource;
use qitech_framework_core::report::MeasurementSnapshot;
use qitech_framework_core::report::RuntimeEvent;
use qitech_framework_core::report::RuntimeReport;
use qitech_framework_core::report::error::ActErrorImpact;
use qitech_framework_core::session::RuntimeTransport;
use qitech_framework_core::session::runtime::SessionRunning;
use qitech_lib::ethercat_hal::{OpCycleFailure, is_subdevice_operational_in_mask};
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

/// Classifies `OpCycleError` streams into frame losses (including rescued retries while carrier is
/// up) vs distinct link-drop episodes (including delayed carrier-down transitions mid-outage).
#[derive(Default)]
struct EcatHealthTracker {
    episode_saw_carrier_down: bool,
    last_error_cycle: Option<u64>,
}

impl EcatHealthTracker {
    fn record_event(
        &mut self,
        err: &qitech_lib::ethercat_hal::OpCycleError,
        report: &mut qitech_framework_core::report::EtherCATReport,
    ) {
        self.last_error_cycle = Some(err.cycle);

        if err.rescued_retries > 0 {
            report.rescued_retries_total += u64::from(err.rescued_retries);
            if err.carrier_down {
                if !self.episode_saw_carrier_down {
                    self.episode_saw_carrier_down = true;
                    report.link_drops_total += 1;
                }
                report.carrier_down = true;
            } else {
                report.frame_losses_total += u64::from(err.rescued_retries);
                self.episode_saw_carrier_down = false;
                report.carrier_down = false;
            }
            return;
        }

        if err.consecutive_failures == 1 {
            self.episode_saw_carrier_down = false;
        }
        report.record_failed_cycle(err.consecutive_failures);
        if err.carrier_down {
            if !self.episode_saw_carrier_down {
                self.episode_saw_carrier_down = true;
                report.link_drops_total += 1;
            }
            report.carrier_down = true;
        } else {
            report.frame_losses_total += 1;
            report.carrier_down = false;
        }
    }

    /// Clears an active link-drop episode once the master cycle counter has advanced by at least
    /// two cycles past the last error with no further errors (proving at least one clean `tx_rx`).
    fn on_cycle_observed(
        &mut self,
        current_cycle: u64,
        report: &mut qitech_framework_core::report::EtherCATReport,
    ) {
        let Some(last_err_cycle) = self.last_error_cycle else {
            return;
        };
        if current_cycle.wrapping_sub(last_err_cycle) >= 2 {
            self.last_error_cycle = None;
            self.episode_saw_carrier_down = false;
            report.carrier_down = false;
        }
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
    let bucket = (failure_duration.as_millis() as u64) / 500;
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
        let results = utils::build_machines(
            self.export_count.clone(),
            self.ethercat_all_op.clone(),
            &self.machine_registry,
            &self.hardware_registry,
            self.ecat_controller.as_ref().map(|c| c.get_channel()),
            &mut self.journals,
            &mut self.resources,
            &mut self.machine_instances,
        );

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

        let mut drained_any = false;
        while let Some(err) = controller.try_recv_op_error() {
            drained_any = true;
            self.ecat_health_tracker
                .record_event(&err, &mut self.report.ethercat);

            if err.rescued_retries > 0 {
                tracing::debug!(
                    cycle = err.cycle,
                    rescued_retries = err.rescued_retries,
                    carrier_down = err.carrier_down,
                    "ethercat cycle succeeded after internal PDU retries"
                );
                continue;
            }

            if !should_emit_ecat_cycle_error_log(
                err.consecutive_failures,
                err.failure_duration,
                err.fatal,
                &mut self.last_ecat_error_milestone_bucket,
            ) {
                continue;
            }

            let failure_duration_ms = err.failure_duration.as_millis() as u64;
            let failure = match &err.failure {
                OpCycleFailure::TxRx(e) => e.to_string(),
                OpCycleFailure::RescuedRetry => "rescued retry".to_string(),
                OpCycleFailure::TxRxThreadExited(reason) => {
                    format!("tx/rx thread exited: {reason}")
                }
            };

            if err.fatal {
                tracing::error!(
                    cycle = err.cycle,
                    consecutive_failures = err.consecutive_failures,
                    failure_duration_ms,
                    carrier_down = err.carrier_down,
                    failure,
                    "ethercat cycle failed, controller stopped"
                );
                continue;
            }

            tracing::warn!(
                cycle = err.cycle,
                consecutive_failures = err.consecutive_failures,
                failure_duration_ms,
                carrier_down = err.carrier_down,
                failure,
                "ethercat cycle failed, frame lost"
            );

            self.report.logs.push(LogRecord {
                timestamp: Utc::now(),
                level: LogLevel::Warn,
                source: LogSource::Runtime,
                message: format!("ethercat cycle {} failed: {failure}", err.cycle),
                attributes: HashMap::from([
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
                ]),
            });
        }

        if !drained_any {
            self.ecat_health_tracker
                .on_cycle_observed(controller.get_current_cycle(), &mut self.report.ethercat);
        }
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

#[cfg(test)]
mod tests {
    use super::{EcatHealthTracker, should_emit_ecat_cycle_error_log};
    use qitech_framework_core::report::EtherCATReport;
    use qitech_lib::ethercat_hal::{OpCycleError, OpCycleFailure};
    use std::time::Duration;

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

        // Failure #1 emits & resets bucket; #2..=#9 within 500ms are suppressed.
        assert!(check(1, 50, false, &mut bucket));
        assert_eq!(bucket, 0);
        for n in 2..=9 {
            assert!(!check(n, u64::from(n) * 50, false, &mut bucket));
        }

        // #10 at 500ms emits AND advances bucket to 1 so #11 at 550ms does not double-log.
        assert!(check(10, 500, false, &mut bucket));
        assert_eq!(bucket, 1);
        assert!(!check(11, 550, false, &mut bucket));
        assert!(check(20, 1000, false, &mut bucket));
        assert_eq!(bucket, 2);

        // Fatal always emits; new streak resets bucket.
        assert!(check(21, 1010, true, &mut bucket));
        assert!(check(1, 0, false, &mut bucket));
        assert_eq!(bucket, 0);
    }

    #[test]
    fn ecat_health_tracker_separates_frame_losses_rescued_retries_and_delayed_link_drops() {
        let mut tracker = EcatHealthTracker::default();
        let mut report = EtherCATReport::default();
        assert!(report.all_subdevices_operational);

        // Rescued retries while carrier is up count toward frame_losses_total + rescued_retries_total.
        tracker.record_event(&rescued(10, 2, false), &mut report);
        assert_eq!(report.rescued_retries_total, 2);
        assert_eq!(report.frame_losses_total, 2);
        assert_eq!(report.failed_cycles_total, 0);
        assert_eq!(report.link_drops_total, 0);
        assert!(!report.carrier_down);

        // Delayed link drop ("half-open" coupler): first 2 cycles report carrier_down = false,
        // then cycles 3..5 report carrier_down = true -> counted as exactly ONE link drop episode.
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

        // While stuck waiting in cycle 25 (cycle = last_error + 1), carrier_down stays active.
        tracker.on_cycle_observed(25, &mut report);
        assert!(report.carrier_down);

        // Once cycle advances to 26 (at least one clean tx_rx succeeded), episode closes.
        tracker.on_cycle_observed(26, &mut report);
        assert!(!report.carrier_down);

        // A later second unplug starts a new episode and increments link_drops_total to 2.
        tracker.record_event(&hard_failure(100, 1, true), &mut report);
        assert_eq!(report.link_drops_total, 2);
        assert!(report.carrier_down);

        // Report window reset preserves totals, carrier_down, and operational status.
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
}
