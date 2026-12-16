use std::cell::Cell;
use std::rc::Rc;

use qitech_framework_core::ident::MachineInstanceIdentification;
use qitech_framework_core::report::error::BuildError;
use qitech_framework_core::request::WriteMachineDeviceInfoError;
use qitech_lib::ethercat_hal::ChannelError;
use qitech_lib::ethercat_hal::EtherCATThreadChannel;

use crate::machine::BuildContext;
use crate::machine::Hardware;
use crate::machine::hardware::MachineDeviceInfo;
use crate::resource::Journals;
use crate::resource::ResourceRegistry;
use crate::runtime::EtherCATController;
use crate::runtime::types::HardwareRegistry;
use crate::runtime::types::MachineInstance;
use crate::runtime::types::MachineRegistry;

pub fn find_machine(
    machines: &mut [MachineInstance],
    ident: MachineInstanceIdentification,
) -> Option<&mut MachineInstance> {
    machines.iter_mut().find(|instance| instance.ident == ident)
}

const VENDOR_WORD: u16 = 0x0028;
const MACHINE_WORD: u16 = 0x0029;
const SERIAL_WORD: u16 = 0x002a;
const ROLE_WORD: u16 = 0x002b;

pub fn read_identification(
    eth_control: &EtherCATController,
    device_address: u16,
) -> Result<MachineDeviceInfo, ChannelError> {
    Ok(MachineDeviceInfo {
        machine_vendor: eth_control.eeprom_read(device_address, VENDOR_WORD)?,
        machine_id: eth_control.eeprom_read(device_address, MACHINE_WORD)?,
        machine_serial: eth_control.eeprom_read(device_address, SERIAL_WORD)?,
        role: eth_control.eeprom_read(device_address, ROLE_WORD)?,
        device_address,
    })
}

fn write_identification(
    eth_control: &EtherCATController,
    device_address: u16,
    info: &MachineDeviceInfo,
) -> Result<(), ChannelError> {
    eth_control.eeprom_write(device_address, VENDOR_WORD, info.machine_vendor)?;
    eth_control.eeprom_write(device_address, MACHINE_WORD, info.machine_id)?;
    eth_control.eeprom_write(device_address, SERIAL_WORD, info.machine_serial)?;
    eth_control.eeprom_write(device_address, ROLE_WORD, info.role)?;
    Ok(())
}

pub fn write_machine_device_info(
    controller: &EtherCATController,
    machine_ident: MachineInstanceIdentification,
    role: u16,
    subdevice_index: usize,
) -> Result<(), WriteMachineDeviceInfoError> {
    let dev_addr = subdevice_index as u16;
    let m_serial = machine_ident.serial;
    let m_ident = machine_ident.machine;
    let ident = MachineDeviceInfo {
        role,
        machine_id: m_ident.machine_id,
        machine_vendor: m_ident.vendor_id,
        machine_serial: m_serial,
        device_address: dev_addr,
    };
    write_identification(controller, dev_addr, &ident).map_err(|err| {
        WriteMachineDeviceInfoError::WriteMachineDeviceInfoEeprom(err.to_string())
    })?;
    Ok(())
}

pub(crate) struct BuildMachinesContext<'a> {
    pub export_count: &'a Rc<Cell<u64>>,
    pub ethercat_all_op: &'a Rc<Cell<bool>>,
    pub machine_registry: &'a MachineRegistry,
    pub hardware_registry: &'a HardwareRegistry,
    pub ecat_interface: Option<EtherCATThreadChannel>,
    pub journals: &'a mut Journals,
    pub resources: &'a mut ResourceRegistry,
    pub machine_instances: &'a mut Vec<MachineInstance>,
}

pub(crate) fn build_machines(
    mut ctx: BuildMachinesContext<'_>,
) -> Vec<(MachineInstanceIdentification, Result<(), BuildError>)> {
    let mut results = Vec::new();

    for (instance_id, hardware) in ctx.hardware_registry {
        if ctx
            .machine_instances
            .iter()
            .any(|machine| machine.ident == *instance_id)
        {
            continue;
        }

        let outcome = build_machine_instance(*instance_id, hardware, &mut ctx);
        results.push((*instance_id, outcome));
    }

    results
}

fn build_machine_instance(
    instance_id: MachineInstanceIdentification,
    hardware: &[Hardware],
    ctx: &mut BuildMachinesContext<'_>,
) -> Result<(), BuildError> {
    let Some(entry) = ctx.machine_registry.get(&instance_id.machine) else {
        return Err(BuildError::MachineTypeNotRegistered);
    };

    let mut build_ctx = BuildContext {
        ident: instance_id,
        schema: &entry.schema,
        export_count: Rc::clone(ctx.export_count),
        type_id: entry.type_id,
        type_name: entry.type_name,
        ethercat_interface: ctx.ecat_interface.clone(),
        ethercat_all_op: Rc::clone(ctx.ethercat_all_op),
        hardware: hardware.to_vec(),
        journals: ctx.journals,
        config: ctx.resources.config_properties.register(),
        state: ctx.resources.state_properties.register(),
        measurements: ctx.resources.measurements.register(),
        journals_temp: Journals::default(),
        config_registered: Default::default(),
        state_registered: Default::default(),
        measurements_registered: Default::default(),
        commands_registered: Default::default(),
        events_registered: Default::default(),
    };

    let machine = (entry.build)(&mut build_ctx)?;

    build_ctx.config.commit();
    build_ctx.state.commit();
    build_ctx.measurements.commit();

    build_ctx
        .journals
        .config_property
        .import(build_ctx.journals_temp.config_property);
    build_ctx
        .journals
        .state_property
        .import(build_ctx.journals_temp.state_property);
    build_ctx
        .journals
        .command
        .import(build_ctx.journals_temp.command);
    build_ctx
        .journals
        .event
        .import(build_ctx.journals_temp.event);

    ctx.machine_instances.push(MachineInstance {
        ident: instance_id,
        machine,
        configs: build_ctx.config_registered,
        commands: build_ctx.commands_registered,
        subscriptions: Default::default(),
    });

    Ok(())
}
