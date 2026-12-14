use core::fmt;
use std::mem;
use std::time::Duration;

use chrono::DateTime;
use chrono::Utc;
use serde::Deserialize;
use serde::Serialize;

use crate::ident::MachineInstanceIdentification;
use crate::request::RuntimeResponse;

mod types;
pub use types::ConstraintViolationError;
pub use types::Constraints;
pub use types::EventRecord;
pub use types::OperationCapability;
pub use types::OperationOrigin;
pub use types::ResourceAccessError;

mod machines;
pub use machines::CommandEvent;
pub use machines::CommandExecuteError;
pub use machines::ConfigPropertyEvent;
pub use machines::ConfigPropertyWriteError;
pub use machines::ConfigPropertyWriteOutcome;
pub use machines::MachinesReport;
pub use machines::MeasurementSnapshot;
pub use machines::StatePropertyEvent;

pub mod error;

mod logs;
pub use logs::LogLevel;
pub use logs::LogRecord;
pub use logs::LogSource;

mod init;
pub use init::EtherCATDeviceMetadata;
pub use init::EtherCATStatus;
pub use init::RuntimeInitEvent;
pub use init::RuntimeInitStatus;
pub use init::XtremModuleMetadata;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuntimeReport {
    /// report creation timestamp
    pub timestamp: DateTime<Utc>,

    /// results for completed requests
    pub responses: Vec<RuntimeResponse>,

    /// timings data
    pub timings: TimingsReport,

    /// ethercat bus health
    pub ethercat: EtherCATReport,

    /// machine activity
    pub machines: MachinesReport,

    /// runtime events
    pub events: Vec<RuntimeEvent>,

    /// runtime log records
    pub logs: Vec<LogRecord>,
}

impl RuntimeReport {
    pub fn reset(&mut self) {
        self.responses.clear();
        self.timings.reset();
        self.ethercat.reset();
        self.machines.reset();
        self.events.clear();
        self.logs.clear();
    }
}

// --- event ---
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RuntimeEvent {
    AddedMachine {
        ident: MachineInstanceIdentification,
    },

    RemovedMachine {
        ident: MachineInstanceIdentification,
    },

    SubscriptionAdded {
        provider: MachineInstanceIdentification,
        subscriber: MachineInstanceIdentification,
        resources: Vec<MachineResource>,
    },

    SubscriptionRemoved {
        provider: MachineInstanceIdentification,
        subscriber: MachineInstanceIdentification,
    },
}

// --- timing ---
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TimingsReport {
    // total number of cycles
    cycle_count: u32,

    /// total duration spent executing
    duration_total: Duration,

    /// duration of the longest cycle
    duration_peak: Duration,

    // cycles that exceeded cycle_timeout
    overrun_count: u32,
}

impl TimingsReport {
    pub fn reset(&mut self) {
        self.cycle_count = 0;
        self.duration_total = Duration::ZERO;
        self.duration_peak = Duration::ZERO;
        self.overrun_count = 0;
    }

    pub fn record(&mut self, duration: Duration, budget: Duration) {
        self.cycle_count += 1;
        self.duration_total += duration;
        if duration > self.duration_peak {
            self.duration_peak = duration;
        }

        if duration > budget {
            self.overrun_count += 1;
        }
    }

    pub fn duration_avg(&self) -> Duration {
        if self.cycle_count == 0 {
            Duration::ZERO
        } else {
            self.duration_peak / self.cycle_count
        }
    }

    /// Take the current stats and reset for the next export window.
    pub fn take(&mut self) -> TimingsReport {
        mem::take(self)
    }
}

// --- ethercat ---
/// Tracks EtherCAT frame losses, rescued retries, link-drop episodes, and bus OP health.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EtherCATReport {
    /// cycles in this report window whose frame was lost (tx_rx failed)
    pub failed_cycles: u32,

    /// cycles whose frame was lost since the runtime started, not reset between reports
    pub failed_cycles_total: u64,

    /// longest run of consecutive failed cycles in this report window
    pub max_consecutive_failures: u32,

    /// lost frames (hard failures + rescued retries) observed while carrier was up
    pub frame_losses_total: u64,

    /// frames recovered internally via PDU retries
    pub rescued_retries_total: u64,

    /// distinct link-drop episodes where at least one cycle observed `carrier_down == true`
    pub link_drops_total: u64,

    /// true while the active disturbance episode reports link-down on the NIC
    pub carrier_down: bool,

    /// true when all discovered EtherCAT subdevices are currently in OP
    pub all_subdevices_operational: bool,
}

impl EtherCATReport {
    pub fn reset(&mut self) {
        self.failed_cycles = 0;
        self.max_consecutive_failures = 0;
    }

    pub fn record_failed_cycle(&mut self, consecutive_failures: u32) {
        self.failed_cycles += 1;
        self.failed_cycles_total += 1;
        self.max_consecutive_failures = self.max_consecutive_failures.max(consecutive_failures);
    }
}

// --- stats ---
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatsReport {
    /// Number of recorded machine configuration property mutations.
    pub recorded_machine_config_property_mutations: u32,

    /// Number of recorded machine state property mutations.
    pub recorded_machine_state_property_mutations: u32,

    /// Number of machine events emitted.
    pub emitted_machine_events: u32,

    /// Number of API requests processed.
    pub processed_requests: u32,
}

// --- subscription ---
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineResource {
    path: String,
    kind: ResourceKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceKind {
    ConfigProperty,
    StateProperty,
    Measurement,
    Command,
    Event,
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResourceKind::ConfigProperty => write!(f, "ConfigProperty"),
            ResourceKind::StateProperty => write!(f, "StateProperty"),
            ResourceKind::Measurement => write!(f, "Measurement"),
            ResourceKind::Command => write!(f, "Command"),
            ResourceKind::Event => write!(f, "Event"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::EtherCATReport;

    #[test]
    fn ethercat_report_default_starts_non_operational_and_zeroed() {
        let report = EtherCATReport::default();
        assert!(!report.all_subdevices_operational);
        assert!(!report.carrier_down);
        assert_eq!(report.failed_cycles, 0);
        assert_eq!(report.failed_cycles_total, 0);
        assert_eq!(report.max_consecutive_failures, 0);
        assert_eq!(report.frame_losses_total, 0);
        assert_eq!(report.rescued_retries_total, 0);
        assert_eq!(report.link_drops_total, 0);
    }

    #[test]
    fn ethercat_report_reset_preserves_cumulative_counters_carrier_and_op_state() {
        let mut report = EtherCATReport {
            failed_cycles: 5,
            failed_cycles_total: 42,
            max_consecutive_failures: 4,
            frame_losses_total: 17,
            rescued_retries_total: 9,
            link_drops_total: 3,
            carrier_down: true,
            all_subdevices_operational: true,
        };

        report.reset();

        assert_eq!(report.failed_cycles, 0);
        assert_eq!(report.max_consecutive_failures, 0);
        assert_eq!(report.failed_cycles_total, 42);
        assert_eq!(report.frame_losses_total, 17);
        assert_eq!(report.rescued_retries_total, 9);
        assert_eq!(report.link_drops_total, 3);
        assert!(report.carrier_down);
        assert!(report.all_subdevices_operational);

        report.all_subdevices_operational = false;
        report.reset();
        assert!(!report.all_subdevices_operational);
    }
}
