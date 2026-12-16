use std::cell::RefCell;
use std::rc::Rc;
use std::thread;
use std::time::Duration;

use qitech_framework_core::ident::DeviceHardwareIdentification;
use qitech_framework_core::ident::DeviceHardwareIdentificationEthercat;
use qitech_framework_core::ident::DeviceIdentification;
use qitech_framework_core::ident::DeviceMachineAssignment;
use qitech_framework_core::ident::MachineIdentification;
use qitech_framework_core::ident::MachineInstanceIdentification;
use qitech_framework_core::report::EtherCATDeviceMetadata;
use qitech_framework_core::report::EtherCATStatus;
use qitech_framework_core::report::RuntimeInitEvent;
use qitech_framework_core::session::RuntimeTransport;
use qitech_framework_core::session::runtime::SessionInitializing;
use qitech_lib::ethercat_hal;
use qitech_lib::ethercat_hal::BECKHOFF_VENDOR_ID;
use qitech_lib::ethercat_hal::ChannelError;
use qitech_lib::ethercat_hal::MasterConfiguration;
use qitech_lib::ethercat_hal::MetaSubdevice;
use qitech_lib::ethercat_hal::convert_module_to_meta_ethercat_device;
use qitech_lib::ethercat_hal::interface_discovery::LinkType;
use qitech_lib::ethercat_hal::interface_discovery::list_ethernet_interfaces;
use qitech_lib::ethercat_hal::interface_discovery::test_interface;
use qitech_lib::ethercat_hal_devices::EthercatDevice;
use qitech_lib::ethercat_hal_devices::IdentifiedDevice;
use qitech_lib::ethercat_hal_devices::NewEthercatDevice;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::ek1100::EK1100;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el1002::EL1002;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el1008::EL1008;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el1124::EL1124;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el1259::EL1259;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el2002::EL2002;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el2004::EL2004;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el2008::EL2008;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el2521::EL2521;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el2522::EL2522;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el3001::EL3001;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el3021::EL3021;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el3024::EL3024;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el3062_0030::EL3062_0030;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el3204::EL3204;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el4002::EL4002;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el4008::EL4008;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el4732::EL4732;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el5152::EL5152;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el6021::EL6021;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el7031::EL7031;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el7031_0030::EL7031_0030;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el7037::EL7037;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::el7041_0052::EL7041_0052;
use qitech_lib::ethercat_hal_devices::beckhoff_modules::ep2339_0021::EP2339_0021;
use qitech_lib::ethercat_hal_devices::wago_modules::wago_750_354::Wago750_354;
use qitech_lib::ethercat_hal_devices::wago_modules::wago_750_402::Wago750_402;
use qitech_lib::ethercat_hal_devices::wago_modules::wago_750_455::Wago750_455;
use qitech_lib::ethercat_hal_devices::wago_modules::wago_750_531::Wago750_531;
use qitech_lib::ethercat_hal_devices::wago_modules::wago_750_554::Wago750_554;

use super::error::EtherCATInitializeError;
use super::error::EtherCATInitializeResult;
use super::error::RuntimeInitializeResult;
use crate::machine::Hardware;
use crate::machine::hardware::EtherCATDeviceIdentified;
use crate::machine::hardware::MachineDeviceInfo;
use crate::runtime::EtherCATConfig;
use crate::runtime::EtherCATController;
use crate::runtime::EtherCATSubDevice;
use crate::runtime::error::RuntimeInitializeError;
use crate::runtime::types::HardwareRegistry;
use crate::runtime::utils::read_identification;

/// No driver matches the subdevice's vendor and product id
#[derive(Debug)]
pub struct NoDriverError {
    pub vendor: u32,
    pub product_id: u32,
    pub revision: u32,
}

impl std::fmt::Display for NoDriverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "No Driver: vendor_id: 0x{:x}, product_id: 0x{:x}, revision: 0x{:x}",
            self.vendor, self.product_id, self.revision
        )
    }
}

impl std::error::Error for NoDriverError {}

/// Returns a new driver for the first type whose `get_identity()` return value matches the subdevice
macro_rules! driver_for {
    ($dev:expr; $($driver:ty),* $(,)?) => {
        $(
            if <$driver as IdentifiedDevice>::identity().matches($dev) {
                return Ok(Rc::new(RefCell::new(<$driver as NewEthercatDevice>::new())));
            }
        )*
    };
}

pub fn device_from_subdevice_identity_rc(
    dev: &MetaSubdevice,
) -> Result<Rc<RefCell<dyn EthercatDevice>>, NoDriverError> {
    driver_for!(dev;
        Wago750_354,
        Wago750_554,
        Wago750_455,
        Wago750_531,
        Wago750_402,
        EK1100,
        EL1002,
        EL1008,
        EL1124,
        EL1259,
        EL2002,
        EL2004,
        EL2008,
        EL2521,
        EL2522,
        EL3001,
        EL3021,
        EL3024,
        EL3062_0030,
        EL3204,
        EL4002,
        EL4008,
        EL4732,
        EL5152,
        EL6021,
        EL7031,
        EL7031_0030,
        EL7037,
        EL7041_0052,
        EP2339_0021,
    );

    Err(NoDriverError {
        vendor: dev.vendor,
        product_id: dev.product_id,
        revision: dev.revision,
    })
}

#[tracing::instrument(skip_all)]
pub fn init<T: RuntimeTransport>(
    config: &EtherCATConfig,
    session: &mut SessionInitializing<T>,
    hardware_registry: &mut HardwareRegistry,
) -> RuntimeInitializeResult<(Option<EtherCATController>, Vec<EtherCATSubDevice>)> {
    session.send_event(RuntimeInitEvent::EtherCATDiscoveryStarted)?;

    let interface = find_interface(config.interface_scan_interval);

    session.send_event(RuntimeInitEvent::EtherCATDiscoveryCompleted {
        interface: interface.clone(),
    })?;

    let controller = ethercat_hal::init_ethercat(&interface, Some(config.master_config.clone()));

    let state = match controller.get_state() {
        ethercat_hal::EtherCATState::NoInterface => EtherCATStatus::NoInterface,
        ethercat_hal::EtherCATState::Boot => EtherCATStatus::Boot,
        ethercat_hal::EtherCATState::Init => EtherCATStatus::Init,
        ethercat_hal::EtherCATState::PreOp => EtherCATStatus::PreOp,
        ethercat_hal::EtherCATState::PreopPdi => EtherCATStatus::PreopPdi,
        ethercat_hal::EtherCATState::Op => EtherCATStatus::Op,
    };

    session.send_event(RuntimeInitEvent::EtherCATStateUpdate(state))?;
    session.send_event(RuntimeInitEvent::EtherCATInitializationStarted)?;
    let sub_devices = setup(&controller)?;

    let state = match controller.get_state() {
        ethercat_hal::EtherCATState::NoInterface => EtherCATStatus::NoInterface,
        ethercat_hal::EtherCATState::Boot => EtherCATStatus::Boot,
        ethercat_hal::EtherCATState::Init => EtherCATStatus::Init,
        ethercat_hal::EtherCATState::PreOp => EtherCATStatus::PreOp,
        ethercat_hal::EtherCATState::PreopPdi => EtherCATStatus::PreopPdi,
        ethercat_hal::EtherCATState::Op => EtherCATStatus::Op,
    };
    session.send_event(RuntimeInitEvent::EtherCATStateUpdate(state))?;

    let devices = read_and_register_identifications(&controller, &sub_devices, hardware_registry);

    session.send_event(RuntimeInitEvent::EtherCATDeviceInitializationCompleted {
        devices: build_ecat_metadata(&sub_devices, &devices),
    })?;

    Ok((Some(controller), sub_devices))
}

#[tracing::instrument]
pub fn find_interface(retry_delay: Duration) -> String {
    loop {
        let interfaces = match list_ethernet_interfaces() {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(
                    ?err,
                    ?retry_delay,
                    "could not list ethernet interfaces, retrying"
                );

                thread::sleep(retry_delay);
                continue;
            }
        };

        for interface in interfaces {
            tracing::debug!(interface = %interface.name, "testing interface");

            if !matches!(interface.link_type, LinkType::Link) {
                continue;
            }

            if test_interface(&interface.name).is_ok() {
                return interface.name;
            }
        }

        tracing::warn!(?retry_delay, "no interface found, retrying");
        thread::sleep(retry_delay);
    }
}

#[tracing::instrument(skip_all)]
pub fn setup(controller: &EtherCATController) -> RuntimeInitializeResult<Vec<EtherCATSubDevice>> {
    transition_to_preop(controller)?;

    tracing::info!(
        count = controller.get_subdevice_count(),
        "initialized subdevices"
    );

    let meta_subdevices =
        controller
            .try_get_subdevices_vec_sync()
            .map_err(|arg0: ChannelError| {
                EtherCATInitializeError::FailedToGetSubDevices(arg0.into())
            })?;

    // Find the Wago 750-354 couplers offsets
    let couplers: Vec<_> = meta_subdevices
        .iter()
        .filter(|s| Wago750_354::identity().matches(s))
        .collect();

    if !couplers.is_empty() {
        tracing::debug!("WAGO Coupler found! Initializing WAGO modules");
    }

    let modules_as_devices: Vec<_> = couplers
        .iter()
        .flat_map(|coupler_subdev| {
            // Devices connected to 750-354 are not actual ethercat terminals and are commonly called "modules"
            let modules = controller.get_channel().get_modules(
                coupler_subdev.device_address,
                coupler_subdev.vendor,
                None,
            );

            if let Err(err) = &modules {
                tracing::error!(
                    "Failed to read WAGO module data from coupler at {:?}: {}",
                    coupler_subdev.device_address,
                    err
                );
            }

            modules.into_iter().flat_map(|modules| {
                modules.into_iter().map(|module| {
                    let coupler_start_tx = coupler_subdev.start_tx;
                    let coupler_start_rx = coupler_subdev.start_rx;

                    // FIXME: This might actually be wrong if the bus coupler is not at index 0,
                    // becaues it wont have its correct offset asigned in pre op.
                    // See https://github.com/qitechgmbh/qitech_lib/issues/199
                    convert_module_to_meta_ethercat_device(
                        &module,
                        coupler_start_tx,
                        coupler_start_rx,
                    )
                })
            })
        })
        .collect();

    let meta_subdevices = &[meta_subdevices, modules_as_devices].concat();

    let mut subdevices = Vec::new();

    for meta in meta_subdevices {
        let dev = match device_from_subdevice_identity_rc(meta) {
            Ok(d) => d,
            Err(_) => {
                tracing::warn!(name = ?meta.get_name(), "no EtherCAT device implementation");
                continue;
            }
        };

        subdevices.push((*meta, dev));
        if meta.vendor == BECKHOFF_VENDOR_ID {
            controller
                .set_mut_beckhoff_eeprom_lock_active(meta.device_address)
                .map_err(|arg0: ChannelError| {
                    EtherCATInitializeError::FailedToSetBeckhoffEepromLockActive(arg0.into())
                })?;
        }
    }

    Ok(subdevices)
}

#[tracing::instrument(skip_all)]
pub fn finalize(
    controller: &EtherCATController,
    master_config: &MasterConfiguration,
    sub_devices: &mut [EtherCATSubDevice],
) -> RuntimeInitializeResult<()> {
    let timeout = op_state_wait_timeout(master_config);
    if let Err(err) = controller.change_state(ethercat_hal::EtherCATState::Op, timeout) {
        if is_controller_finished(controller) {
            return Err(controller_exited_error(controller, "PreOp -> OP").into());
        }
        return Err(state_transition_error(controller, "OP", &err).into());
    }

    // update offsets in sub devices
    let op_subdevices = controller
        .try_get_subdevices_vec_sync()
        .map_err(|err: ChannelError| EtherCATInitializeError::FailedToGetSubDevices(err.into()))?;

    for (meta, _) in sub_devices {
        // We skip modules and (hope) assume that bus coupler had its offsets correct when we were
        // calculcating each modules offset.
        // See https://github.com/qitechgmbh/qitech_lib/issues/199
        if meta.module_index.is_some() {
            continue;
        }

        let Some(src) = find_subdevice(&op_subdevices, meta.device_address) else {
            return Err(RuntimeInitializeError::AssertionFailed(
                "EtherCAT device suddenly missing in finalize",
            ));
        };

        update_sub_device_offsets(meta, src);
    }

    Ok(())
}

const MAX_PREOP_ATTEMPTS: u32 = 3;
const PREOP_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(25);
const OP_STATE_WAIT_MARGIN: Duration = Duration::from_secs(25);

enum PreOpAttempt {
    Ready,
    NoSubDevices,
    Fatal(EtherCATInitializeError),
    Retryable(EtherCATInitializeError),
}

fn transition_to_preop(controller: &EtherCATController) -> EtherCATInitializeResult<()> {
    run_preop_attempts(
        |attempt| {
            if is_controller_finished(controller) {
                return PreOpAttempt::Fatal(controller_exited_error(controller, "Init -> PreOp"));
            }

            if let Err(err) =
                controller.change_state(ethercat_hal::EtherCATState::PreOp, PREOP_ATTEMPT_TIMEOUT)
            {
                let last_failure = controller.get_last_transition_failure();
                tracing::warn!(
                    attempt,
                    max_attempts = MAX_PREOP_ATTEMPTS,
                    %err,
                    ?last_failure,
                    "Init -> PreOp transition failed"
                );
                if is_controller_finished(controller) {
                    return PreOpAttempt::Fatal(controller_exited_error(
                        controller,
                        "Init -> PreOp",
                    ));
                }
                return PreOpAttempt::Retryable(state_transition_error(controller, "PreOp", &err));
            }

            let state = controller.get_state();
            let subdevice_count = controller.get_subdevice_count();
            if state == ethercat_hal::EtherCATState::PreOp && subdevice_count > 0 {
                PreOpAttempt::Ready
            } else if state == ethercat_hal::EtherCATState::PreOp {
                tracing::warn!(
                    attempt,
                    state = ?state,
                    subdevice_count,
                    "Init -> PreOp completed without subdevices"
                );
                PreOpAttempt::NoSubDevices
            } else {
                PreOpAttempt::Retryable(EtherCATInitializeError::StateTransitionFailed {
                    target: "PreOp",
                    details: format!(
                        "unexpected state={state:?}, subdevice_count={subdevice_count}"
                    ),
                })
            }
        },
        |attempt, backoff| {
            tracing::info!(
                attempt,
                backoff_secs = backoff.as_secs(),
                "waiting before retrying Init -> PreOp"
            );
            thread::sleep(backoff);
        },
    )
}

fn run_preop_attempts(
    mut run_once: impl FnMut(u32) -> PreOpAttempt,
    mut sleep: impl FnMut(u32, Duration),
) -> EtherCATInitializeResult<()> {
    let mut last_error = None;
    for attempt in 1..=MAX_PREOP_ATTEMPTS {
        match run_once(attempt) {
            PreOpAttempt::Ready => return Ok(()),
            PreOpAttempt::NoSubDevices => return Err(EtherCATInitializeError::NoSubDevicesFound),
            PreOpAttempt::Fatal(err) => return Err(err),
            PreOpAttempt::Retryable(err) => last_error = Some(err),
        }

        if attempt < MAX_PREOP_ATTEMPTS {
            sleep(attempt, Duration::from_secs(u64::from(attempt)));
        }
    }

    Err(last_error.unwrap_or(EtherCATInitializeError::NoResponseFromStateMachineOrTimeout))
}

fn find_subdevice(sub_devices: &[MetaSubdevice], device_address: u16) -> Option<&MetaSubdevice> {
    sub_devices.iter().find(|&device|
            // We don't want to update modules, only their coupler, if any
            device.module_index.is_none() && device.device_address == device_address)
}

fn update_sub_device_offsets(dest: &mut MetaSubdevice, src: &MetaSubdevice) {
    dest.start_tx = src.start_tx;
    dest.end_tx = src.end_tx;

    dest.start_rx = src.start_rx;
    dest.end_rx = src.end_rx;
}

// --- utils ---
pub fn is_controller_finished(controller: &EtherCATController) -> bool {
    match &controller.join_handle {
        Some(handle) => handle.is_finished(),
        None => false,
    }
}

fn op_state_wait_timeout(master_config: &MasterConfiguration) -> Duration {
    let cycle_time_us = u64::try_from(master_config.target_cycle_time_us).unwrap_or(u64::MAX);
    let ramp_us = u64::from(master_config.op_ramp_grace_cycles).saturating_mul(cycle_time_us);
    Duration::from_micros(ramp_us).saturating_add(OP_STATE_WAIT_MARGIN)
}

fn controller_exited_error(
    controller: &EtherCATController,
    phase: &str,
) -> EtherCATInitializeError {
    let last_failure = controller.get_last_transition_failure();
    EtherCATInitializeError::ControllerExited {
        details: format!(
            "phase={phase}, state={:?}, op_mask={:#010x}, last_failure={last_failure:?}",
            controller.get_state(),
            controller.subdevice_op_mask(),
        ),
    }
}

fn state_transition_error(
    controller: &EtherCATController,
    target: &'static str,
    err: &ethercat_hal::Error,
) -> EtherCATInitializeError {
    let last_failure = controller.get_last_transition_failure();
    EtherCATInitializeError::StateTransitionFailed {
        target,
        details: format!(
            "error={err}, state={:?}, subdevice_count={}, op_mask={:#010x}, last_failure={last_failure:?}",
            controller.get_state(),
            controller.get_subdevice_count(),
            controller.subdevice_op_mask(),
        ),
    }
}

// --- deconstructing ---
fn read_and_register_identifications(
    controller: &EtherCATController,
    subdevices: &[EtherCATSubDevice],
    hardware_registry: &mut HardwareRegistry,
) -> Vec<MachineDeviceInfo> {
    let mut mapped_devices = Vec::new();

    for subdevice in subdevices.iter() {
        // FIXME: RETURN AN ERROR HERE
        let mut ident = read_identification(controller, subdevice.0.device_address).unwrap();

        // For modules, the bus coupler has role zero, but anything else,
        // should have a different role.
        // We cannot write the role to modules directly.
        if let Some(module_index) = subdevice.0.module_index {
            ident.role = module_index + 1;
        }
        mapped_devices.push((ident, subdevice.clone()));
    }

    append_ethercat(hardware_registry, mapped_devices)
}

fn build_ecat_metadata(
    subdevices: &[EtherCATSubDevice],
    idents: &[MachineDeviceInfo],
) -> Vec<EtherCATDeviceMetadata> {
    subdevices
        .iter()
        .map(|(meta, _)| {
            let device_machine_identification = idents
                .iter()
                .find(|info| info.device_address == meta.device_address)
                .map(|info| DeviceMachineAssignment {
                    machine: MachineInstanceIdentification {
                        machine: MachineIdentification {
                            vendor_id: info.machine_vendor,
                            machine_id: info.machine_id,
                        },
                        serial: info.machine_serial,
                    },
                    role: info.role,
                });

            EtherCATDeviceMetadata {
                configured_address: meta.device_address,
                name: meta.get_name().expect("please be a utf-8"),
                vendor_id: meta.vendor,
                product_id: meta.product_id,
                revision: meta.revision,
                device_identification: DeviceIdentification {
                    assignment: device_machine_identification,
                    hardware: DeviceHardwareIdentification::Ethercat(
                        DeviceHardwareIdentificationEthercat {
                            subdevice_index: meta.device_address as usize,
                        },
                    ),
                },
            }
        })
        .collect()
}

fn append_ethercat(
    hardware_registry: &mut HardwareRegistry,
    device_infos: Vec<(MachineDeviceInfo, EtherCATSubDevice)>,
) -> Vec<MachineDeviceInfo> {
    let mut infos = Vec::new();

    for (info, (_, device)) in device_infos.into_iter() {
        let identification = MachineInstanceIdentification {
            serial: info.machine_serial,
            machine: MachineIdentification {
                vendor_id: info.machine_vendor,
                machine_id: info.machine_id,
            },
        };

        hardware_registry
            .entry(identification)
            .or_default()
            .push(Hardware::Ethercat(EtherCATDeviceIdentified {
                device,
                info,
            }));

        infos.push(info);
    }

    infos
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use qitech_lib::ethercat_hal::MasterConfiguration;

    use super::EtherCATInitializeError;
    use super::OP_STATE_WAIT_MARGIN;
    use super::PreOpAttempt;
    use super::op_state_wait_timeout;
    use super::run_preop_attempts;

    #[test]
    fn op_state_wait_timeout_adds_ramp_budget_and_margin() {
        let cfg = MasterConfiguration {
            target_cycle_time_us: 1_000,
            op_ramp_grace_cycles: 5_000,
            ..Default::default()
        };
        assert_eq!(
            op_state_wait_timeout(&cfg),
            Duration::from_secs(5) + OP_STATE_WAIT_MARGIN
        );

        let extreme = MasterConfiguration {
            target_cycle_time_us: usize::MAX,
            op_ramp_grace_cycles: u32::MAX,
            ..Default::default()
        };
        assert_eq!(
            op_state_wait_timeout(&extreme),
            Duration::from_micros(u64::MAX).saturating_add(OP_STATE_WAIT_MARGIN)
        );
    }

    #[test]
    fn preop_attempts_aborts_immediately_when_no_subdevices_found() {
        let mut calls = 0u32;
        let mut sleeps = Vec::new();
        let err = run_preop_attempts(
            |_| {
                calls += 1;
                PreOpAttempt::NoSubDevices
            },
            |_, d| sleeps.push(d),
        )
        .expect_err("0 subdevices must abort immediately");

        assert!(matches!(err, EtherCATInitializeError::NoSubDevicesFound));
        assert_eq!(calls, 1);
        assert!(sleeps.is_empty());
    }

    #[test]
    fn preop_attempts_preserves_last_error_details_after_exhausted_retries() {
        let mut calls = 0u32;
        let mut sleeps = Vec::new();
        let err = run_preop_attempts(
            |attempt| {
                calls += 1;
                PreOpAttempt::Retryable(EtherCATInitializeError::StateTransitionFailed {
                    target: "PreOp",
                    details: format!("attempt={attempt}, al_status=0x001F"),
                })
            },
            |_, d| sleeps.push(d),
        )
        .expect_err("exhausted retries must preserve last error");

        assert_eq!(calls, 3);
        assert_eq!(sleeps, vec![Duration::from_secs(1), Duration::from_secs(2)]);
        assert!(err.to_string().contains("attempt=3, al_status=0x001F"));
    }

    #[test]
    fn preop_attempts_succeeds_on_retry_after_transient_failure() {
        let mut calls = 0u32;
        let mut sleeps = Vec::new();
        let result = run_preop_attempts(
            |attempt| {
                calls += 1;
                if attempt == 1 {
                    PreOpAttempt::Retryable(EtherCATInitializeError::StateTransitionFailed {
                        target: "PreOp",
                        details: "transient timeout".to_string(),
                    })
                } else {
                    PreOpAttempt::Ready
                }
            },
            |_, d| sleeps.push(d),
        );

        assert!(result.is_ok());
        assert_eq!(calls, 2);
        assert_eq!(sleeps, vec![Duration::from_secs(1)]);
    }
}
