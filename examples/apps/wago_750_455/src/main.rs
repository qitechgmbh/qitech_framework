use std::cell::RefCell;
use std::rc::Rc;

use qitech_framework::Machine;
use qitech_framework::TuiConfiguration;
use qitech_framework::machine::*;
use qitech_framework::machine_build;
use qitech_framework::run_with_tui;
use qitech_framework::runtime::EtherCATConfig;
use qitech_framework::runtime::RuntimeConfiguration;
use qitech_lib::ethercat_hal::io::analog_input::AnalogCurrentInputDevice;
use qitech_lib::ethercat_hal_devices::wago_modules::wago_750_455::Wago750_455;
use qitech_lib::units::ElectricCurrent;
use qitech_lib::units::electric_current::milliampere;

#[tokio::main]
pub async fn main() {
    let config_rt = RuntimeConfiguration::new()
        .ethercat(EtherCATConfig::default())
        .machine::<Wago750_455Machine>();

    run_with_tui(config_rt, TuiConfiguration::default())
        .await
        .unwrap()
}

#[derive(Machine)]
pub struct Wago750_455Machine {
    wago750_455: Rc<RefCell<Wago750_455>>,
    currents: [Measurement<Option<ElectricCurrent>>; 4],
}

impl Machine for Wago750_455Machine {
    fn act(&mut self, _dt: std::time::Duration) -> ActResult {
        let wago750_455 = self.wago750_455.borrow();

        for port in 0..wago750_455.get_port_count() {
            let current = wago750_455.get_current(port).ok();
            self.currents[port].set(current);
        }

        Ok(())
    }
}

impl MachineBuild for Wago750_455Machine {
    #[machine_build(Wago750_455Machine)]
    fn build(ctx: &mut BuildContext) -> BuildResult<Self> {
        let wago750_455 = ctx.get_ethercat_device::<Wago750_455>(1)?;

        let current1 = ctx.measurement::<Option<milliampere>>("current1").build()?;
        let current2 = ctx.measurement::<Option<milliampere>>("current2").build()?;
        let current3 = ctx.measurement::<Option<milliampere>>("current3").build()?;
        let current4 = ctx.measurement::<Option<milliampere>>("current4").build()?;

        Ok(Self {
            wago750_455,
            currents: [current1, current2, current3, current4],
        })
    }
}
