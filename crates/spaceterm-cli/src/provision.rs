//! `spaceterm internal`: the service helper, installer, runtime-verifier, permission-probe and
//! temporary SSH Setup steps. No public command grammar lives here.
use spaceterm_cli::{
    args::InternalCommand,
    contract::{self, Code, Failure},
};
use spaceterm_core::{CoreError, service::Service};
use std::io::{Read, Write};

const IDENTITY: &str = env!("SPACETERM_CLI_IDENTITY");

pub enum Error {
    Failure(Failure),
    Output(std::io::Error),
    /// A setup step's reserved exit status, which SSH setup reads without parsing text.
    Exit(u8),
}
impl From<CoreError> for Error {
    fn from(error: CoreError) -> Self {
        Self::Failure(contract::from_core_error(error))
    }
}

/// A setup step reports a held Network Access port, or a SpaceTerm Core off in Login Items, by
/// exit status, so SSH setup can say so in one sentence.
fn setup_error(error: CoreError) -> Error {
    match error {
        CoreError::Direct(spaceterm_core::direct::DirectError::PortInUse) => {
            Error::Exit(spaceterm_core::provisioning::PORT_IN_USE)
        }
        CoreError::LoginItemOff => Error::Exit(spaceterm_core::provisioning::LOGIN_ITEM_OFF),
        error => error.into(),
    }
}

fn setup_pipe() -> Result<(), Error> {
    // SAFETY: isatty only observes the process's standard descriptors.
    if unsafe { libc::isatty(libc::STDIN_FILENO) != 0 || libc::isatty(libc::STDOUT_FILENO) != 0 } {
        return Err(Error::Failure(Failure::new(Code::InvalidArguments)));
    }
    Ok(())
}
fn read_setup<T: serde::de::DeserializeOwned>() -> Result<T, Error> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(4097)
        .read_to_end(&mut bytes)
        .map_err(|_| CoreError::Protocol)?;
    if bytes.len() > 4096 {
        return Err(CoreError::Protocol.into());
    }
    serde_json::from_slice(&bytes).map_err(|_| CoreError::Protocol.into())
}
fn write_setup(value: &impl serde::Serialize) -> Result<(), Error> {
    let mut output = std::io::stdout().lock();
    serde_json::to_writer(&mut output, value)
        .map_err(std::io::Error::from)
        .map_err(Error::Output)?;
    output
        .write_all(b"\n")
        .and_then(|()| output.flush())
        .map_err(Error::Output)
}

pub fn run(command: &InternalCommand) -> Result<(), Error> {
    match command {
        InternalCommand::BuildInfo => {
            std::io::stdout()
                .lock()
                .write_all(include_bytes!(concat!(env!("OUT_DIR"), "/build-info.json")))
                .map_err(Error::Output)?;
        }
        InternalCommand::PermissionReport { apps } => {
            let report = spaceterm_core::permissions::probe_report(*apps)
                .ok_or(Error::Failure(Failure::new(Code::Unsupported)))?;
            std::io::stdout()
                .lock()
                .write_all(report.as_bytes())
                .map_err(Error::Output)?;
        }
        InternalCommand::PermissionRequest { permission } => {
            spaceterm_core::permissions::request_in_process(permission.permission())
                .ok_or(Error::Failure(Failure::new(Code::Unsupported)))?
                .map_err(|failure| Error::Failure(contract::from_lane_code(failure.code())))?;
        }
        InternalCommand::Check => {
            crate::check::run()?;
            std::io::stdout()
                .lock()
                .write_all(b"SpaceTerm Core checks passed.\n")
                .map_err(Error::Output)?;
        }
        InternalCommand::SshDiscover => {
            let discovery = spaceterm_core::provisioning::discover(IDENTITY).map_err(|error| {
                if error == CoreError::ServiceBusy {
                    Error::Exit(spaceterm_core::provisioning::DISCOVERY_BUSY)
                } else {
                    error.into()
                }
            })?;
            let mut value = serde_json::to_value(discovery).map_err(|_| CoreError::Protocol)?;
            value["target"] = env!("SPACETERM_CLI_TARGET").into();
            value["version"] = env!("SPACETERM_CLI_VERSION").into();
            value["commit"] = env!("SPACETERM_CLI_COMMIT").into();
            write_setup(&value)?;
        }
        InternalCommand::SshDirectStatus => {
            setup_pipe()?;
            write_setup(&spaceterm_core::provisioning::direct_status(IDENTITY)?)?;
        }
        InternalCommand::SshDirect { address } => {
            setup_pipe()?;
            let request = read_setup::<spaceterm_core::provisioning::SetupRequest>()?;
            let policy = spaceterm_core::direct::NetworkPolicy::parse(
                address,
                spaceterm_core::direct::default_port(IDENTITY),
            )
            .map_err(CoreError::from)?;
            write_setup(
                &spaceterm_core::provisioning::setup_direct(IDENTITY, policy, request)
                    .map_err(setup_error)?,
            )?;
        }
        InternalCommand::SshDirectPrepare { address } => {
            setup_pipe()?;
            let request = read_setup::<spaceterm_core::provisioning::SetupRequest>()?;
            let policy = spaceterm_core::direct::NetworkPolicy::parse(
                address,
                spaceterm_core::direct::default_port(IDENTITY),
            )
            .map_err(CoreError::from)?;
            spaceterm_core::provisioning::prepare_direct(IDENTITY, policy, request)
                .map_err(setup_error)?;
            write_setup(&serde_json::json!({"prepared":true}))?;
        }
        InternalCommand::SshDirectCancel => {
            setup_pipe()?;
            let request = read_setup::<spaceterm_core::provisioning::SetupCancellation>()?;
            write_setup(&spaceterm_core::provisioning::cancel_direct(
                IDENTITY, request,
            )?)?;
        }
        InternalCommand::SshStart => {
            setup_pipe()?;
            let approved = read_setup::<spaceterm_core::service::SetupStartObservation>()?;
            write_setup(
                &Service::for_identity(IDENTITY)?
                    .start_for_setup(&approved)
                    .map_err(setup_error)?,
            )?;
        }
        InternalCommand::SshInstall {
            archive,
            signature,
            sha256,
        } => {
            let service = Service::for_identity(IDENTITY)?;
            let candidate = service.provision_candidate(
                archive,
                signature,
                sha256,
                spaceterm_core::protocol::MAJOR,
            )?;
            service.install(&candidate.directory).map_err(setup_error)?;
        }
        InternalCommand::Helper {
            operation,
            identity,
            exited,
        } => {
            if identity != IDENTITY {
                return Err(Error::Failure(Failure::new(Code::InvalidArguments)));
            }
            match operation {
                Some(operation) => {
                    let bytes = decode_id(operation)
                        .ok_or_else(|| Error::Failure(Failure::new(Code::InvalidArguments)))?;
                    let operation = spaceterm_core::service::operations::OperationId(bytes);
                    if *exited {
                        spaceterm_core::service::helper::exited(IDENTITY, &operation)?;
                    } else {
                        spaceterm_core::service::helper::run(IDENTITY, &operation)?;
                    }
                }
                None => spaceterm_core::service::helper::recover(IDENTITY)?,
            }
        }
        // Serving and retention run in main.rs.
        InternalCommand::Serve { .. } | InternalCommand::Retain { .. } => unreachable!(),
    }
    Ok(())
}

fn decode_id(value: &str) -> Option<[u8; 16]> {
    if value.len() != 32 {
        return None;
    }
    let mut result = [0; 16];
    for (part, byte) in value.as_bytes().as_chunks::<2>().0.iter().zip(&mut result) {
        *byte = u8::from_str_radix(std::str::from_utf8(part).ok()?, 16).ok()?;
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spaceterm_core::direct::DirectError;

    #[test]
    fn a_held_network_access_port_exits_with_its_reserved_status_and_others_keep_their_code() {
        assert!(matches!(
            setup_error(DirectError::PortInUse.into()),
            Error::Exit(spaceterm_core::provisioning::PORT_IN_USE)
        ));
        assert!(matches!(
            setup_error(DirectError::AddressUnavailable.into()),
            Error::Failure(failure) if failure.code == Code::AddressUnavailable
        ));
    }

    /// SSH setup's install or start on a Mac whose SpaceTerm Core is off in Login Items exits
    /// with the reserved status, so the desktop can say what the person turns on.
    #[test]
    fn a_core_off_in_login_items_exits_with_its_reserved_status() {
        assert!(matches!(
            setup_error(CoreError::LoginItemOff),
            Error::Exit(spaceterm_core::provisioning::LOGIN_ITEM_OFF)
        ));
    }
}
