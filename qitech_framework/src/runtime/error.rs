use qitech_framework_core::ident::MachineIdentification;
use qitech_framework_core::schema::ParseError;
use qitech_framework_core::session::error::HandshakeError;
use qitech_framework_core::session::error::TransportError;
use thiserror::Error;

pub type RuntimeInitializeResult<T> = Result<T, RuntimeInitializeError>;
pub type EtherCATInitializeResult<T> = Result<T, EtherCATInitializeError>;

#[derive(Error, Debug)]
pub enum RuntimeInitializeError {
    #[error("failed to create runtime session: {0}")]
    CreateSession(TransportError),

    #[error("bridge initialization failed: {0}")]
    Handshake(#[from] HandshakeError),

    #[error("machine already registered: {0:?}")]
    DuplicateMachine(MachineIdentification),

    #[error("failed to read schema: {0}")]
    CannotReadSchema(#[from] ParseError),

    #[error("assertion failed: {0}")]
    AssertionFailed(&'static str),

    #[error("EtherCAT initialization failed: {0}")]
    EtherCATError(EtherCATInitializeError),
}

#[derive(Error, Debug)]
pub enum EtherCATInitializeError {
    #[error("failed to set Beckhoff EEPROM lock active: {0}")]
    FailedToSetBeckhoffEepromLockActive(anyhow::Error),

    #[error("no response from EtherCAT state machine or timeout")]
    NoResponseFromStateMachineOrTimeout,

    #[error("failed to request EtherCAT state change: {0}")]
    FailedToRequestStateChange(anyhow::Error),

    #[error("failed to get EtherCAT subdevices: {0}")]
    FailedToGetSubDevices(anyhow::Error),

    #[error("failed to reach OP state")]
    FailedToReachOpState,

    #[error("no EtherCAT subdevices found on bus")]
    NoSubDevicesFound,

    #[error("EtherCAT controller exited unexpectedly: {details}")]
    ControllerExited { details: String },

    #[error("failed to transition EtherCAT to {target}: {details}")]
    StateTransitionFailed {
        target: &'static str,
        details: String,
    },
}

impl From<EtherCATInitializeError> for RuntimeInitializeError {
    fn from(err: EtherCATInitializeError) -> Self {
        RuntimeInitializeError::EtherCATError(err)
    }
}

// --- runtime ---
#[derive(Error, Debug)]
pub enum RuntimeError {
    #[error("lost connection to bridge")]
    BridgeLost,

    #[error("EtherCAT controller died")]
    EtherCATControllerDied,
}
